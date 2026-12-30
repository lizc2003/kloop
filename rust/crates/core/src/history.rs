use std::path::Path;
use std::path::PathBuf;

use crate::compact::CompactionBreaker;
use crate::goal::GoalRecord;
use crate::provider_route::FrozenProviderAttempt;
use crate::provider_route::FrozenProviderRoute;
use crate::provider_route::ProvenanceMismatch;
use crate::provider_route::RouteReopened;
use crate::provider_route::SwitchError;
use crate::request_reduction::FrozenStub;
use crate::request_reduction::ReductionState;
use crate::request_reduction::ReductionStats;
use crate::request_reduction::RequestReduction;
use crate::request_reduction::StubStore;
use crate::rollout::ResumedSession;
use crate::rollout::Rollout;
use crate::rollout::SessionRuntime;
use crate::rollout::TurnTerminal;
use crate::usage::UsageOperation;
use crate::usage::{ProviderUsageRecord, UsageLedger};
use kloop_protocol::ContentBlock;
use kloop_protocol::Message;
use kloop_protocol::ProviderApiFamily;
use kloop_protocol::ProviderAttemptIdentity;
use kloop_protocol::ProviderRouteReceipt;
use kloop_protocol::ProviderRouteSource;
use kloop_protocol::ReasoningContinuity;
use kloop_protocol::ReasoningRemovals;
use kloop_protocol::Role;
use kloop_protocol::ToolResultContent;

const HEAD_CHARS: usize = 1500;
const TAIL_CHARS: usize = 500;

/// Char count above which a text tool result spills to disk instead of entering
/// the history. Public because whatever reads a spilled result back must stay
/// strictly under it: a reply that spills again would hand the model a
/// byte-identical preview under a fresh path, the escape failing at exactly the
/// size that needs it. `read_file`'s budget (`READ_CONTENT_CHARS`) is the one
/// that has to respect this today.
///
/// **That guarantee is per result, not per round.** A read-back that shares a
/// round with four other large results can still be spilled by
/// [`ROUND_OFFLOAD_CAP_CHARS`] below, handing the model a second pointer where
/// it asked for the file. Known and accepted: the recourse is a narrower
/// `offset`, and the shape of a fix if it is ever seen for real is cc's
/// `skipToolNames` — a round budget that skips tools which bound themselves.
pub const OFFLOAD_CAP_CHARS: usize = 32_000;

/// Char budget for one round's tool results taken *together*.
/// [`OFFLOAD_CAP_CHARS`] only ever judges one result, so ten results of 31 999
/// chars each pass it untouched and put ~320 000 chars (~80 000 tokens) into
/// the context in a single round — the hole cc's per-message budget exists to
/// close (`MAX_TOOL_RESULTS_PER_MESSAGE_CHARS`, 200 000 chars over a 50 000
/// per-result cap; the comment there names the same "10 × 40K in one turn"
/// shape). Same 4:1 ratio here. The two caps answer two different questions:
/// lowering this one would spill results that are individually fine, and
/// lowering that one would spill results no round ever had a problem with.
pub const ROUND_OFFLOAD_CAP_CHARS: usize = 4 * OFFLOAD_CAP_CHARS;

/// Append-only conversation history. Oversized tool results are offloaded to
/// disk at record time; the history keeps a preview plus the file's path, which
/// the model queries in place (cc's shape) rather than reading back.
/// Permission questions about calls whose round has already ended — a
/// background Program keeps calling tools after the dispatch that started it
/// returned, and with it the round's journal channel. They wait here and are
/// written before the next line this history writes (plan 283).
pub(crate) type ApprovalBacklog =
    std::sync::Arc<std::sync::Mutex<Vec<(String, crate::permissions::ApprovalRecord)>>>;

/// A place in the conversation, for reading what was added after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HistoryMark {
    rewrites: u64,
    len: usize,
}

pub struct History {
    items: Vec<Message>,
    /// How often `items` was replaced as a whole, which moves every index.
    rewrites: u64,
    offload_dir: PathBuf,
    cap: usize,
    /// (items recorded at that point, total context tokens the provider
    /// reported for the request covering them). Anchors the estimate.
    usage_anchor: Option<(usize, u64)>,
    provider_usage: UsageLedger,
    provider_routes: Vec<ProviderRouteReceipt>,
    /// The smallest request size the provider has actually rejected as too
    /// large, in estimated tokens. A configured window is a claim; a rejection
    /// is ground truth, and it is the only signal that the claim was wrong.
    /// Recording it makes the predictive threshold self-correct instead of
    /// walking into the same rejection every round.
    observed_overflow_ceiling: Option<u64>,
    compaction_breaker: CompactionBreaker,
    /// Session file written through on every record/replace_all; None for
    /// in-memory-only histories (sub-agents, tests).
    rollout: Option<Rollout>,
    next_memory_boundary: u64,
    /// This turn's input: already in the request the model is being sent, not
    /// yet in the conversation. A turn the user interrupts before the model has
    /// produced anything discards it, and neither `items` nor the session file
    /// ever learns that turn happened — which is what makes "I mistyped, esc"
    /// leave no trace. Every write that orders itself against the conversation
    /// commits this first, so the input can never land behind something that
    /// happened after it.
    staged: Vec<Message>,
    /// Which results requests carry as stubs (`request_reduction`). Never in
    /// `items`; the stubs themselves are `request_stub` lines in the rollout.
    reduction: ReductionState,
    background_wait_reminder: Option<String>,
    approval_backlog: ApprovalBacklog,
    /// The goal the session file ended with and what of the conversation it had
    /// been judged on, until the driver takes it.
    saved_goal: Option<(GoalRecord, HistoryMark)>,
    /// The error from the one failed write to the session file since the agent
    /// loop last asked. Taken and shown at the next turn or round boundary;
    /// writing it straight to stderr would land in the middle of a TUI, and the
    /// caller words it for which file stopped being written.
    persistence_failure: Option<String>,
}

impl History {
    pub fn new(offload_dir: PathBuf) -> Self {
        Self {
            items: Vec::new(),
            rewrites: 0,
            offload_dir,
            cap: OFFLOAD_CAP_CHARS,
            usage_anchor: None,
            observed_overflow_ceiling: None,
            compaction_breaker: CompactionBreaker::default(),
            provider_usage: UsageLedger::default(),
            provider_routes: Vec::new(),
            rollout: None,
            next_memory_boundary: 1,
            staged: Vec::new(),
            reduction: ReductionState::default(),
            background_wait_reminder: None,
            approval_backlog: ApprovalBacklog::default(),
            saved_goal: None,
            persistence_failure: None,
        }
    }

    pub fn attach_rollout(&mut self, rollout: Rollout) {
        self.provider_routes = rollout.route_timeline().to_vec();
        self.rollout = Some(rollout);
    }

    /// Resume a persisted session: the items were already offloaded when
    /// first recorded, so they are installed verbatim — no re-spill, and no
    /// re-append to the session file. The usage anchor starts empty and
    /// re-anchors on the first sampled response.
    pub fn resume(offload_dir: PathBuf, resumed: ResumedSession) -> Self {
        let provider_routes = resumed.snapshot.provider_routes.clone();
        // The last write to the session file is no earlier than its last
        // request, so idleness measured from it is never overstated.
        let quiet_since = std::fs::metadata(resumed.rollout.path())
            .and_then(|metadata| metadata.modified())
            .ok();
        let judged = HistoryMark {
            rewrites: 0,
            len: resumed.judged_items,
        };
        let saved_goal = resumed.goal.map(|goal| (goal, judged));
        Self {
            items: resumed.snapshot.messages,
            rewrites: 0,
            offload_dir,
            cap: OFFLOAD_CAP_CHARS,
            usage_anchor: None,
            observed_overflow_ceiling: None,
            compaction_breaker: CompactionBreaker::default(),
            provider_usage: resumed.provider_usage,
            provider_routes,
            next_memory_boundary: resumed.rollout.next_boundary(),
            rollout: Some(resumed.rollout),
            staged: Vec::new(),
            reduction: ReductionState::resumed(quiet_since, resumed.request_stubs),
            background_wait_reminder: None,
            approval_backlog: ApprovalBacklog::default(),
            saved_goal,
            persistence_failure: None,
        }
    }

    /// Rewind the live conversation onto a forked branch: install the fork's
    /// items and redirect persistence to its rollout, keeping the same offload
    /// store (branches share it, like resume). The usage anchor resets so the
    /// next sampled response re-anchors the estimate. The old rollout is dropped
    /// unwritten — the branch it wrote already lives in its own file on disk.
    ///
    /// Request reduction state carries over: a branch shares its prefix — and
    /// that prefix's cached bytes — with the conversation it was cut from. A
    /// stub frozen after the cut, for a result from before it, is not in the
    /// branch's file, so it is written there now: otherwise resuming the
    /// branch would send that result whole where the cache holds its stub.
    #[cfg(test)]
    pub fn rebase(&mut self, resumed: ResumedSession) {
        // Questions a background call asked so far belong to the conversation
        // being left: they go to its file, and the branch starts its own
        // backlog. A journal still holding the old one writes nowhere now.
        self.flush_approval_backlog();
        let mut branch = self.branch(resumed);
        branch.staged = std::mem::take(&mut self.staged);
        *self = branch;
    }

    /// The conversation a rewind lands on, built without touching this one.
    /// A rewind can still fail after its route is settled (the branch's route
    /// may name a provider this process no longer has), and the live session
    /// must be exactly as it was when it does.
    pub fn branch(&self, mut resumed: ResumedSession) -> Self {
        let carried = self
            .reduction
            .unrecorded_for(&resumed.snapshot.messages, &resumed.request_stubs);
        let mut reduction = self.reduction.clone();
        reduction.adopt(std::mem::take(&mut resumed.request_stubs));
        let mut branch = Self::resume(self.offload_dir.clone(), resumed);
        branch.reduction = reduction;
        branch.cap = self.cap;
        branch.observed_overflow_ceiling = self.observed_overflow_ceiling;
        for stub in carried {
            branch.persist(|rollout| rollout.append_request_stub(&stub));
        }
        branch
    }

    /// Hold this turn's input outside the conversation until the turn produces
    /// something. It rides every request from here on (see
    /// [`History::provider_request_view`]) and counts toward the context
    /// estimate, but `messages()` — the view compaction and the rollout work
    /// from — does not see it.
    pub fn stage(&mut self, msg: Message) {
        self.staged.push(msg);
    }

    pub(crate) fn staged_len(&self) -> usize {
        self.staged.len()
    }

    pub(crate) fn truncate_staged(&mut self, len: usize) {
        self.staged.truncate(len);
    }

    /// Whether this turn's input is still outside the conversation, i.e. not
    /// one thing has been written since it was staged.
    pub fn has_staged(&self) -> bool {
        !self.staged.is_empty()
    }

    /// Drop the staged input and hand it back. The conversation and the session
    /// file are exactly as they were before it was staged.
    pub fn take_staged(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.staged)
    }

    /// Move the staged input into the conversation. Called by every write that
    /// has to come after it; a no-op once it has landed. Public because a turn
    /// can produce something the conversation does not keep — a round of
    /// unsigned reasoning is dropped on the way in — and that turn still
    /// happened, so its input has to land with nothing else to carry it.
    pub fn commit_staged(&mut self) {
        for msg in std::mem::take(&mut self.staged) {
            self.record_committed(msg);
        }
    }

    pub fn record(&mut self, msg: Message) {
        self.commit_staged();
        self.record_committed(msg);
    }

    pub(crate) fn record_background_wait_reminder(&mut self, reminder: Option<String>) -> bool {
        if self.background_wait_reminder == reminder {
            return false;
        }
        self.background_wait_reminder = reminder.clone();
        let Some(reminder) = reminder else {
            return false;
        };
        self.record(Message::injected(
            kloop_protocol::Injected::Harness,
            reminder,
        ));
        true
    }

    fn record_committed(&mut self, mut msg: Message) {
        assert!(
            msg.provider_provenance.is_none(),
            "provider assistant messages must use History::record_provider_assistant"
        );
        for block in &mut msg.content {
            // Only text tool results spill to disk. Image blocks must reach the
            // model as-is (base64 inlines into the rollout) — cc likewise skips
            // offload for image content.
            if let ContentBlock::ToolResult {
                content: ToolResultContent::Text(text),
                ..
            } = block
            {
                let content = std::mem::take(text);
                *text = self.offload_text(content);
            }
        }
        self.enforce_round_budget(&mut msg);
        self.push_persisted(|_| msg);
    }

    pub fn record_provider_assistant(
        &mut self,
        blocks: Vec<ContentBlock>,
        attempt: &FrozenProviderAttempt,
    ) {
        self.commit_staged();
        self.push_persisted(|boundary| {
            Message::assistant_from_provider(blocks, attempt.provenance(boundary))
        });
    }

    /// The line number the next write would take. A history with a session file
    /// asks the writer; an in-memory one keeps its own count, which is what a
    /// write that failed has to fall back on.
    fn next_boundary(&self) -> u64 {
        self.rollout
            .as_ref()
            .map(Rollout::next_boundary)
            .unwrap_or(self.next_memory_boundary)
    }

    /// 先刷审批积压，再用实际行号构造消息。取号后到达的审批留到下次写入，
    /// 避免它们占用助手消息已写入来源信息的序号。
    fn push_persisted(&mut self, make_message: impl FnOnce(u64) -> Message) {
        self.flush_approval_backlog();
        let boundary = self.next_boundary();
        let message = make_message(boundary);
        self.persist_line(|rollout| rollout.append_message(&message));
        self.items.push(message);
        self.next_memory_boundary = self.next_memory_boundary.max(boundary.saturating_add(1));
    }

    /// Whether this session's route timeline has been opened yet. A revision can
    /// only follow an existing one, so a caller that wants to append before the
    /// first turn has to ask.
    pub fn has_provider_route(&self) -> bool {
        !self.provider_routes.is_empty()
    }

    pub fn ensure_initial_provider_route(
        &mut self,
        route: &FrozenProviderRoute,
    ) -> std::io::Result<()> {
        if let Some(existing) = self.provider_routes.last() {
            if existing.route_revision != route.revision()
                || existing.provider_id != route.provider_id()
                || existing.api_family != route.api_family()
                || existing.endpoint_fingerprint != route.endpoint_fingerprint()
                || existing.model != route.model()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "history provider route does not match the frozen operation route",
                ));
            }
            return Ok(());
        }
        let receipt = if self.rollout.is_some() {
            self.persist_direct(|rollout| rollout.append_initial_route(route))?
        } else {
            route.receipt(
                0,
                ProviderRouteSource::Initial,
                ReasoningContinuity::Preserved,
            )
        };
        self.provider_routes.push(receipt);
        Ok(())
    }

    pub fn append_provider_route_changed(
        &mut self,
        route: &FrozenProviderRoute,
        source: ProviderRouteSource,
        continuity: ReasoningContinuity,
    ) -> std::io::Result<ProviderRouteReceipt> {
        let previous = self.provider_routes.last().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "history provider route timeline is missing",
            )
        })?;
        if route.revision() != previous.route_revision.saturating_add(1) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "provider route revision must advance by exactly one",
            ));
        }
        let receipt = if self.rollout.is_some() {
            self.persist_direct(|rollout| {
                rollout.append_provider_route_changed(route, source, continuity)
            })?
        } else {
            let receipt = route.receipt(self.next_memory_boundary, source, continuity);
            self.next_memory_boundary = self.next_memory_boundary.saturating_add(1);
            receipt
        };
        self.provider_routes.push(receipt.clone());
        Ok(receipt)
    }

    /// Test-only: make the next rollout append fail.
    #[cfg(test)]
    pub(crate) fn inject_append_failure(&mut self) {
        if let Some(rollout) = self.rollout.as_mut() {
            rollout.inject_append_failure();
        }
    }

    pub fn provider_routes(&self) -> &[ProviderRouteReceipt] {
        &self.provider_routes
    }

    /// What this request carries: the conversation, then this turn's staged
    /// input. The model has to see the input to answer it — being outside
    /// `items` is about what the *session* has committed to, not about what is
    /// sent.
    pub fn provider_request_view(
        &self,
        attempt: &FrozenProviderAttempt,
    ) -> Result<Vec<Message>, kloop_provider::ProviderFailure> {
        let mut view = self.request_messages(attempt)?;
        render_instruction_attachments(&mut view);
        Ok(view)
    }

    fn request_messages(
        &self,
        attempt: &FrozenProviderAttempt,
    ) -> Result<Vec<Message>, kloop_provider::ProviderFailure> {
        let mut view = provider_request_view(&self.items, &self.provider_routes, attempt)?;
        if !self.staged.is_empty() {
            view.extend(provider_request_view(
                &self.staged,
                &self.provider_routes,
                attempt,
            )?);
        }
        Ok(view)
    }

    /// [`Self::provider_request_view`] as it actually goes out: with request
    /// reduction, older tool results are swapped for stubs (see
    /// [`crate::request_reduction`]). `items` is never touched.
    pub(crate) fn request_view(
        &mut self,
        attempt: &FrozenProviderAttempt,
        reduction: Option<&RequestReduction<'_>>,
    ) -> Result<Vec<Message>, kloop_provider::ProviderFailure> {
        let mut view = self.request_messages(attempt)?;
        if let Some(request) = reduction {
            let mut store = SessionStubStore {
                offload_dir: &self.offload_dir,
                rollout: &mut self.rollout,
                failure: &mut self.persistence_failure,
                memory_boundary: &mut self.next_memory_boundary,
            };
            crate::request_reduction::reduce(&mut view, &mut self.reduction, request, &mut store);
        }
        render_instruction_attachments(&mut view);
        Ok(view)
    }

    #[cfg(test)]
    pub(crate) fn let_request_caches_expire(&mut self) {
        self.reduction.let_caches_expire();
    }

    /// The conversation as the last requests carried it — stubs in place — and
    /// what the stubs saved. `/context` sizes history from this.
    pub fn messages_as_sent(&self) -> (Vec<Message>, ReductionStats) {
        let mut messages = self.items.clone();
        let stats = crate::request_reduction::apply_frozen(&mut messages, &self.reduction);
        render_instruction_attachments(&mut messages);
        (messages, stats)
    }

    pub(crate) fn provider_request_view_for(
        &self,
        messages: &[Message],
        attempt: &FrozenProviderAttempt,
    ) -> Result<Vec<Message>, kloop_provider::ProviderFailure> {
        let mut view = provider_request_view(messages, &self.provider_routes, attempt)?;
        render_instruction_attachments(&mut view);
        Ok(view)
    }

    /// What a proposed route change would cost the request view: `Preserved`
    /// when every message replays onto it verbatim, `Filtered` when reasoning
    /// has to be stripped. Projected against a timeline that already carries
    /// the proposed receipt, because the projection's own authorization rule
    /// reads it — and computed before anything is written, so a refusal leaves
    /// the session exactly as it was.
    fn projected_continuity(
        &self,
        next: &FrozenProviderRoute,
        source: ProviderRouteSource,
    ) -> Result<ReasoningContinuity, kloop_provider::ProviderFailure> {
        let boundary = self.next_boundary();
        let mut hypothetical_routes = self.provider_routes.clone();
        hypothetical_routes.push(next.receipt(boundary, source, ReasoningContinuity::Preserved));
        let projected =
            provider_request_view(&self.items, &hypothetical_routes, &next.primary_attempt())?;
        Ok(if projected == self.items {
            ReasoningContinuity::Preserved
        } else {
            ReasoningContinuity::Filtered
        })
    }

    /// Start this session on `opening` — the route the front-end is opening it
    /// with: today's configured default when a session is reopened from disk,
    /// or the live session route when a running session rewinds onto a branch.
    /// Returns the route plus, when it is not the one the session was last
    /// written on, a receipt-backed [`RouteReopened`] for the front-end to say
    /// out loud.
    ///
    /// A `/provider` switch is a decision about a running conversation, not a
    /// standing preference: it lives as long as that session does. Reopening
    /// starts where a brand-new session would start, so changing
    /// `model_provider` in `~/.kloop/config.toml` moves every session that is
    /// opened afterwards — including ones written on a provider that has since
    /// left the file, which is what stops a config edit from making old
    /// transcripts unopenable. The hop is a durable route revision like any
    /// other, so the transcript says where each stretch of the session ran.
    /// [`adopt_provider_route`](Self::adopt_provider_route) for a session that
    /// may not have a timeline yet. A preamble-only file — a writer killed
    /// between its runtime line and the first turn — replays as an empty
    /// session, and opening it must write the initial route rather than adopt
    /// onto a timeline that does not exist. Everything else still opens on the
    /// configured default and records the hop.
    pub fn adopt_or_initialize_provider_route(
        &mut self,
        opening: &FrozenProviderRoute,
    ) -> Result<(FrozenProviderRoute, Option<RouteReopened>), ProviderSwitchError> {
        if self.has_provider_route() {
            return self.adopt_provider_route(opening);
        }
        self.ensure_initial_provider_route(opening)
            .map_err(ProviderSwitchError::Persistence)?;
        Ok((opening.clone(), None))
    }

    pub fn adopt_provider_route(
        &mut self,
        opening: &FrozenProviderRoute,
    ) -> Result<(FrozenProviderRoute, Option<RouteReopened>), ProviderSwitchError> {
        let last = self.provider_routes.last().ok_or_else(|| {
            ProviderSwitchError::Persistence(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "history provider route timeline is missing",
            ))
        })?;
        // What the last receipt would look like had `opening` written it. The
        // comparison is whole-object rather than a hand-listed set of identity
        // fields, so a field added to the receipt later cannot quietly fall out
        // of this decision; the ones taken from `last` are exactly the ones that
        // are not route identity — boundary and source describe the recording,
        // continuity is a consequence of a hop, and effort is session-local and
        // re-seeds from configuration on every open.
        let candidate = ProviderRouteReceipt {
            route_revision: last.route_revision,
            effort: last.effort,
            ..opening.receipt(last.route_boundary, last.source, last.continuity)
        };
        if candidate == *last {
            // Reopening on what the session already recorded: nothing to write,
            // and the receipt resolves by construction because `opening` came
            // from the running catalog.
            let route = opening
                .at_revision_with_continuity(last.route_revision, last.continuity)
                .map_err(ProviderSwitchError::Route)?;
            return Ok((route, None));
        }
        let from_provider = last.provider_id.clone();
        let from_model = last.model.clone();
        let revision = last
            .route_revision
            .checked_add(1)
            .ok_or(ProviderSwitchError::Route(SwitchError::RevisionExhausted))?;
        let tentative = opening
            .at_revision(revision)
            .map_err(ProviderSwitchError::Route)?;
        let continuity = self
            .projected_continuity(&tentative, ProviderRouteSource::Reopened)
            .map_err(ProviderSwitchError::History)?;
        let next = opening
            .at_revision_with_continuity(revision, continuity)
            .map_err(ProviderSwitchError::Route)?;
        self.append_provider_route_changed(&next, ProviderRouteSource::Reopened, continuity)
            .map_err(ProviderSwitchError::Persistence)?;
        let reopened = RouteReopened {
            from_provider,
            from_model,
            to_provider: next.provider_id().to_string(),
            to_model: next.model().to_string(),
            continuity,
        };
        Ok((next, Some(reopened)))
    }

    pub fn switch_provider(
        &mut self,
        state: &crate::provider_route::SessionProviderState,
        expected_revision: u64,
        provider_id: &str,
        model: Option<&str>,
        effort: crate::provider_route::EffortRequest,
    ) -> Result<crate::provider_route::SwitchOutcome, ProviderSwitchError> {
        state
            .switch_with(
                expected_revision,
                provider_id,
                model,
                effort,
                |previous, next| {
                    // A revision that moves only the effort stays on the same
                    // route, so nothing about reasoning replay changes and the
                    // continuity this route already carries rides forward.
                    // Projecting it would be asking whether a request view
                    // nobody is rewriting still matches itself.
                    let continuity = if previous.same_route(next) {
                        previous.continuity()
                    } else {
                        self.projected_continuity(next, ProviderRouteSource::ExplicitSwitch)
                            .map_err(ProviderSwitchCommitError::History)?
                    };
                    self.append_provider_route_changed(
                        next,
                        ProviderRouteSource::ExplicitSwitch,
                        continuity,
                    )
                    .map_err(ProviderSwitchCommitError::Persistence)?;
                    Ok(continuity)
                },
            )
            .map_err(|error| match error {
                crate::provider_route::SwitchCommitError::Switch(error) => {
                    ProviderSwitchError::Route(error)
                }
                crate::provider_route::SwitchCommitError::Commit(error) => match error {
                    ProviderSwitchCommitError::History(error) => {
                        ProviderSwitchError::History(error)
                    }
                    ProviderSwitchCommitError::Persistence(error) => {
                        ProviderSwitchError::Persistence(error)
                    }
                },
            })
    }

    /// Bound machine-produced text before injecting it as a non-tool user
    /// message (for example a detached Agent/Program result). Ordinary user text
    /// does not use this helper. Oversized content lands in the same offload store
    /// as tool results and returns a preview plus the file's path.
    pub(crate) fn offload_text(&mut self, content: String) -> String {
        let chars = content.chars().count();
        if chars > self.cap {
            self.spill(&content, chars)
        } else {
            content
        }
    }

    /// Pin a server thread's effective runtime after its Config has resolved
    /// defaults. Unlike normal message persistence this is recovery-critical:
    /// failure is returned to the caller — while a poisoned writer is still
    /// dropped and recorded, so the session carries on in memory.
    pub fn append_runtime(&mut self, runtime: SessionRuntime) -> std::io::Result<()> {
        self.persist_direct(|rollout| rollout.append_runtime(&runtime))
    }

    /// Persist a model turn's display-only terminal state. It never enters
    /// `items`, so provider replay and token accounting remain unchanged.
    ///
    /// Commits the staged input first: the terminal is where a turn ends, and a
    /// line written after it belongs to the next turn — which is how the rewind
    /// picker reads the file.
    pub fn record_turn_terminal(&mut self, terminal: TurnTerminal) {
        self.commit_staged();
        self.persist(|rollout| rollout.append_turn_terminal(&terminal));
    }

    /// Record that a call that may have side effects is about to run (plan
    /// 204). Never enters `items`: only pairing repair reads it back, after a
    /// crash, to tell "never ran" from "may have acted".
    pub(crate) fn note_tool_started(&mut self, tool_use_id: &str) {
        self.persist(|rollout| rollout.append_tool_started(tool_use_id));
    }

    /// Record a permission question about one call (plan 283). Like
    /// `ToolStarted` it never enters `items`; only offline counting reads it.
    pub(crate) fn note_approval(
        &mut self,
        tool_use_id: &str,
        record: &crate::permissions::ApprovalRecord,
    ) {
        self.persist(|rollout| rollout.append_approval(tool_use_id, record));
    }

    /// Keep the session's goal as it now stands; `None` once it has none.
    pub(crate) fn record_goal(&mut self, goal: Option<GoalRecord>) {
        self.persist(|rollout| rollout.append_goal(goal));
    }

    pub(crate) fn take_saved_goal(&mut self) -> Option<(GoalRecord, HistoryMark)> {
        self.saved_goal.take()
    }

    /// Where a call reports a question once its round's journal is gone.
    pub(crate) fn approval_backlog(&self) -> ApprovalBacklog {
        std::sync::Arc::clone(&self.approval_backlog)
    }

    /// Persistence must never take down the live session: a failed write
    /// drops the rollout and the session continues in memory only. Questions
    /// left in the backlog go first: they happened before whatever is being
    /// written now.
    fn persist(&mut self, write: impl FnOnce(&mut Rollout) -> std::io::Result<()>) {
        self.flush_approval_backlog();
        self.persist_line(write);
    }

    fn persist_line(&mut self, write: impl FnOnce(&mut Rollout) -> std::io::Result<()>) {
        let dropped = persist_into(&mut self.rollout, &mut self.persistence_failure, write);
        self.continue_after_dropped_writer(dropped);
    }

    /// A dropped writer leaves the conversation in memory. Its next line has to
    /// follow every line that did land — including route receipts, which decide
    /// which interval a message's provenance may name — or replay refuses the
    /// history it was handed.
    fn continue_after_dropped_writer(&mut self, dropped: Option<u64>) {
        if let Some(boundary) = dropped {
            self.next_memory_boundary = self.next_memory_boundary.max(boundary);
        }
    }

    /// Write through the session file when the caller has a value to return —
    /// a route receipt, a runtime pin — rather than a conversation line. A
    /// failed append poisons the writer, so it is dropped and recorded here:
    /// otherwise a caller that carries on (a rewind falling back to the
    /// branch's last route, a `/provider` switch that reports and returns)
    /// leaves a session that fails every later write without saying why. A
    /// validation refusal leaves the writer untouched and records nothing.
    fn persist_direct<T>(
        &mut self,
        write: impl FnOnce(&mut Rollout) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let Some(rollout) = self.rollout.as_mut() else {
            return Err(std::io::Error::other("history has no rollout"));
        };
        match write(rollout) {
            Ok(value) => Ok(value),
            Err(error) => {
                if rollout.is_poisoned() {
                    let boundary = rollout.next_boundary();
                    self.persistence_failure = Some(error.to_string());
                    self.rollout = None;
                    self.continue_after_dropped_writer(Some(boundary));
                }
                Err(error)
            }
        }
    }

    pub(crate) fn flush_approval_backlog(&mut self) {
        let backlog = std::mem::take(&mut *self.approval_backlog.lock().unwrap());
        for (tool_use_id, record) in backlog {
            let dropped = persist_into(
                &mut self.rollout,
                &mut self.persistence_failure,
                |rollout| rollout.append_approval(&tool_use_id, &record),
            );
            self.continue_after_dropped_writer(dropped);
        }
    }

    /// Hand back the error from the one failed session write since the last
    /// call. The caller words the notice for its own situation — one file
    /// failing does not mean a session that just moved to another is affected —
    /// and it travels through the front end like every other note, so it cannot
    /// land in the middle of a repainted TUI.
    pub(crate) fn take_persistence_failure(&mut self) -> Option<String> {
        self.persistence_failure.take()
    }

    pub fn messages(&self) -> &[Message] {
        &self.items
    }

    pub(crate) fn mark(&self) -> HistoryMark {
        HistoryMark {
            rewrites: self.rewrites,
            len: self.items.len(),
        }
    }

    /// The messages recorded after `mark`. A compaction since then folded some
    /// of them into its summary, so the whole conversation is what is left.
    pub(crate) fn since(&self, mark: HistoryMark) -> &[Message] {
        match self.items.get(mark.len..) {
            Some(added) if mark.rewrites == self.rewrites => added,
            _ => &self.items,
        }
    }

    pub fn provider_usage(&self) -> &UsageLedger {
        &self.provider_usage
    }

    /// Does *not* commit the staged input, unlike the writes that order
    /// themselves against the conversation. A usage line is a ledger entry, not
    /// a place in the transcript, and compaction records one between computing
    /// its replacement and installing it — committing here would hand the
    /// staged input to a rewrite computed without it, which is to say lose it.
    /// The agent loop commits explicitly when it accepts a round, so a turn's
    /// usage line still follows the message that paid for it.
    pub fn record_provider_usage(&mut self, record: ProviderUsageRecord) {
        self.persist(|rollout| rollout.append_provider_usage(&record));
        self.provider_usage.push(record);
    }

    pub(crate) fn record_reasoning_removals(
        &mut self,
        attempt: &ProviderAttemptIdentity,
        operation: UsageOperation,
        counts: ReasoningRemovals,
    ) {
        if !counts.is_empty() {
            self.persist(|rollout| rollout.append_reasoning_removals(attempt, operation, counts));
        }
    }

    /// Id of the last line persisted to the session file (`{stem}#{seq}`), or
    /// None for an in-memory-only history. run_agent reads this right after the
    /// assistant message carrying its tool_use is recorded, so a spawned
    /// sub-agent can point its `subagent_of` back at the exact parent turn.
    pub fn rollout_last_id(&self) -> Option<&str> {
        self.rollout.as_ref().and_then(Rollout::last_id)
    }

    /// Path to this session's file, or None for an in-memory-only history.
    /// The subagent_stop hook surfaces it as the sub-agent's transcript.
    pub fn rollout_path(&self) -> Option<&Path> {
        self.rollout.as_ref().map(Rollout::path)
    }

    /// Record the provider-reported total context size (uncached + cached
    /// input + output — cached tokens still occupy the window) for the
    /// request whose response is the most recently recorded item.
    pub fn note_usage(&mut self, total_tokens: u64) {
        self.usage_anchor = Some((self.items.len(), total_tokens));
    }

    /// Whether [`Self::estimated_tokens`] starts from a provider-reported
    /// prompt size (which already covers system, tools and injected context)
    /// rather than from the char heuristic over history alone.
    pub fn has_usage_anchor(&self) -> bool {
        self.usage_anchor.is_some()
    }

    /// The window to plan against: the configured value, lowered to anything the
    /// provider has actually rejected. Never raised — a rejection at N proves
    /// only that N is too big, never that anything is safe.
    pub fn effective_window(&self, configured: u64) -> u64 {
        match self.observed_overflow_ceiling {
            Some(observed) => configured.min(observed),
            None => configured,
        }
    }

    /// Record a size the provider refused. Keeps the smallest seen.
    pub fn note_overflow_at(&mut self, estimated_tokens: u64) {
        self.observed_overflow_ceiling = Some(match self.observed_overflow_ceiling {
            Some(previous) => previous.min(estimated_tokens),
            None => estimated_tokens,
        });
    }

    pub(crate) fn compaction_breaker(&mut self) -> &mut CompactionBreaker {
        &mut self.compaction_breaker
    }

    /// Current context size: the last real usage anchor plus a ~4 chars/token
    /// estimate for everything recorded after it. The staged input counts — it
    /// is in the next request, and a large paste is exactly the input that can
    /// overflow the window before it has been recorded.
    pub fn estimated_tokens(&self) -> u64 {
        let (anchored_len, anchored_tokens) = self.usage_anchor.unwrap_or((0, 0));
        let tail: u64 = self.items[anchored_len.min(self.items.len())..]
            .iter()
            .chain(self.staged.iter())
            .map(estimate_message_tokens)
            .sum();
        anchored_tokens + tail
    }

    /// Compaction is the one sanctioned rewrite of the otherwise append-only
    /// history. The usage anchor no longer describes the new items, so it is
    /// dropped and the estimate runs purely on the char heuristic until the
    /// next sampled response re-anchors it.
    ///
    /// The one write that must *not* commit the staged input: `items` was
    /// computed from `messages()`, which excludes it, so committing first would
    /// replace it away. It stays staged and lands after the summary, where it
    /// belongs — it is the newest thing in the conversation, not part of what
    /// was folded up.
    ///
    /// Every applied compaction lands here, whatever triggered it, so this is
    /// also where the compaction breaker learns of a success.
    pub fn replace_all(&mut self, items: Vec<Message>) {
        self.persist(|rollout| rollout.append_compacted(&items));
        self.items = items;
        self.rewrites += 1;
        self.usage_anchor = None;
        self.compaction_breaker.record_success();
        self.reduction.reset();
        self.background_wait_reminder = None;
    }

    /// Bound one round's tool results *together*. Each result has already
    /// passed the per-result cap above; this spills the largest of what is
    /// left — largest first, stopping the moment the round is back under
    /// budget, which is cc's `selectFreshToReplace` — because a round of ten
    /// just-under-cap results is exactly the shape a per-result cap cannot see.
    ///
    /// **A spill that cannot reach disk leaves its result inline, in full.**
    /// The result was under the per-result cap, so the model can still use it;
    /// truncating it would destroy content to defend a budget that is about
    /// context size, not correctness, and the failure is the disk's, not the
    /// result's. The budget therefore loses whenever the offload store does —
    /// deliberately, and the same way cc's per-message budget loses when its
    /// own persist fails.
    fn enforce_round_budget(&self, msg: &mut Message) {
        let mut results: Vec<(usize, usize)> = msg
            .content
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                ContentBlock::ToolResult {
                    content: ToolResultContent::Text(text),
                    ..
                } => Some((index, text.chars().count())),
                ContentBlock::ToolResult { .. }
                | ContentBlock::Text { .. }
                | ContentBlock::Thinking { .. }
                | ContentBlock::RedactedThinking { .. }
                | ContentBlock::Image { .. }
                | ContentBlock::ToolUse { .. } => None,
            })
            .collect();
        let mut total: usize = results.iter().map(|(_, chars)| chars).sum();
        if total <= ROUND_OFFLOAD_CAP_CHARS {
            return;
        }
        results.sort_by_key(|&(_, chars)| std::cmp::Reverse(chars));
        for (index, chars) in results {
            if total <= ROUND_OFFLOAD_CAP_CHARS {
                return;
            }
            // Every index came from exactly this pattern a moment ago.
            let ContentBlock::ToolResult {
                content: ToolResultContent::Text(text),
                ..
            } = &mut msg.content[index]
            else {
                continue;
            };
            let content = std::mem::take(text);
            match self.spill_to_disk(&content, chars) {
                Ok((pointer, _)) if pointer.chars().count() < chars => {
                    total = total - chars + pointer.chars().count();
                    *text = pointer;
                }
                // Spilling this one would make the round *bigger*: a preview
                // plus a path costs more than the result it replaces. Results
                // come largest first, so nothing left can do better either —
                // undo the write and stop. A round that is over budget purely
                // by having many small results has no spill that helps, and
                // spending the context on pointers instead of content would be
                // the worst of both.
                Ok((_, path)) => {
                    let _ = std::fs::remove_file(path);
                    *text = content;
                    return;
                }
                Err(_) => *text = content,
            }
        }
    }

    fn spill(&mut self, content: &str, chars: usize) -> String {
        match self.spill_to_disk(content, chars) {
            Ok((pointer, _)) => pointer,
            // Unlike a round-budget spill this one has no inline fallback: the
            // result is over the per-result cap, which is the size no single
            // result may enter the history at. Truncation is what is left.
            Err(e) => format!(
                "{preview}\n[offload to disk failed ({e}); output truncated]",
                preview = preview(content, chars)
            ),
        }
    }

    /// Write the whole result to the offload store and return what the model
    /// sees instead — a header line with the scale and the file's path, an
    /// optional shape line, then the head/tail preview — together with that
    /// path, so a caller that decides against the trade can take the file back
    /// out. `Err` means nothing was written and the caller still holds the only
    /// copy.
    fn spill_to_disk(&self, content: &str, chars: usize) -> std::io::Result<(String, PathBuf)> {
        let path = write_offload_file(&self.offload_dir, content)?;
        // cc's shape: hand over a path and let the general tools work on it, rather
        // than mint an opaque id for a reader that exists only to dereference it.
        // The advice is to extract *in place* — cc reads a 2 MB spec with
        // `python3 -c` printing three fields, never by pulling the file into the
        // conversation — and inside a program even that extraction costs no
        // context. Sandboxed bash can read this directory (the private state root
        // is denied for its credential, with the offload store carved back out)
        // but still cannot write it.
        // The scale comes *first* (chars, line count, path): a reader learns how
        // much was lost and how big the artifact is before reading a line of it,
        // which is what makes the line count usable for slicing in place.
        let pointer = format!(
            "[output truncated: {chars} chars, {lines} lines; full output saved to {path}]\n\
             {shape}{preview}\n[Query it in place instead of reading it back: bash with \
             `python3 -c '...'` over that path, printing only the fields you need, {POINTER_END}",
            chars = chars,
            lines = content.lines().count(),
            path = path.display(),
            shape = shape_hint(content)
                .map(|hint| format!("[{hint}]\n"))
                .unwrap_or_default(),
            preview = preview(content, chars),
        );
        Ok((pointer, path))
    }
}

/// How every offload pointer ends — which is how request reduction knows a
/// result is already a preview and leaves it alone.
const POINTER_END: &str = "so only what you extract enters the context]";

pub(crate) fn is_offload_pointer(text: &str) -> bool {
    text.ends_with(POINTER_END)
}

/// Write `content` to a fresh `off-*.txt`. Every file the model is pointed
/// at goes through here: the permission gate and the sandbox exempt offload
/// files by that name, so a new name would mean a new hole in both.
pub(crate) fn write_offload_file(dir: &Path, content: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let (_, path, mut file) = crate::resource_id::create_file(dir, "off-", ".txt")?;
    file.write_all(content.as_bytes())?;
    Ok(path)
}

/// Write through the session file; on failure stop persisting for the rest of
/// the session and leave the one error the front end will report. `None` means
/// the line reached the file — true too for a history that has no file, where
/// nothing is ever lost — and `Some` is the sequence the file had reached when
/// its writer was dropped, which the in-memory conversation continues from.
fn persist_into(
    rollout: &mut Option<Rollout>,
    failure: &mut Option<String>,
    write: impl FnOnce(&mut Rollout) -> std::io::Result<()>,
) -> Option<u64> {
    let Some(file) = rollout else {
        return None;
    };
    match write(file) {
        Ok(()) => None,
        Err(e) => {
            *failure = Some(e.to_string());
            let boundary = file.next_boundary();
            *rollout = None;
            Some(boundary)
        }
    }
}

struct SessionStubStore<'a> {
    offload_dir: &'a Path,
    rollout: &'a mut Option<Rollout>,
    failure: &'a mut Option<String>,
    memory_boundary: &'a mut u64,
}

impl StubStore for SessionStubStore<'_> {
    fn save_original(&mut self, content: &str) -> std::io::Result<PathBuf> {
        write_offload_file(self.offload_dir, content)
    }

    fn record(&mut self, stub: &FrozenStub) -> bool {
        let dropped = persist_into(self.rollout, self.failure, |rollout| {
            rollout.append_request_stub(stub)
        });
        if let Some(boundary) = dropped {
            *self.memory_boundary = (*self.memory_boundary).max(boundary);
        }
        dropped.is_none()
    }
}

/// The head and tail a spilled result keeps in the history, with the middle
/// marked as dropped and *how much* was dropped, so a reader can judge whether
/// the file is worth querying. Shared by both spill outcomes so a failed
/// offload reads the same as a successful one up to the pointer.
/// Written by both spill outcomes, from the char count the caller already
/// measured. `char_indices` finds the two slice ends without building the head
/// and tail as separate `String`s of chars first.
fn preview(content: &str, chars: usize) -> String {
    let head_end = content
        .char_indices()
        .nth(HEAD_CHARS)
        .map_or(content.len(), |(index, _)| index);
    let tail_start = content
        .char_indices()
        .rev()
        .nth(TAIL_CHARS - 1)
        .map_or(0, |(index, _)| index);
    let head = &content[..head_end];
    let tail = &content[tail_start..];
    // Both sections may overlap on short input, which is what keeps this
    // function's output independent of how much content there was.
    let omitted = chars.saturating_sub(HEAD_CHARS.min(chars) + TAIL_CHARS.min(chars));
    format!("{head}\n…[{omitted} chars truncated]…\n{tail}")
}

/// A one-line description of a structured artifact, so a preview of head and
/// tail is not all the reader gets. Line-oriented data needs nothing here: the
/// pointer's line count is its record count. The parse is bounded, and a body
/// that does not parse as JSON (truncated mid-value, or simply not JSON) yields
/// no line at all — the header already says it was truncated.
///
/// Every bound here exists because a key name is attacker-controlled text of any
/// length: this line *replaces* the result that overflowed the per-result cap, so
/// it must stay far below that cap rather than becoming a second oversized body.
fn shape_hint(content: &str) -> Option<String> {
    const MAX_PARSE_BYTES: usize = 4 * 1024 * 1024;
    const MAX_KEYS: usize = 12;
    const MAX_KEY_CHARS: usize = 40;
    const MAX_HINT_CHARS: usize = 600;
    if content.len() > MAX_PARSE_BYTES {
        return None;
    }
    let trimmed = content.trim_start();
    if !trimmed.starts_with(['{', '[']) {
        return None;
    }
    let hint = match serde_json::from_str::<serde_json::Value>(trimmed).ok()? {
        serde_json::Value::Array(items) => format!("JSON array: {} items", items.len()),
        serde_json::Value::Object(map) => {
            let keys: Vec<String> = map
                .keys()
                .take(MAX_KEYS)
                .map(|key| clipped(key, MAX_KEY_CHARS))
                .collect();
            let rest = map.len().saturating_sub(keys.len());
            let more = if rest == 0 {
                String::new()
            } else {
                format!(", … +{rest}")
            };
            format!("JSON object: {} keys: {}{more}", map.len(), keys.join(", "))
        }
        _ => return None,
    };
    Some(clipped(&hint, MAX_HINT_CHARS))
}

/// `text` cut to at most `max` characters, marked when anything was dropped.
fn clipped(text: &str, max: usize) -> String {
    kloop_protocol::clip_chars(text, max, "…").into_owned()
}

#[derive(Debug)]
enum ProviderSwitchCommitError {
    History(kloop_provider::ProviderFailure),
    Persistence(std::io::Error),
}

#[derive(Debug)]
pub enum ProviderSwitchError {
    Route(crate::provider_route::SwitchError),
    History(kloop_provider::ProviderFailure),
    Persistence(std::io::Error),
}

impl std::fmt::Display for ProviderSwitchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Route(error) => write!(formatter, "{error}"),
            Self::History(error) => write!(formatter, "{error}"),
            Self::Persistence(error) => {
                write!(formatter, "provider route persistence failed: {error}")
            }
        }
    }
}

impl std::error::Error for ProviderSwitchError {}

fn render_instruction_attachments(messages: &mut [Message]) {
    for message in messages {
        message.render_subdirectory_instructions();
    }
}

fn provider_request_view(
    messages: &[Message],
    routes: &[ProviderRouteReceipt],
    attempt: &FrozenProviderAttempt,
) -> Result<Vec<Message>, kloop_provider::ProviderFailure> {
    let active = routes.last().ok_or_else(|| {
        kloop_provider::ProviderFailure::protocol("provider route timeline is missing")
    })?;
    if active.route_revision != attempt.identity().route_revision
        || active.provider_id != attempt.identity().provider_id
        || active.api_family != attempt.identity().api_family
        || active.endpoint_fingerprint != attempt.identity().endpoint_fingerprint
        || active.thinking_signature != attempt.provider().thinking_signature_policy()
    {
        return Err(kloop_provider::ProviderFailure::protocol(
            "frozen provider attempt does not match the active durable route",
        ));
    }

    let mut projected = Vec::with_capacity(messages.len());
    for message in messages {
        if !message.has_reasoning() {
            projected.push(message.clone());
            continue;
        }
        let source = message.provider_provenance.as_ref().ok_or_else(|| {
            kloop_provider::ProviderFailure::protocol(
                "reasoning history is missing provider route provenance",
            )
        })?;
        // Same five rules the rollout validator applies to the same provenance;
        // only the wording is ours. A line boundary is not one of them here — a
        // request view has no lines.
        let source_index = crate::provider_route::validate_provenance(
            source,
            routes,
            crate::provider_route::ReasoningShape::of(message),
            /*origin_line_boundary*/ None,
        )
        .map_err(|mismatch| {
            kloop_provider::ProviderFailure::protocol(match mismatch {
                ProvenanceMismatch::UnknownRevision => {
                    "reasoning history references an unknown provider route revision"
                }
                ProvenanceMismatch::OriginOutsideInterval => {
                    "reasoning history origin lies outside its provider route interval"
                }
                // Not reachable while this caller passes no line boundary;
                // spelled out rather than panicking, so a later caller that does
                // pass one gets an error instead of an abort.
                ProvenanceMismatch::OriginNotOnItsLine => {
                    "reasoning history origin does not match its recorded line boundary"
                }
                ProvenanceMismatch::IdentityMismatch => {
                    "reasoning history provenance does not match its producing route"
                }
                ProvenanceMismatch::BlockShapeMismatch => {
                    "reasoning history block shape does not match its producing API family"
                }
            })
        })?;

        let signature_mismatch = attempt.provider().thinking_signature_policy()
            == Some(kloop_protocol::ThinkingSignaturePolicy::Required)
            && message
                .content
                .iter()
                .any(ContentBlock::has_unsigned_thinking);
        // 不比较 revision：改 effort、A → B → A 切回都会推进 revision，发回去的仍是同一个
        // 模型自己的推理。
        if !signature_mismatch && source.exact_replay_compatible(attempt.identity()) {
            if attempt.identity().api_family == ProviderApiFamily::OpenAiChatCompletions {
                projected.extend(chat_replay_view(message));
            } else {
                projected.push(message.clone());
            }
            continue;
        }
        // Either durable change kind authorizes the strip: a `/provider` the user
        // typed, or the `Reopened` hop a session takes when it comes back on a
        // different route. Both are recorded, both are visible in the
        // transcript, and refusing the second would leave a reopened session
        // able to open but unable to take a turn.
        let sanctioned_switch = source.route_revision < active.route_revision
            && routes[source_index + 1..].iter().any(|route| {
                matches!(
                    route.source,
                    ProviderRouteSource::ExplicitSwitch | ProviderRouteSource::Reopened
                )
            });
        if !sanctioned_switch {
            return Err(kloop_provider::ProviderFailure::protocol(
                "reasoning mismatch is not authorized by a durable explicit provider switch",
            ));
        }
        let mut message = message.clone();
        // 一条消息的推理一起投影，避免把同一推理链中的已签名片段单独拼回请求。
        message.content = message
            .content
            .into_iter()
            .filter_map(ContentBlock::into_without_reasoning)
            .collect();
        message.provider_provenance = None;
        if message.role != Role::Assistant || !message.content.is_empty() {
            projected.push(message);
        }
    }
    Ok(projected)
}

/// Chat 没有 provider 级签名契约，同一路由上的推理能不能回放，看每个 Thinking 块自己记录
/// 的来源（plan 324）。空签名（旧会话、没有来源）或解不开的签名证明不了能原样写回，剥掉；
/// 推理剥光后与换路由时一样清掉 provenance，空的 assistant 消息不发。
fn chat_replay_view(message: &Message) -> Option<Message> {
    let assistant = message.role == Role::Assistant;
    let mut message = message.clone();
    message.content = std::mem::take(&mut message.content)
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Thinking { ref signature, .. }
                if assistant
                    && kloop_provider::ChatReasoningSignature::decode(signature).is_some() =>
            {
                Some(block)
            }
            block => block.into_without_reasoning(),
        })
        .collect();
    if !message.has_reasoning() {
        message.provider_provenance = None;
    }
    (!assistant || !message.content.is_empty()).then_some(message)
}

/// The token estimate every context number in the session is built from: an
/// ASCII byte is a quarter token (the ~4 chars/token rule for English, code and
/// JSON), and every other character is one token. Counting bytes alone put a
/// CJK character — three UTF-8 bytes — at three quarters of a token, where
/// tokenizers spend one or more. Bytes are classified one at a time (ASCII, or
/// the lead byte of a multi-byte character), so a counter can be fed in chunks
/// that split a character without miscounting it.
#[derive(Default)]
struct TokenCounter {
    ascii: u64,
    other_chars: u64,
}

impl TokenCounter {
    fn tokens(&self) -> u64 {
        self.ascii.div_ceil(4) + self.other_chars
    }
}

impl std::io::Write for TokenCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for &byte in buf {
            match byte {
                0x00..=0x7f => self.ascii += 1,
                // Continuation bytes belong to the character already counted.
                0x80..=0xbf => {}
                0xc0..=0xff => self.other_chars += 1,
            }
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// [`TokenCounter`] over plain text: a system prompt, an injected message.
pub fn estimate_text_tokens(text: &str) -> u64 {
    let mut counter = TokenCounter::default();
    let _ = std::io::Write::write(&mut counter, text.as_bytes());
    counter.tokens()
}

/// [`TokenCounter`] over one tool definition as the provider reads it: name,
/// description, and the serialized schema.
pub fn estimate_tool_def_tokens(tool: &kloop_protocol::ToolDef) -> u64 {
    let mut counter = TokenCounter::default();
    let _ = std::io::Write::write(&mut counter, tool.name.as_bytes());
    let _ = std::io::Write::write(&mut counter, tool.description.as_bytes());
    let _ = serde_json::to_writer(&mut counter, &tool.schema);
    counter.tokens()
}

/// What one image costs the context estimate. The APIs bill visual tokens by
/// the resolution they downscale the image to — low thousands per image — not
/// by the base64 payload, which inflates 4/3 over the raw bytes. Serializing
/// the data put a 400 KB screenshot near 130 000 tokens and made an ordinary
/// conversation look like it was over the window, so a large image triggered
/// predictive compaction and a `/context` number that was wrong by two orders
/// of magnitude. The estimate only feeds overflow prediction, where erring high
/// is harmless; decoding every header on every round would not buy enough to
/// pay for itself.
pub const ESTIMATED_IMAGE_TOKENS: u64 = 1600;

/// [`TokenCounter`] over the provider-visible message form. Internal replay
/// provenance is persisted with history but never enters the provider prompt,
/// so it must not inflate context estimates. Images are counted at
/// [`ESTIMATED_IMAGE_TOKENS`] each and their `data` is never serialized, at the
/// top level or inside a tool result's block list.
pub fn estimate_message_tokens(message: &Message) -> u64 {
    // Count while serializing, without materializing the string — this runs
    // per message on every predictive-overflow check and every compaction
    // candidate.
    let mut counter = TokenCounter::default();
    let mut images = 0u64;
    let _ = serde_json::to_writer(&mut counter, &message.role);
    for block in &message.content {
        count_block_tokens(&mut counter, block, &mut images);
    }
    for attachment in &message.subdirectory_instructions {
        let _ = serde_json::to_writer(&mut counter, &attachment.text);
    }
    counter.tokens() + images * ESTIMATED_IMAGE_TOKENS
}

/// 按 [`estimate_message_tokens`] 的同一规则估一个块，给按块类型拆分该估算的调用方：
/// 自己序列化图片 `data` 的拆分会让一张截图那一行比它所在消息高出两个数量级。
pub fn estimate_block_tokens(block: &ContentBlock) -> u64 {
    let mut counter = TokenCounter::default();
    let mut images = 0u64;
    count_block_tokens(&mut counter, block, &mut images);
    counter.tokens() + images * ESTIMATED_IMAGE_TOKENS
}

fn count_block_tokens(counter: &mut TokenCounter, block: &ContentBlock, images: &mut u64) {
    match block {
        ContentBlock::Image { .. } => *images += 1,
        ContentBlock::ToolResult {
            tool_use_id,
            content: ToolResultContent::Blocks(blocks),
            is_error,
        } => {
            #[derive(serde::Serialize)]
            struct Head<'a> {
                tool_use_id: &'a str,
                content: [(); 0],
                is_error: bool,
            }
            let _ = serde_json::to_writer(
                &mut *counter,
                &Head {
                    tool_use_id,
                    content: [],
                    is_error: *is_error,
                },
            );
            for block in blocks {
                count_block_tokens(counter, block, images);
            }
        }
        other => {
            let _ = serde_json::to_writer(counter, other);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    #[test]
    fn a_mark_reads_what_came_after_it_even_across_a_compaction() {
        let dir = temp_dir("history-mark");
        let mut history = History::new(dir.path().to_path_buf());
        let text = Message::user_text;
        history.record(text("before"));
        let mark = history.mark();
        assert_eq!(history.since(mark), []);
        history.record(text("after"));
        assert_eq!(history.since(mark), [text("after")]);

        history.replace_all(vec![text("summary"), text("after")]);
        history.record(text("later"));
        assert_eq!(
            history.since(mark),
            [text("summary"), text("after"), text("later")],
            "the old position means nothing in the new list"
        );
        let mark = history.mark();
        history.record(text("last"));
        assert_eq!(history.since(mark), [text("last")]);
    }

    fn signature_route(
        policy: kloop_provider::ThinkingSignaturePolicy,
    ) -> (
        std::sync::Arc<crate::provider_route::ProviderCatalog>,
        FrozenProviderRoute,
    ) {
        crate::provider_route::ProviderCatalog::from_provider(
            "messages",
            kloop_provider::Provider::Anthropic {
                cred: kloop_provider::Credential::api_key("test-key"),
                base: "https://example.invalid".into(),
                prompt_cache: false,
                thinking_signature: policy,
            },
            "test-model",
            vec!["test-model".into()],
        )
        .unwrap()
    }

    #[test]
    fn thinking_signature_change_reopens_and_projects_without_rewriting_history() {
        use kloop_provider::ThinkingSignaturePolicy::{Optional, Required};

        let (_, optional) = signature_route(Optional);
        let (required_catalog, required) = signature_route(Required);
        let dir = temp_dir("signature-policy-reopen");
        std::fs::create_dir_all(dir.path()).unwrap();
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history
            .attach_rollout(Rollout::new_with_initial_route(session.clone(), &optional).unwrap());
        history.record(Message::user_text("question"));
        history.record_provider_assistant(
            vec![
                ContentBlock::Thinking {
                    thinking: "unsigned thought".into(),
                    signature: String::new(),
                },
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "record_note".into(),
                    input: serde_json::json!({"body": "note"}),
                },
            ],
            &optional.primary_attempt(),
        );
        history.record(tool_result("recorded".into()));
        history.record_provider_assistant(
            vec![ContentBlock::Thinking {
                thinking: "reasoning only".into(),
                signature: String::new(),
            }],
            &optional.primary_attempt(),
        );
        history.record_provider_assistant(
            vec![
                ContentBlock::Thinking {
                    thinking: "signed thought".into(),
                    signature: "opaque".into(),
                },
                ContentBlock::Text {
                    text: "answer".into(),
                },
            ],
            &optional.primary_attempt(),
        );
        let canonical = history.messages().to_vec();
        let mut projected = canonical.clone();
        projected[1].content.remove(0);
        projected[1].provider_provenance = None;
        projected.remove(3);

        assert!(!optional.same_route(&required));
        assert!(
            history
                .provider_request_view(&required.primary_attempt())
                .is_err()
        );
        let (adopted, reopened) = history.adopt_provider_route(&required).unwrap();
        assert_eq!(adopted.revision(), 2);
        assert_eq!(reopened.unwrap().continuity, ReasoningContinuity::Filtered);
        assert_eq!(
            history
                .provider_request_view(&adopted.primary_attempt())
                .unwrap(),
            projected
        );
        assert_eq!(
            history
                .provider_request_view_for(&canonical, &adopted.primary_attempt())
                .unwrap(),
            projected,
        );
        assert_eq!(history.messages(), canonical);

        drop(history);
        let reread = crate::rollout::resume_session(&session).unwrap();
        let timeline = reread.snapshot.provider_routes.clone();
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline[1].source, ProviderRouteSource::Reopened);
        assert!(required_catalog.restore_route(&timeline[0]).is_err());
        let restored = required_catalog.restore_route(&timeline[1]).unwrap();
        assert_eq!(restored.revision(), 2);
        let mut history = History::resume(dir.path().to_path_buf(), reread);
        let (again, reopened) = history.adopt_provider_route(&required).unwrap();
        assert_eq!(reopened, None);
        assert_eq!(again.revision(), 2);
        assert_eq!(
            history
                .provider_request_view(&again.primary_attempt())
                .unwrap(),
            projected
        );
        let (restored, reopened) = history.adopt_provider_route(&optional).unwrap();
        assert_eq!(restored.revision(), 3);
        assert_eq!(reopened.unwrap().continuity, ReasoningContinuity::Preserved);
        assert_eq!(
            history
                .provider_request_view(&restored.primary_attempt())
                .unwrap(),
            canonical
        );
        assert_eq!(history.messages(), canonical);
        drop(history);
        std::fs::remove_dir_all(dir.path()).unwrap();
    }

    /// A Messages receipt always records its signature policy, so one without
    /// it matches no configured route: restoring it and projecting a request
    /// under it both refuse. There is no fallback that adopts the configured
    /// policy in its place.
    #[test]
    fn messages_receipt_without_signature_policy_matches_no_route() {
        use kloop_provider::ThinkingSignaturePolicy::Optional;

        let (catalog, route) = signature_route(Optional);
        let dir = temp_dir("signature-policy-missing");
        std::fs::create_dir_all(dir.path()).unwrap();
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(Rollout::new_with_initial_route(session.clone(), &route).unwrap());
        history.record_provider_assistant(
            vec![ContentBlock::Text {
                text: "answer".into(),
            }],
            &route.primary_attempt(),
        );
        drop(history);
        let stripped = std::fs::read_to_string(&session)
            .unwrap()
            .lines()
            .map(|line| {
                let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
                value.as_object_mut().unwrap().remove("thinking_signature");
                format!("{value}\n")
            })
            .collect::<String>();
        std::fs::write(&session, stripped).unwrap();

        let resumed = crate::rollout::resume_session(&session).unwrap();
        let receipt = resumed.snapshot.provider_routes.last().unwrap().clone();
        assert_eq!(receipt.thinking_signature, None);
        assert!(matches!(
            catalog.restore_route(&receipt),
            Err(crate::provider_route::SwitchError::RouteDrift(provider)) if provider == "messages"
        ));
        let history = History::resume(dir.path().to_path_buf(), resumed);
        assert!(
            history
                .provider_request_view(&route.primary_attempt())
                .is_err()
        );
        drop(history);
        std::fs::remove_dir_all(dir.path()).unwrap();
    }

    #[test]
    fn background_wait_memo_tracks_changed_and_cleared_reminders() {
        let dir = temp_dir("background-wait-memo");
        let mut history = History::new(dir.path().to_path_buf());
        let first =
            crate::tools::BackgroundShells::wait_reminder_for_ids(vec!["bg-1".into()]).unwrap();
        let second = crate::tools::BackgroundShells::wait_reminder_for_ids(vec![
            "bg-2".into(),
            "bg-1".into(),
        ])
        .unwrap();
        let mut expected = Vec::new();
        for reminder in [&first, &second] {
            assert!(history.record_background_wait_reminder(Some(reminder.clone())));
            assert_eq!(history.background_wait_reminder.as_ref(), Some(reminder));
            expected.push(Message::injected(
                kloop_protocol::Injected::Harness,
                reminder.clone(),
            ));
            assert!(!history.record_background_wait_reminder(Some(reminder.clone())));
            assert_eq!(history.messages(), expected);
        }
        assert!(!history.record_background_wait_reminder(
            crate::tools::BackgroundShells::wait_reminder_for_ids(vec![
                "bg-1".into(),
                "bg-2".into(),
            ])
        ));
        assert_eq!(history.messages(), expected);
        assert!(!history.record_background_wait_reminder(None));
        assert_eq!(history.background_wait_reminder, None);
        assert_eq!(history.messages(), expected);
        assert!(history.record_background_wait_reminder(Some(second.clone())));
        expected.push(Message::injected(kloop_protocol::Injected::Harness, second));
        assert_eq!(history.messages(), expected);
    }

    #[test]
    fn background_wait_memo_is_cleared_by_compaction_and_rebase() {
        let dir = temp_dir("background-wait-rewrite");
        let mut history = History::new(dir.path().to_path_buf());
        let reminder =
            crate::tools::BackgroundShells::wait_reminder_for_ids(vec!["bg-1".into()]).unwrap();
        let injected = Message::injected(kloop_protocol::Injected::Harness, reminder.clone());
        assert!(history.record_background_wait_reminder(Some(reminder.clone())));
        let summary = Message::injected(kloop_protocol::Injected::ContextSummary, "compacted");
        history.replace_all(vec![summary.clone()]);
        assert_eq!(history.background_wait_reminder, None);
        assert!(history.record_background_wait_reminder(Some(reminder.clone())));
        assert_eq!(history.messages(), &[summary, injected.clone()]);

        let session_path = dir.path().join("branch.jsonl");
        let mut branch = History::new(dir.path().to_path_buf());
        branch.attach_rollout(Rollout::new(session_path.clone()));
        let input = Message::user_text("rewound work");
        branch.record(input.clone());
        drop(branch);
        history.rebase(crate::rollout::resume_session(&session_path).unwrap());
        assert_eq!(history.background_wait_reminder, None);
        assert_eq!(history.messages(), std::slice::from_ref(&input));
        assert!(history.record_background_wait_reminder(Some(reminder)));
        assert_eq!(history.messages(), &[input, injected]);
        assert_eq!(
            crate::rollout::load_session(&session_path).unwrap(),
            history.messages()
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn the_estimate_counts_ascii_by_the_quarter_and_other_characters_whole() {
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("abcd"), 1);
        assert_eq!(estimate_text_tokens("abcde"), 2);
        // Three bytes each: bytes/4 would have said 2 for these three.
        assert_eq!(estimate_text_tokens("看一眼"), 3);
        assert_eq!(estimate_text_tokens("ls 看一眼"), 1 + 3);
        assert_eq!(estimate_text_tokens("🙂"), 1);
    }

    /// serde_json hands the writer arbitrary chunks; a character split across
    /// two of them is still one character.
    #[test]
    fn a_character_split_across_writes_is_counted_once() {
        use std::io::Write as _;
        let bytes = "看".as_bytes();
        let mut counter = TokenCounter::default();
        counter.write_all(&bytes[..1]).unwrap();
        counter.write_all(&bytes[1..]).unwrap();
        assert_eq!(counter.tokens(), 1);
    }

    /// An image is context at the cost of what the model sees, not of its
    /// base64 payload: the same picture at 100× the bytes costs the same, and
    /// the difference from the text-only message is the fixed per-image charge.
    /// A tool result's nested image is charged the same way and its payload is
    /// never serialized.
    #[test]
    fn images_cost_a_fixed_estimate_not_their_payload() {
        let image = |data: String| ContentBlock::Image {
            source: kloop_protocol::ImageSource::Base64 {
                media_type: "image/png".into(),
                data,
            },
        };
        let small = Message::user_with_blocks("look at this", vec![image("iVBORw0KGgo".into())]);
        let large =
            Message::user_with_blocks("look at this", vec![image("iVBORw0KGgo".repeat(100_000))]);
        assert_eq!(
            estimate_message_tokens(&small),
            estimate_message_tokens(&large)
        );
        assert_eq!(
            estimate_message_tokens(&large),
            estimate_message_tokens(&Message::user_text("look at this")) + ESTIMATED_IMAGE_TOKENS
        );

        let nested = Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: ToolResultContent::Blocks(vec![
                ContentBlock::Text {
                    text: "rendered".into(),
                },
                image("iVBORw0KGgo".repeat(100_000)),
            ]),
            is_error: false,
        }]);
        let nested_small = Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: ToolResultContent::Blocks(vec![
                ContentBlock::Text {
                    text: "rendered".into(),
                },
                image("iVBORw0KGgo".into()),
            ]),
            is_error: false,
        }]);
        assert_eq!(
            estimate_message_tokens(&nested),
            estimate_message_tokens(&nested_small),
            "a nested image's base64 data must not be counted"
        );
        assert!(estimate_message_tokens(&nested) < 2_000);
    }
    use kloop_protocol::Role;

    fn tool_result(content: String) -> Message {
        Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: content.into(),
            is_error: false,
        }])
    }

    /// The spilled file's stem, read back out of the path the pointer names —
    /// the only place it appears now that the id is not a model-facing handle.
    fn pointer_id(pointer: &str) -> String {
        let start = pointer.find("off-").expect("pointer names the file");
        pointer[start..].split_once(".txt").unwrap().0.to_string()
    }

    /// Slicing the preview by byte offsets found through `char_indices` must
    /// not change one byte of what the char-collecting shape produced, including
    /// the overlap short inputs keep.
    #[test]
    fn the_preview_matches_the_char_collecting_shape() {
        fn reference(content: &str) -> String {
            let head: String = content.chars().take(HEAD_CHARS).collect();
            let tail_rev: Vec<char> = content.chars().rev().take(TAIL_CHARS).collect();
            let tail: String = tail_rev.into_iter().rev().collect();
            let omitted = content
                .chars()
                .count()
                .saturating_sub(head.chars().count() + tail.chars().count());
            format!("{head}\n…[{omitted} chars truncated]…\n{tail}")
        }
        let inputs = [
            String::new(),
            "a".into(),
            "x".repeat(HEAD_CHARS),
            "x".repeat(HEAD_CHARS + 1),
            "y".repeat(HEAD_CHARS + TAIL_CHARS),
            "z".repeat(HEAD_CHARS + TAIL_CHARS + 1),
            "中".repeat(OFFLOAD_CAP_CHARS + 1),
            "line\n".repeat(400),
        ];
        for content in inputs {
            assert_eq!(
                preview(&content, content.chars().count()),
                reference(&content)
            );
        }
    }

    #[test]
    fn oversized_tool_result_is_offloaded_with_pointer() {
        let dir = temp_dir("spill");
        let mut h = History::new(dir.path().to_path_buf());
        let big = "x".repeat(OFFLOAD_CAP_CHARS + 1_000);
        h.record(tool_result(big.clone()));

        let ContentBlock::ToolResult { content, .. } = &h.messages()[0].content[0] else {
            panic!("expected tool result");
        };
        let content = content.as_text();
        assert!(content.chars().count() < OFFLOAD_CAP_CHARS);
        assert!(content.contains("chars truncated]…"));
        assert!(content.contains("saved to"));
        let id = pointer_id(&content);
        let on_disk = std::fs::read_to_string(dir.path().join(format!("{id}.txt"))).unwrap();
        assert_eq!(on_disk, big);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// cc's shape: the pointer names a path and the size, and points at querying
    /// the file in place with the shell. No id, no reader tool to dereference one,
    /// and no wrapper primitive — cc reads a 2 MB spec with `python3 -c`.
    #[test]
    fn the_offload_pointer_names_a_path_and_says_to_query_it_in_place() {
        let dir = temp_dir("spill-path");
        let mut h = History::new(dir.path().to_path_buf());
        let big = "x".repeat(OFFLOAD_CAP_CHARS + 1_000);
        h.record(tool_result(big.clone()));

        let ContentBlock::ToolResult { content, .. } = &h.messages()[0].content[0] else {
            panic!("expected tool result");
        };
        let content = content.as_text();
        let path = dir.path().join(format!("{}.txt", pointer_id(&content)));
        // The scale leads: chars, the line count (what makes slicing in place
        // possible), and where the artifact is.
        assert!(
            content.starts_with(&format!(
                "[output truncated: {} chars, 1 lines; full output saved to {}]",
                big.chars().count(),
                path.display()
            )),
            "{content}"
        );
        assert!(content.contains("chars truncated]…"), "{content}");
        assert!(content.contains("python3 -c"), "{content}");
        assert!(content.contains("Query it in place"), "{content}");
        // `is_offload_pointer` is how request reduction recognises a result that
        // is already a preview: the sentence that ends the pointer must stay last.
        assert!(super::is_offload_pointer(&content), "{content}");
        // The retired vocabulary must not come back: no id, no reader tool.
        assert!(!content.contains("read_offloaded"), "{content}");
        assert!(!content.contains("id=off-"), "{content}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), big);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A JSON artifact says what it is: head and tail alone cannot show how many
    /// records there are, and a line count says nothing for a single-line array.
    #[test]
    fn a_structured_spill_describes_its_shape() {
        assert_eq!(
            super::shape_hint(r#"[{"id":1},{"id":2},{"id":3}]"#).unwrap(),
            "JSON array: 3 items"
        );
        assert_eq!(
            super::shape_hint(r#"{"a":1,"b":2}"#).unwrap(),
            "JSON object: 2 keys: a, b"
        );
        let wide: String = format!(
            "{{{}}}",
            (0..20)
                .map(|i| format!(r#""k{i}":{i}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let hint = super::shape_hint(&wide).unwrap();
        assert!(hint.starts_with("JSON object: 20 keys: k0"), "{hint}");
        assert!(hint.ends_with("… +8"), "{hint}");

        // Truncated JSON parses as nothing, and neither does prose; both get no
        // shape line rather than a guess.
        assert!(super::shape_hint("[{\"id\":1},{\"id").is_none());
        assert!(super::shape_hint("just some text").is_none());
        assert!(super::shape_hint("\"a quoted string\"").is_none());
        // Past the parse bound the line is skipped without parsing at all.
        let huge = format!("[{}]", "1,".repeat(3 * 1024 * 1024));
        assert!(huge.len() > 4 * 1024 * 1024);
        assert!(super::shape_hint(&huge).is_none());

        // A key is attacker-controlled text of any length. Naming it without
        // clipping would put a body-sized line into the pointer that replaces an
        // oversized result — over the very cap that caused the spill.
        let hostile = format!(r#"{{"{}":1,"b":2}}"#, "k".repeat(5_000));
        let hint = super::shape_hint(&hostile).unwrap();
        assert!(hint.chars().count() <= 600, "{}", hint.chars().count());
        // (serde_json's map is sorted, so the clipped key is not necessarily
        // first — the assertion does not depend on that.)
        assert!(hint.starts_with("JSON object: 2 keys: "), "{hint}");
        assert!(hint.contains("kkk"), "{hint}");
        assert!(hint.contains('…'), "{hint}");
        assert!(!hint.contains(&"k".repeat(41)), "{hint}");
    }

    /// The pointer *replaces* a result that overflowed the per-result cap, so it
    /// must itself stay under it — for every shape, including a hostile one.
    ///
    /// The key is sized to leave the buggy pointer *between* the two caps: a
    /// longer one puts the pointer over `ROUND_OFFLOAD_CAP_CHARS`, and the round
    /// budget then spills the pointer again and hands back a short preview of it,
    /// which makes this test pass on the very code it is meant to catch.
    #[test]
    fn a_spilled_result_stays_under_the_cap_that_triggered_it() {
        let dir = temp_dir("spill-shape-bound");
        let mut h = History::new(dir.path().to_path_buf());
        let hostile = format!(r#"{{"{}":1}}"#, "k".repeat(40_000));
        assert!(hostile.chars().count() > OFFLOAD_CAP_CHARS);
        assert!(hostile.chars().count() < ROUND_OFFLOAD_CAP_CHARS);
        h.record(tool_result(hostile.clone()));

        let ContentBlock::ToolResult { content, .. } = &h.messages()[0].content[0] else {
            panic!("expected tool result");
        };
        let content = content.as_text();
        assert!(
            content.chars().count() < OFFLOAD_CAP_CHARS,
            "pointer is {} chars",
            content.chars().count()
        );
        // And the pointer still names the *artifact*: a second spill under the
        // round budget would leave this file holding a pointer instead.
        let on_disk =
            std::fs::read_to_string(dir.path().join(format!("{}.txt", pointer_id(&content))))
                .unwrap();
        assert_eq!(on_disk, hostile);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// One round's tool results, in request order.
    fn tool_results(results: &[(&str, String)]) -> Message {
        Message::tool_results(
            results
                .iter()
                .map(|(id, content)| ContentBlock::ToolResult {
                    tool_use_id: (*id).into(),
                    content: content.clone().into(),
                    is_error: false,
                })
                .collect(),
        )
    }

    fn recorded_text(h: &History, index: usize) -> String {
        let ContentBlock::ToolResult { content, .. } = &h.messages()[0].content[index] else {
            panic!("expected tool result");
        };
        content.as_text().into_owned()
    }

    #[test]
    fn subdirectory_instructions_survive_round_offload_resume_and_fork() {
        let (_, route) = signature_route(kloop_provider::ThinkingSignaturePolicy::Optional);
        let dir = temp_dir("subdirectory-round-offload");
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(Rollout::new_with_initial_route(session.clone(), &route).unwrap());
        history.record(Message::user_text("read the files"));
        let round = vec![
            ("largest", "a".repeat(31_000)),
            ("b", "b".repeat(27_000)),
            ("c", "c".repeat(27_000)),
            ("d", "d".repeat(27_000)),
            ("e", "e".repeat(27_000)),
        ];
        history.record(Message::assistant(
            round
                .iter()
                .map(|(id, _)| ContentBlock::ToolUse {
                    id: (*id).into(),
                    name: "read_file".into(),
                    input: serde_json::json!({"path": id}),
                })
                .collect(),
        ));
        let mut results = tool_results(&round);
        results
            .subdirectory_instructions
            .push(kloop_protocol::SubdirectoryInstruction {
                tool_use_id: "largest".into(),
                directory: dir.path().join("pkg"),
                text: "run the package checks".repeat(40),
            });
        let instruction = results.subdirectory_instructions[0].text.clone();
        history.record(results);
        let ContentBlock::ToolResult { content, .. } = &history.messages()[2].content[0] else {
            panic!("expected the largest result");
        };
        let preview = content.as_text();
        assert!(preview.contains("Query it in place"));
        let expected = format!("{preview}\n{instruction}");
        let attempt = route.primary_attempt();
        let check_request = |history: &History| {
            let request = history.provider_request_view(&attempt).unwrap();
            let ContentBlock::ToolResult { content, .. } = &request[2].content[0] else {
                panic!("expected the largest result in the request");
            };
            assert_eq!(content.as_text(), expected);
            assert!(request[2].subdirectory_instructions.is_empty());
            assert_eq!(
                &request[2].content[1..],
                &history.messages()[2].content[1..]
            );
        };
        check_request(&history);
        drop(history);

        let mut resumed = History::resume(
            dir.path().to_path_buf(),
            crate::rollout::resume_session(&session).unwrap(),
        );
        check_request(&resumed);
        let fork = crate::rollout::fork_session(&session, None, dir.path()).unwrap();
        let branched = resumed.branch(crate::rollout::resume_session(&fork).unwrap());
        check_request(&branched);

        resumed.replace_all(vec![Message::injected(
            kloop_protocol::Injected::ContextSummary,
            instruction,
        )]);
        assert!(resumed.messages()[0].subdirectory_instructions.is_empty());
        let replayed = crate::rollout::load_session(&session).unwrap();
        assert_eq!(replayed, resumed.messages());
    }

    #[test]
    fn subdirectory_instructions_remain_in_the_request_after_a_read_is_stubbed() {
        let (_, route) = signature_route(kloop_provider::ThinkingSignaturePolicy::Optional);
        let dir = temp_dir("subdirectory-stub");
        let mut history = History::new(dir.path().to_path_buf());
        history.ensure_initial_provider_route(&route).unwrap();
        let read = |id: &str| {
            Message::assistant(vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "read_file".into(),
                input: serde_json::json!({"path": "pkg/main.rs"}),
            }])
        };
        history.record(read("first"));
        let numbered = |content: &str| {
            (1..=100)
                .map(|line| format!("{line}\t{content}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let file_body = numbered(&"original contents ".repeat(4));
        let mut first = tool_results(&[("first", file_body.clone())]);
        first
            .subdirectory_instructions
            .push(kloop_protocol::SubdirectoryInstruction {
                tool_use_id: "first".into(),
                directory: dir.path().join("pkg"),
                text: "run the package checks".into(),
            });
        history.record(first);
        history.record(read("second"));
        history.record(tool_results(&[("second", numbered("new contents"))]));
        let attempt = route.primary_attempt();
        let request = history
            .request_view(
                &attempt,
                Some(&RequestReduction {
                    cwd: dir.path(),
                    now: std::time::SystemTime::now(),
                    identity: attempt.identity(),
                }),
            )
            .unwrap();
        let ContentBlock::ToolResult { content, .. } = &request[1].content[0] else {
            panic!("expected the stubbed result");
        };
        let visible = content.as_text();
        assert!(visible.contains("superseded by a later read_file"));
        assert!(visible.ends_with("\nrun the package checks"));
        let ContentBlock::ToolResult { content, .. } = &history.messages()[1].content[0] else {
            panic!("expected the recorded result");
        };
        assert_eq!(content.as_text(), file_body);
        assert_eq!(history.messages_as_sent().0, request);
    }

    /// Ten results that each clear the per-result cap put 175 000 chars into
    /// one round. The two largest go to disk — largest first, not first-come —
    /// and the round stops spilling the moment it is back under budget.
    #[test]
    fn a_wide_round_spills_its_largest_results_until_it_is_under_budget() {
        let dir = temp_dir("round-budget");
        let mut h = History::new(dir.path().to_path_buf());
        let round: Vec<(&str, String)> = vec![
            ("c", "c".repeat(30_000)),
            ("s0", "0".repeat(5_000)),
            ("a", "a".repeat(31_000)),
            ("s1", "1".repeat(5_000)),
            ("d", "d".repeat(29_500)),
            ("s2", "2".repeat(5_000)),
            ("b", "b".repeat(30_500)),
            ("s3", "3".repeat(5_000)),
            ("e", "e".repeat(29_000)),
            ("s4", "4".repeat(5_000)),
        ];
        assert!(
            round
                .iter()
                .all(|(_, text)| text.chars().count() < OFFLOAD_CAP_CHARS)
        );
        h.record(tool_results(&round));

        // Every result is still there, in request order.
        let ids: Vec<&str> = h.messages()[0]
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::ToolResult { tool_use_id, .. } => tool_use_id.as_str(),
                other => panic!("expected tool result, got {other:?}"),
            })
            .collect();
        assert_eq!(
            ids,
            vec!["c", "s0", "a", "s1", "d", "s2", "b", "s3", "e", "s4"]
        );

        // Only the two largest were spilled, and each is a pointer to its own
        // file holding the whole result.
        for (index, id) in [(2, "a"), (6, "b")] {
            let text = recorded_text(&h, index);
            assert!(text.contains("Query it in place"), "{id}: {text}");
            let path = dir.path().join(format!("{}.txt", pointer_id(&text)));
            let original = &round.iter().find(|(name, _)| *name == id).unwrap().1;
            assert_eq!(&std::fs::read_to_string(&path).unwrap(), original);
        }
        for (index, (id, original)) in round.iter().enumerate() {
            if index == 2 || index == 6 {
                continue;
            }
            assert_eq!(
                &recorded_text(&h, index),
                original,
                "{id} was not left alone"
            );
        }

        let total: usize = (0..round.len())
            .map(|index| recorded_text(&h, index).chars().count())
            .sum();
        assert!(total <= ROUND_OFFLOAD_CAP_CHARS, "{total}");
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// Over budget purely by count: 80 results of 1 800 chars each. Every one
    /// of them is smaller than the preview-plus-path that would replace it, so
    /// spilling would cost context rather than save it. The round stays inline
    /// and the store keeps nothing.
    #[test]
    fn a_round_of_results_too_small_to_shrink_is_left_alone() {
        let dir = temp_dir("round-budget-small");
        let _ = std::fs::remove_dir_all(dir.path());
        let mut h = History::new(dir.path().to_path_buf());
        let round: Vec<(String, String)> = (0..80)
            .map(|n| (format!("t{n}"), "s".repeat(1_800)))
            .collect();
        let round: Vec<(&str, String)> = round
            .iter()
            .map(|(id, text)| (id.as_str(), text.clone()))
            .collect();
        let total: usize = round.iter().map(|(_, text)| text.chars().count()).sum();
        assert!(total > ROUND_OFFLOAD_CAP_CHARS, "{total}");

        let msg = tool_results(&round);
        h.record(msg.clone());
        assert_eq!(h.messages(), [msg].as_slice());
        assert_eq!(
            std::fs::read_dir(dir.path())
                .map(Iterator::count)
                .unwrap_or(0),
            0,
            "a spill that could not help was left on disk"
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A round under budget is recorded byte for byte, and nothing reaches the
    /// offload store — the directory is not even created.
    #[test]
    fn a_round_under_budget_is_recorded_verbatim() {
        let dir = temp_dir("round-budget-under");
        let _ = std::fs::remove_dir_all(dir.path());
        let mut h = History::new(dir.path().to_path_buf());
        let round = vec![
            ("t1", "a".repeat(31_000)),
            ("t2", "b".repeat(31_000)),
            ("t3", "c".repeat(31_000)),
        ];
        let msg = tool_results(&round);
        h.record(msg.clone());

        assert_eq!(h.messages(), [msg].as_slice());
        assert!(
            !dir.path().exists(),
            "an under-budget round touched the offload store"
        );
    }

    /// Two budgets, two answers when the disk says no. A round-budget spill
    /// keeps its result inline in full — it was under the per-result cap, so
    /// losing content to defend a context budget would be the worse trade. A
    /// per-result spill has no such option and still truncates.
    #[test]
    fn a_spill_that_cannot_reach_disk_stays_inline_for_the_round_budget_only() {
        let root = temp_dir("round-budget-no-disk");
        let dir = root.path().join("offload");
        // A file where the offload directory should be: create_dir_all fails.
        // It lives inside the TempDir so even a failed assertion cleans it up.
        std::fs::write(&dir, "not a directory").unwrap();

        let mut h = History::new(dir.clone());
        let round = vec![
            ("t1", "a".repeat(31_000)),
            ("t2", "b".repeat(31_000)),
            ("t3", "c".repeat(31_000)),
            ("t4", "d".repeat(31_000)),
            ("t5", "e".repeat(31_000)),
        ];
        let msg = tool_results(&round);
        h.record(msg.clone());
        assert_eq!(h.messages(), [msg].as_slice());

        h.record(tool_result("z".repeat(OFFLOAD_CAP_CHARS + 1_000)));
        let ContentBlock::ToolResult { content, .. } = &h.messages()[1].content[0] else {
            panic!("expected tool result");
        };
        let truncated = content.as_text();
        assert!(truncated.contains("offload to disk failed"), "{truncated}");
        assert!(truncated.contains("output truncated"), "{truncated}");
        assert!(truncated.chars().count() < OFFLOAD_CAP_CHARS, "{truncated}");
    }

    #[test]
    fn machine_injected_text_reuses_the_offload_store() {
        let dir = temp_dir("inbox-spill");
        let mut history = History::new(dir.path().to_path_buf());
        assert_eq!(history.offload_text("small".into()), "small");

        let big = "result".repeat(OFFLOAD_CAP_CHARS / 6 + 200);
        let preview = history.offload_text(big.clone());
        assert!(preview.contains("chars truncated]…"), "{preview}");
        assert!(preview.contains("saved to"), "{preview}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(format!("{}.txt", pointer_id(&preview))))
                .unwrap(),
            big
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn estimated_tokens_anchor_math() {
        let dir = temp_dir("anchor");
        let mut h = History::new(dir.path().to_path_buf());
        h.record(Message::user_text("earlier message"));
        // Provider reports the real context size for everything so far.
        h.note_usage(1_000);
        assert_eq!(h.estimated_tokens(), 1_000);
        // Items after the anchor add their char-heuristic estimate on top.
        let tail = Message::user_text("x".repeat(400));
        let tail_estimate = estimate_message_tokens(&tail);
        h.record(tail.clone());
        assert_eq!(h.estimated_tokens(), 1_000 + tail_estimate);
        // Compaction (replace_all) invalidates the anchor: pure estimate again.
        h.replace_all(vec![tail.clone()]);
        assert_eq!(h.estimated_tokens(), tail_estimate);
    }

    #[test]
    fn replay_provenance_does_not_count_toward_context_estimates() {
        let content = vec![ContentBlock::Thinking {
            thinking: "summary".into(),
            signature: "opaque".into(),
        }];
        let plain = Message::assistant(content.clone());
        let bound = Message::assistant_from_provider(
            content,
            kloop_protocol::ProviderResponseProvenance {
                route_revision: 1,
                route_boundary: 2,
                provider_id: "responses".into(),
                api_family: kloop_protocol::ProviderApiFamily::OpenAiResponses,
                endpoint_fingerprint: "endpoint-sha256".into(),
                model: "wire-model".into(),
            },
        );

        assert_eq!(
            estimate_message_tokens(&bound),
            estimate_message_tokens(&plain)
        );
    }

    #[test]
    fn offload_ids_unique_across_histories() {
        // Parent and sub-agent share the offload dir; exclusive allocation
        // must keep their spill files from clobbering each other.
        let dir = temp_dir("shared");
        let mut a = History::new(dir.path().to_path_buf());
        let mut b = History::new(dir.path().to_path_buf());
        a.record(tool_result("a".repeat(OFFLOAD_CAP_CHARS + 1_000)));
        b.record(tool_result("b".repeat(OFFLOAD_CAP_CHARS + 1_000)));
        let id_of = |h: &History| {
            let ContentBlock::ToolResult { content, .. } = &h.messages()[0].content[0] else {
                panic!("expected tool result");
            };
            let content = content.as_text();
            pointer_id(&content)
        };
        assert_ne!(id_of(&a), id_of(&b));
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn only_oversized_blocks_in_a_message_are_offloaded() {
        let dir = temp_dir("mixed");
        let mut h = History::new(dir.path().to_path_buf());
        h.record(Message::tool_results(vec![
            ContentBlock::ToolResult {
                tool_use_id: "small".into(),
                content: "tiny".into(),
                is_error: false,
            },
            ContentBlock::ToolResult {
                tool_use_id: "big".into(),
                content: "z".repeat(OFFLOAD_CAP_CHARS + 1_000).into(),
                is_error: false,
            },
        ]));
        let ContentBlock::ToolResult { content, .. } = &h.messages()[0].content[0] else {
            panic!()
        };
        assert_eq!(content.as_text(), "tiny");
        let ContentBlock::ToolResult { content, .. } = &h.messages()[0].content[1] else {
            panic!()
        };
        assert!(content.as_text().contains("saved to"));
    }

    #[test]
    fn record_and_replace_all_write_through_to_rollout() {
        let dir = temp_dir("writethrough");
        let session = dir.path().join("session.jsonl");
        let mut h = History::new(dir.path().to_path_buf());
        h.attach_rollout(Rollout::new(session.clone()));
        h.record(Message::user_text("first"));
        h.record(Message::assistant(vec![ContentBlock::Text {
            text: "reply".into(),
        }]));
        h.replace_all(vec![Message::user_text("[summary]")]);
        h.record(Message::user_text("after compaction"));

        // The file replays to exactly the in-memory history, compaction included.
        let loaded = crate::rollout::load_session(&session).unwrap();
        assert_eq!(loaded, h.messages());
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn provider_usage_writes_through_and_survives_compaction() {
        let dir = temp_dir("usage-writethrough");
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(Rollout::new(session.clone()));
        let record = ProviderUsageRecord {
            provider_id: "test".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            route_revision: 1,
            model: "mock".into(),
            operation: crate::usage::UsageOperation::Sampling,
            usage: kloop_protocol::Usage {
                input_tokens: 1,
                output_tokens: 2,
                cache_read_input_tokens: 3,
                cache_creation_input_tokens: 4,
            },
        };
        history.record_provider_usage(record.clone());
        history.replace_all(Vec::new());

        assert_eq!(
            history.provider_usage().records(),
            std::slice::from_ref(&record)
        );
        drop(history);
        assert_eq!(
            crate::rollout::resume_session(&session)
                .unwrap()
                .provider_usage
                .records(),
            &[record]
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn resumed_history_installs_items_without_reappending() {
        let dir = temp_dir("resume");
        let session = dir.path().join("session.jsonl");
        let mut rollout = Rollout::new(session.clone());
        rollout
            .append_message(&Message::user_text("earlier"))
            .unwrap();
        drop(rollout);

        let resumed = crate::rollout::resume_session(&session).unwrap();
        let mut h = History::resume(dir.path().to_path_buf(), resumed);
        assert_eq!(h.messages(), &[Message::user_text("earlier")]);
        // New records append after the resumed content, once each.
        h.record(Message::user_text("later"));
        assert_eq!(
            crate::rollout::load_session(&session).unwrap(),
            h.messages()
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn provider_message_after_queued_approval_can_be_resumed() {
        use crate::permissions::{ApprovalAnswer, ApprovalDoor, ApprovalRecord, AskReason};
        use kloop_provider::ThinkingSignaturePolicy::Optional;

        let (_, route) = signature_route(Optional);
        let dir = temp_dir("provider-message-after-approval");
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(Rollout::new_with_initial_route(session.clone(), &route).unwrap());
        history.record(Message::user_text("question"));
        history.approval_backlog().lock().unwrap().push((
            "background-tool".into(),
            ApprovalRecord {
                door: ApprovalDoor::Gate,
                tool: "bash".into(),
                reason: AskReason::Uncontained,
                detail: "make install".into(),
                keys: Vec::new(),
                rules: Vec::new(),
                offered: Vec::new(),
                answer: ApprovalAnswer::Denied,
            },
        ));
        history.record_provider_assistant(
            vec![ContentBlock::Text {
                text: "answer".into(),
            }],
            &route.primary_attempt(),
        );
        let expected = history.messages().to_vec();
        drop(history);

        let resumed = crate::rollout::resume_session(&session).unwrap();
        assert_eq!(resumed.messages(), expected);
        let raw = std::fs::read_to_string(&session).unwrap();
        let lines: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[2]["type"], "approval");
        assert_eq!(lines[2]["tool_use_id"], "background-tool");
        assert_eq!(lines[3]["type"], "message");
    }

    #[test]
    fn rebase_rewinds_onto_a_fork_and_redirects_writes() {
        use crate::rollout::fork_session;
        let dir = temp_dir("rebase");
        let session = dir.path().join("session.jsonl");
        let mut h = History::new(dir.path().to_path_buf());
        h.attach_rollout(Rollout::new(session.clone()));
        h.record(Message::user_text("one"));
        h.record(Message::assistant(vec![ContentBlock::Text {
            text: "done".into(),
        }]));
        h.record(Message::user_text("two"));
        h.record(Message::assistant(vec![ContentBlock::Text {
            text: "bye".into(),
        }]));

        // Fork before the "two" turn (route receipt + two message lines) and
        // rewind the live history onto that branch.
        let fork_path = fork_session(&session, Some(3), dir.path()).unwrap();
        let resumed = crate::rollout::resume_session(&fork_path).unwrap();
        h.rebase(resumed);
        assert_eq!(
            h.messages(),
            &[
                Message::user_text("one"),
                Message::assistant(vec![ContentBlock::Text {
                    text: "done".into(),
                }]),
            ]
        );

        // New records land in the fork file; the original branch is untouched.
        h.record(Message::user_text("three"));
        assert_eq!(
            crate::rollout::load_session(&fork_path).unwrap(),
            h.messages()
        );
        assert_eq!(
            crate::rollout::load_session(&session).unwrap().len(),
            4,
            "the original branch keeps its full history"
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// Plan 283 review: a question a background call asked before a rewind
    /// belongs to the conversation being left. It is written to that file, and
    /// the branch starts with a backlog of its own — nothing the old journal
    /// drops in later lands in the branch.
    #[test]
    fn rebase_leaves_pending_questions_with_the_old_branch() {
        use crate::rollout::fork_session;
        let dir = temp_dir("rebase-backlog");
        let session = dir.path().join("session.jsonl");
        let mut h = History::new(dir.path().to_path_buf());
        h.attach_rollout(Rollout::new(session.clone()));
        h.record(Message::user_text("one"));
        h.record(Message::assistant(vec![ContentBlock::Text {
            text: "done".into(),
        }]));
        let record = crate::permissions::ApprovalRecord {
            door: crate::permissions::ApprovalDoor::Gate,
            tool: "bash".into(),
            reason: crate::permissions::AskReason::Uncontained,
            detail: "make install".into(),
            keys: Vec::new(),
            rules: Vec::new(),
            offered: vec![crate::permissions::ApprovalScope::Once],
            answer: crate::permissions::ApprovalAnswer::Denied,
        };
        let old_backlog = h.approval_backlog();
        old_backlog
            .lock()
            .unwrap()
            .push(("before-rewind".into(), record.clone()));

        let fork_path = fork_session(&session, Some(3), dir.path()).unwrap();
        h.rebase(crate::rollout::resume_session(&fork_path).unwrap());
        old_backlog
            .lock()
            .unwrap()
            .push(("after-rewind".into(), record));
        h.record(Message::user_text("three"));

        let approvals = |path: &std::path::Path| -> Vec<String> {
            std::fs::read_to_string(path)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|line| line["type"] == "approval")
                .map(|line| line["tool_use_id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(approvals(&session), vec!["before-rewind".to_string()]);
        assert_eq!(approvals(&fork_path), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn new_history_never_clobbers_existing_offloads() {
        let dir = temp_dir("counter");
        std::fs::create_dir_all(dir.path()).unwrap();
        // A file left behind by the session being resumed.
        std::fs::write(dir.path().join("off-0007.txt"), "old spill").unwrap();

        let mut h = History::new(dir.path().to_path_buf());
        h.record(tool_result("n".repeat(OFFLOAD_CAP_CHARS + 1_000)));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("off-0007.txt")).unwrap(),
            "old spill",
            "the resumed session's spill file must survive new spills"
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn explicit_switch_filters_request_view_and_switching_back_restores_reasoning() {
        use std::sync::Arc;

        use crate::provider_route::EffortRequest;
        use crate::provider_route::ProviderCatalog;
        use crate::provider_route::ProviderCatalogEntry;
        use crate::provider_route::SessionProviderState;
        use crate::provider_route::SwitchOutcome;
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::Provider;

        let fingerprint = Provider::mock(Vec::new()).endpoint_fingerprint();
        let entry = |id: &str, second_model: Option<&str>| ProviderCatalogEntry {
            id: id.into(),
            api_family: ProviderApiFamily::Mock,
            endpoint_fingerprint: fingerprint.clone(),
            default_model: format!("{id}-model"),
            models: second_model.map_or_else(
                || vec![format!("{id}-model")],
                |second| vec![format!("{id}-model"), second.to_string()],
            ),
            context_window: None,
            max_output_tokens: None,
            availability: ProviderAvailabilityCode::Ready,
            default_effort: None,
            factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
        };
        let catalog = Arc::new(
            ProviderCatalog::new(vec![entry("a", None), entry("b", Some("b-fallback"))]).unwrap(),
        );
        let initial = catalog.initial_route("a", None).unwrap();
        let state = SessionProviderState::from_route(Arc::clone(&catalog), initial.clone());
        let dir = temp_dir("provider-switch-view");
        let mut history = History::new(dir.path().to_path_buf());
        history.ensure_initial_provider_route(&initial).unwrap();
        history.record(Message::user_text("question"));
        history.record_provider_assistant(
            vec![
                ContentBlock::Thinking {
                    thinking: "readable reasoning".into(),
                    signature: "opaque".into(),
                },
                ContentBlock::ToolResult {
                    tool_use_id: "nested".into(),
                    content: ToolResultContent::Blocks(vec![
                        ContentBlock::Text {
                            text: "keep nested text".into(),
                        },
                        ContentBlock::Thinking {
                            thinking: "nested reasoning".into(),
                            signature: "nested opaque".into(),
                        },
                    ]),
                    is_error: false,
                },
                ContentBlock::Text {
                    text: "answer".into(),
                },
            ],
            &initial.primary_attempt(),
        );
        let canonical = history.messages().to_vec();

        let changed = history
            .switch_provider(&state, 1, "b", None, EffortRequest::Inherit)
            .unwrap();
        assert!(matches!(
            changed,
            SwitchOutcome::Changed {
                continuity: ReasoningContinuity::Filtered,
                ..
            }
        ));
        let route_b = state.freeze();
        let view_b = history
            .provider_request_view(&route_b.primary_attempt())
            .unwrap();
        assert_eq!(
            view_b[1].content,
            vec![
                ContentBlock::ToolResult {
                    tool_use_id: "nested".into(),
                    content: ToolResultContent::Blocks(vec![ContentBlock::Text {
                        text: "keep nested text".into(),
                    }]),
                    is_error: false,
                },
                ContentBlock::Text {
                    text: "answer".into()
                },
            ]
        );
        assert_eq!(history.messages(), canonical.as_slice());
        history
            .switch_provider(&state, 2, "a", None, EffortRequest::Inherit)
            .unwrap();
        let view_a = history
            .provider_request_view(&state.freeze().primary_attempt())
            .unwrap();
        assert_eq!(view_a, canonical);
    }

    #[test]
    fn chat_request_view_validates_source_then_removes_reasoning() {
        use std::sync::Arc;

        use crate::provider_route::EffortRequest;
        use crate::provider_route::ProviderCatalog;
        use crate::provider_route::ProviderCatalogEntry;
        use crate::provider_route::SessionProviderState;
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::Provider;

        let source_provider = Provider::mock(Vec::new());
        let source_fingerprint = source_provider.endpoint_fingerprint();
        let chat_provider = || Provider::OpenAiCompat {
            cred: kloop_provider::Credential::bearer("unused"),
            base: "https://chat.invalid".into(),
            output_cap_field: kloop_provider::ChatOutputCapField::MaxTokens,
        };
        let chat_fingerprint = chat_provider().endpoint_fingerprint();
        let catalog = Arc::new(
            ProviderCatalog::new(vec![
                ProviderCatalogEntry {
                    id: "source".into(),
                    api_family: ProviderApiFamily::Mock,
                    endpoint_fingerprint: source_fingerprint,
                    default_model: "source-model".into(),
                    models: vec!["source-model".into()],
                    context_window: None,
                    max_output_tokens: None,
                    availability: ProviderAvailabilityCode::Ready,
                    default_effort: None,
                    factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
                },
                ProviderCatalogEntry {
                    id: "chat".into(),
                    api_family: ProviderApiFamily::OpenAiChatCompletions,
                    endpoint_fingerprint: chat_fingerprint,
                    default_model: "chat-model".into(),
                    models: vec!["chat-model".into()],
                    context_window: None,
                    max_output_tokens: None,
                    availability: ProviderAvailabilityCode::Ready,
                    default_effort: None,
                    factory: Arc::new(move || Ok(chat_provider())),
                },
            ])
            .unwrap(),
        );
        let initial = catalog.initial_route("source", None).unwrap();
        let state = SessionProviderState::from_route(catalog, initial.clone());
        let dir = temp_dir("chat-request-view");
        let mut history = History::new(dir.path().to_path_buf());
        history.ensure_initial_provider_route(&initial).unwrap();
        history.record(Message::user_text("question"));
        history.record_provider_assistant(
            vec![
                ContentBlock::Thinking {
                    thinking: "private".into(),
                    signature: "opaque".into(),
                },
                ContentBlock::Text {
                    text: "answer".into(),
                },
            ],
            &initial.primary_attempt(),
        );

        history
            .switch_provider(&state, 1, "chat", None, EffortRequest::Inherit)
            .unwrap();
        let view = history
            .provider_request_view(&state.freeze().primary_attempt())
            .unwrap();
        assert_eq!(
            view[1].content,
            vec![ContentBlock::Text {
                text: "answer".into(),
            }]
        );
        assert_eq!(view[1].provider_provenance, None);
    }

    /// A chat service's `functions.read_file:0` is a 400 on the Anthropic rail,
    /// and translating it is the adapter's job (plan 207). Here, one layer up,
    /// the switch must see nothing: the request view is still the canonical
    /// history, so the switch reads as `Preserved`, and the rollout keeps the id
    /// the service minted.
    #[test]
    fn a_switch_leaves_foreign_tool_ids_to_the_adapter() {
        use std::sync::Arc;

        use crate::provider_route::EffortRequest;
        use crate::provider_route::ProviderCatalog;
        use crate::provider_route::ProviderCatalogEntry;
        use crate::provider_route::SessionProviderState;
        use crate::provider_route::SwitchOutcome;
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::Provider;

        let chat = || Provider::OpenAiCompat {
            cred: kloop_provider::Credential::bearer("unused"),
            base: "https://chat.invalid".into(),
            output_cap_field: kloop_provider::ChatOutputCapField::MaxTokens,
        };
        let anthropic = || Provider::Anthropic {
            cred: kloop_provider::Credential::api_key("unused"),
            base: "https://anthropic.invalid".into(),
            prompt_cache: true,
            thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
        };
        let entry = |id: &str, factory: fn() -> Provider| ProviderCatalogEntry {
            id: id.into(),
            api_family: factory().api_family(),
            endpoint_fingerprint: factory().endpoint_fingerprint(),
            default_model: format!("{id}-model"),
            models: vec![format!("{id}-model")],
            context_window: None,
            max_output_tokens: None,
            availability: ProviderAvailabilityCode::Ready,
            default_effort: None,
            factory: Arc::new(move || Ok(factory())),
        };
        let catalog = Arc::new(
            ProviderCatalog::new(vec![entry("chat", chat), entry("anthropic", anthropic)]).unwrap(),
        );
        let initial = catalog.initial_route("chat", None).unwrap();
        let state = SessionProviderState::from_route(Arc::clone(&catalog), initial.clone());
        let dir = temp_dir("switch-foreign-tool-ids");
        let _ = std::fs::remove_dir_all(dir.path());
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(Rollout::new_with_initial_route(session.clone(), &initial).unwrap());
        history.record(Message::user_text("read a"));
        history.record_provider_assistant(
            vec![ContentBlock::ToolUse {
                id: "functions.read_file:0".into(),
                name: "read_file".into(),
                input: serde_json::json!({"path": "a"}),
            }],
            &initial.primary_attempt(),
        );
        history.record(tool_results(&[("functions.read_file:0", "ok".into())]));
        let canonical = history.messages().to_vec();

        let changed = history
            .switch_provider(&state, 1, "anthropic", None, EffortRequest::Inherit)
            .unwrap();
        assert!(matches!(
            changed,
            SwitchOutcome::Changed {
                continuity: ReasoningContinuity::Preserved,
                ..
            }
        ));
        let view = history
            .provider_request_view(&state.freeze().primary_attempt())
            .unwrap();
        assert_eq!(view, canonical);
        drop(history);
        let reread = crate::rollout::resume_session(&session).unwrap();
        assert_eq!(reread.messages(), canonical);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    fn chat_catalog(ids: &[&str]) -> std::sync::Arc<crate::provider_route::ProviderCatalog> {
        use crate::provider_route::{ProviderCatalog, ProviderCatalogEntry};
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::Provider;

        let entries = ids
            .iter()
            .map(|id| {
                let base = format!("https://{id}.invalid");
                let make = move || Provider::OpenAiCompat {
                    cred: kloop_provider::Credential::bearer("unused"),
                    base: base.clone(),
                    output_cap_field: kloop_provider::ChatOutputCapField::MaxTokens,
                };
                ProviderCatalogEntry {
                    id: id.to_string(),
                    api_family: ProviderApiFamily::OpenAiChatCompletions,
                    endpoint_fingerprint: make().endpoint_fingerprint(),
                    default_model: "chat-model".into(),
                    models: vec!["chat-model".into(), "other-model".into()],
                    context_window: None,
                    max_output_tokens: None,
                    availability: ProviderAvailabilityCode::Ready,
                    default_effort: None,
                    factory: std::sync::Arc::new(move || Ok(make())),
                }
            })
            .collect();
        std::sync::Arc::new(ProviderCatalog::new(entries).unwrap())
    }

    fn chat_thinking(text: &str, signature: String) -> ContentBlock {
        ContentBlock::Thinking {
            thinking: text.into(),
            signature,
        }
    }

    fn reasoning_content() -> String {
        kloop_provider::ChatReasoningSignature::Field {
            name: kloop_provider::ChatReasoningField::ReasoningContent,
        }
        .encode()
    }

    /// The same message with its reasoning stripped, as a route change leaves it.
    fn without_reasoning(message: &Message) -> Message {
        let mut message = message.clone();
        message
            .content
            .retain(|block| !matches!(block, ContentBlock::Thinking { .. }));
        message.provider_provenance = None;
        message
    }

    /// Chat 推理按块自己记录的来源回放（plan 324）：同一路由上带 Chat 签名的推理连同
    /// provenance 原样保留；空签名（旧会话、没有来源）和别的轨的签名证明不了能原样写回，
    /// 剥掉——同一条消息里可回放的块照留，剥光时清掉 provenance，只剩推理的消息整条不发。
    /// transcript 不被改写。
    #[test]
    fn chat_reasoning_replays_on_its_own_route_by_signature() {
        let catalog = chat_catalog(&["chat"]);
        let route = catalog.initial_route("chat", None).unwrap();
        let dir = temp_dir("chat-self-reasoning");
        let mut history = History::new(dir.path().to_path_buf());
        history.ensure_initial_provider_route(&route).unwrap();
        let attempt = route.primary_attempt();
        history.record(Message::user_text("question"));
        history.record_provider_assistant(
            vec![
                chat_thinking("signed", reasoning_content()),
                ContentBlock::Text {
                    text: "answer".into(),
                },
            ],
            &attempt,
        );
        history.record(Message::user_text("again"));
        history.record_provider_assistant(
            vec![
                chat_thinking("no source", String::new()),
                ContentBlock::Text {
                    text: "second".into(),
                },
            ],
            &attempt,
        );
        history.record(Message::user_text("mixed"));
        history.record_provider_assistant(
            vec![
                chat_thinking("kept", reasoning_content()),
                chat_thinking("foreign", "anthropic-signature".into()),
                ContentBlock::Text {
                    text: "third".into(),
                },
            ],
            &attempt,
        );
        history.record(Message::user_text("cut off"));
        history.record_provider_assistant(
            vec![chat_thinking("only reasoning", String::new())],
            &attempt,
        );
        let canonical = history.messages().to_vec();

        let mut mixed = canonical[5].clone();
        mixed.content.remove(1);
        assert_eq!(
            history.provider_request_view(&attempt).unwrap(),
            vec![
                canonical[0].clone(),
                canonical[1].clone(),
                canonical[2].clone(),
                without_reasoning(&canonical[3]),
                canonical[4].clone(),
                mixed,
                canonical[6].clone(),
            ]
        );
        assert_eq!(history.messages(), canonical);
    }

    /// 回放看的是 provider / endpoint / 模型，不看 revision：只改 effort 推进了 revision，
    /// 推理照常回放；A → B → A 切回后 A 自己的推理照常回放，B 期间的消息不带推理。签名随
    /// 消息落盘，恢复会话后投影不变。
    #[test]
    fn chat_reasoning_follows_the_model_not_the_revision() {
        use crate::provider_route::{EffortRequest, SessionProviderState};

        let catalog = chat_catalog(&["a", "b"]);
        let state = SessionProviderState::new(std::sync::Arc::clone(&catalog), "a", None).unwrap();
        let initial = state.freeze();
        let dir = temp_dir("chat-reasoning-revisions");
        let _ = std::fs::remove_dir_all(dir.path());
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(Rollout::new_with_initial_route(session.clone(), &initial).unwrap());
        history.record(Message::user_text("question"));
        history.record_provider_assistant(
            vec![
                chat_thinking("a reasons", reasoning_content()),
                ContentBlock::ToolUse {
                    id: "call".into(),
                    name: "read_file".into(),
                    input: serde_json::json!({"path": "a"}),
                },
            ],
            &initial.primary_attempt(),
        );
        history.record(tool_results(&[("call", "ok".into())]));

        history
            .switch_provider(
                &state,
                1,
                "a",
                None,
                EffortRequest::Set(Some(kloop_protocol::ReasoningEffort::High)),
            )
            .unwrap();
        assert_eq!(state.freeze().revision(), 2);
        assert_eq!(
            history
                .provider_request_view(&state.freeze().primary_attempt())
                .unwrap(),
            history.messages()
        );

        history
            .switch_provider(&state, 2, "b", None, EffortRequest::Inherit)
            .unwrap();
        let on_b = state.freeze();
        assert_eq!(
            history
                .provider_request_view(&on_b.primary_attempt())
                .unwrap()[1],
            without_reasoning(&history.messages()[1])
        );
        history.record(Message::user_text("next"));
        history.record_provider_assistant(
            vec![
                chat_thinking("b reasons", reasoning_content()),
                ContentBlock::Text {
                    text: "b answer".into(),
                },
            ],
            &on_b.primary_attempt(),
        );
        assert_eq!(
            history
                .provider_request_view(&on_b.primary_attempt())
                .unwrap()[4],
            history.messages()[4]
        );

        history
            .switch_provider(&state, 3, "a", None, EffortRequest::Inherit)
            .unwrap();
        let canonical = history.messages().to_vec();
        let back_on_a = vec![
            canonical[0].clone(),
            canonical[1].clone(),
            canonical[2].clone(),
            canonical[3].clone(),
            without_reasoning(&canonical[4]),
        ];
        assert_eq!(
            history
                .provider_request_view(&state.freeze().primary_attempt())
                .unwrap(),
            back_on_a
        );
        assert_eq!(history.messages(), canonical);

        drop(history);
        let mut resumed = History::resume(
            dir.path().to_path_buf(),
            crate::rollout::resume_session(&session).unwrap(),
        );
        assert_eq!(resumed.messages(), canonical);
        let (route, reopened) = resumed.adopt_provider_route(&state.freeze()).unwrap();
        assert_eq!(reopened, None);
        assert_eq!(
            resumed
                .provider_request_view(&route.primary_attempt())
                .unwrap(),
            back_on_a
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn rail_switch_matrix_preserves_tool_pairs_and_restores_compatible_reasoning() {
        use crate::provider_route::{
            EffortRequest, ProviderCatalog, ProviderCatalogEntry, SessionProviderState,
        };
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::{Credential, Provider};
        use std::sync::Arc;

        let mut entries = Vec::new();
        for (name, family) in [
            ("messages", ProviderApiFamily::AnthropicMessages),
            ("responses", ProviderApiFamily::OpenAiResponses),
            ("chat", ProviderApiFamily::OpenAiChatCompletions),
        ] {
            for profile in 0..2 {
                let id = format!("{name}-{profile}");
                let base = format!("https://{id}.invalid");
                let make_provider = move || match family {
                    ProviderApiFamily::AnthropicMessages => Provider::Anthropic {
                        cred: Credential::api_key("synthetic"),
                        base: base.clone(),
                        prompt_cache: true,
                        thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
                    },
                    ProviderApiFamily::OpenAiResponses => Provider::OpenAiResponses {
                        cred: Credential::bearer("synthetic"),
                        base: base.clone(),
                    },
                    ProviderApiFamily::OpenAiChatCompletions => Provider::OpenAiCompat {
                        cred: Credential::bearer("synthetic"),
                        base: base.clone(),
                        output_cap_field: kloop_provider::ChatOutputCapField::MaxTokens,
                    },
                    ProviderApiFamily::Mock => unreachable!(),
                };
                entries.push(ProviderCatalogEntry {
                    id,
                    api_family: family,
                    endpoint_fingerprint: make_provider().endpoint_fingerprint(),
                    default_model: "shared".into(),
                    models: vec!["shared".into(), "alternate".into()],
                    context_window: None,
                    max_output_tokens: None,
                    availability: ProviderAvailabilityCode::Ready,
                    default_effort: None,
                    factory: Arc::new(move || Ok(make_provider())),
                });
            }
        }
        let catalog = Arc::new(ProviderCatalog::new(entries).unwrap());
        let profiles = catalog.descriptors();
        let mut cases = 0;
        for source in &profiles {
            let targets = profiles
                .iter()
                .map(|target| (target.id.as_str(), "shared"))
                .chain(std::iter::once((source.id.as_str(), "alternate")));
            for (target, model) in targets {
                let state =
                    SessionProviderState::new(Arc::clone(&catalog), &source.id, None).unwrap();
                let initial = state.freeze();
                let dir = temp_dir("rail-switch-matrix");
                let mut history = History::new(dir.path().to_path_buf());
                history.ensure_initial_provider_route(&initial).unwrap();
                history.record(Message::user_text("question"));
                let mut blocks = vec![ContentBlock::Thinking {
                    thinking: "readable reasoning".into(),
                    signature: if source.api_family == ProviderApiFamily::OpenAiChatCompletions {
                        reasoning_content()
                    } else {
                        "opaque reasoning".into()
                    },
                }];
                if source.api_family == ProviderApiFamily::AnthropicMessages {
                    blocks.push(ContentBlock::RedactedThinking {
                        data: "redacted reasoning".into(),
                    });
                }
                blocks.extend([
                    ContentBlock::Text {
                        text: "keep this text".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "pair".into(),
                        name: "read_file".into(),
                        input: serde_json::json!({"path": "notes.txt"}),
                    },
                ]);
                history.record_provider_assistant(blocks, &initial.primary_attempt());
                history.record(Message::tool_results(vec![ContentBlock::ToolResult {
                    tool_use_id: "pair".into(),
                    content: ToolResultContent::Text("keep this result".into()),
                    is_error: false,
                }]));
                let canonical = history.messages().to_vec();
                let mut stripped = canonical.clone();
                stripped[1].content.retain(|block| {
                    !matches!(
                        block,
                        ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. }
                    )
                });
                stripped[1].provider_provenance = None;
                let original_view = history
                    .provider_request_view(&initial.primary_attempt())
                    .unwrap();
                history
                    .switch_provider(&state, 1, target, Some(model), EffortRequest::Inherit)
                    .unwrap();
                let next = state.freeze();
                let view = history
                    .provider_request_view(&next.primary_attempt())
                    .unwrap();
                let expected = if next.same_route(&initial) {
                    &canonical
                } else {
                    &stripped
                };
                assert_eq!(&view, expected, "{} -> {target}/{model}", source.id);
                assert_eq!(history.messages(), canonical);
                history
                    .switch_provider(
                        &state,
                        next.revision(),
                        &source.id,
                        Some("shared"),
                        EffortRequest::Inherit,
                    )
                    .unwrap();
                assert_eq!(
                    history
                        .provider_request_view(&state.freeze().primary_attempt())
                        .unwrap(),
                    original_view
                );
                assert_eq!(history.messages(), canonical);
                cases += 1;
            }
        }
        assert_eq!(cases, 42);
    }

    #[test]
    fn switch_cannot_authorize_malformed_reasoning_provenance() {
        use crate::provider_route::{EffortRequest, SessionProviderState};

        let (provider, seen) = kloop_provider::Provider::mock_recording(Vec::new());
        let cfg = crate::tools::testutil::TestConfig::new("switch-invalid-provenance")
            .provider(provider)
            .models("mock", &["mock", "other"])
            .build();
        for case in [
            "missing", "zero", "future", "provider", "model", "endpoint", "before", "late",
        ] {
            let state = SessionProviderState::from_route(
                std::sync::Arc::clone(&cfg.provider_catalog),
                cfg.provider_route.clone(),
            );
            let mut history = History::new(cfg.offload_dir.clone());
            history
                .ensure_initial_provider_route(&cfg.provider_route)
                .unwrap();
            history.record(Message::user_text("question"));
            history.record_provider_assistant(
                vec![ContentBlock::Thinking {
                    thinking: "reasoning".into(),
                    signature: "signature".into(),
                }],
                &cfg.provider_route.primary_attempt(),
            );
            let initial_boundary = history.provider_routes()[0].route_boundary;
            let switch_boundary = history.next_memory_boundary;
            let message = history.items.last_mut().unwrap();
            if case == "missing" {
                message.provider_provenance = None;
            } else {
                let provenance = message.provider_provenance.as_mut().unwrap();
                match case {
                    "zero" => provenance.route_revision = 0,
                    "future" => provenance.route_revision = 2,
                    "provider" => provenance.provider_id = "other".into(),
                    "model" => provenance.model = "other".into(),
                    "endpoint" => provenance.endpoint_fingerprint = "other-endpoint".into(),
                    "before" => provenance.route_boundary = initial_boundary,
                    "late" => provenance.route_boundary = switch_boundary,
                    _ => unreachable!(),
                }
            }
            let messages = history.messages().to_vec();
            let routes = history.provider_routes().to_vec();
            let remembered = state.remembered_models();
            assert!(
                matches!(
                    history.switch_provider(
                        &state,
                        1,
                        "test",
                        Some("other"),
                        EffortRequest::Inherit
                    ),
                    Err(ProviderSwitchError::History(_))
                ),
                "{case}"
            );
            assert_eq!(history.messages(), messages, "{case}");
            assert_eq!(history.provider_routes(), routes, "{case}");
            assert_eq!(
                state.active_route(),
                cfg.provider_route.public_route(),
                "{case}"
            );
            assert_eq!(state.remembered_models(), remembered, "{case}");
            assert!(seen.lock().unwrap().is_empty(), "{case}");
        }
    }

    #[test]
    fn route_append_failure_keeps_memory_state_and_remembered_model() {
        use std::sync::Arc;

        use crate::provider_route::EffortRequest;
        use crate::provider_route::ProviderCatalog;
        use crate::provider_route::ProviderCatalogEntry;
        use crate::provider_route::SessionProviderState;
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::Provider;

        let fingerprint = Provider::mock(Vec::new()).endpoint_fingerprint();
        let entry = |id: &str| ProviderCatalogEntry {
            id: id.into(),
            api_family: ProviderApiFamily::Mock,
            endpoint_fingerprint: fingerprint.clone(),
            default_model: format!("{id}-model"),
            models: vec![format!("{id}-model")],
            context_window: None,
            max_output_tokens: None,
            availability: ProviderAvailabilityCode::Ready,
            default_effort: None,
            factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
        };
        let catalog = Arc::new(ProviderCatalog::new(vec![entry("a"), entry("b")]).unwrap());
        let initial = catalog.initial_route("a", None).unwrap();
        let state = SessionProviderState::from_route(catalog, initial.clone());
        let root = temp_dir("route-persist-failure");
        let session = root.path().join("session.jsonl");
        let mut history = History::new(root.path().join("offload"));
        history.attach_rollout(Rollout::new_with_initial_route(session, &initial).unwrap());
        history.inject_append_failure();

        let error = history
            .switch_provider(&state, 1, "b", None, EffortRequest::Inherit)
            .unwrap_err();
        assert!(matches!(error, ProviderSwitchError::Persistence(_)));
        assert_eq!(state.active_route().revision, 1);
        assert_eq!(state.active_route().provider_id, "a");
        assert_eq!(state.remembered_models().get("b"), None);
        assert_eq!(history.provider_routes().len(), 1);
        // The failed route line poisoned the writer: it is dropped and the
        // failure kept, so the session carries on in memory and the front end
        // can say it rather than waiting for the next write to fail.
        assert!(history.take_persistence_failure().is_some());
        assert!(history.rollout_path().is_none());
        let _ = std::fs::remove_dir_all(root.path());
    }

    /// A failed direct write drops the writer and leaves the conversation in
    /// memory. Its next line has to follow every line that did land: a
    /// reasoning message stamped inside the previous route's interval is
    /// rejected on the next request, which would strand the memory-only
    /// session too.
    #[test]
    fn a_dropped_writer_keeps_later_messages_inside_the_current_route() {
        use kloop_provider::ThinkingSignaturePolicy::Optional;

        let (_, route) = signature_route(Optional);
        let dir = temp_dir("dropped-writer-boundary");
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(
            Rollout::new_with_initial_route(dir.path().join("session.jsonl"), &route).unwrap(),
        );
        history.record(Message::user_text("first"));
        for revision in [2, 3] {
            history
                .append_provider_route_changed(
                    &route.at_revision(revision).unwrap(),
                    ProviderRouteSource::ExplicitSwitch,
                    ReasoningContinuity::Preserved,
                )
                .unwrap();
        }
        history.inject_append_failure();
        assert!(
            history
                .append_provider_route_changed(
                    &route.at_revision(4).unwrap(),
                    ProviderRouteSource::ExplicitSwitch,
                    ReasoningContinuity::Preserved,
                )
                .is_err()
        );
        assert!(
            history.rollout_path().is_none(),
            "the failed route line dropped the writer"
        );

        let current = route.at_revision(3).unwrap();
        history.record_provider_assistant(
            vec![ContentBlock::Thinking {
                thinking: "answer".into(),
                signature: String::new(),
            }],
            &current.primary_attempt(),
        );
        let last = history.provider_routes().last().unwrap();
        let provenance = history
            .messages()
            .last()
            .unwrap()
            .provider_provenance
            .as_ref()
            .unwrap();
        assert!(
            provenance.route_boundary > last.route_boundary,
            "provenance boundary {} is not past the route's {}",
            provenance.route_boundary,
            last.route_boundary
        );
        assert!(
            history
                .provider_request_view(&current.primary_attempt())
                .is_ok()
        );
    }

    /// The dogfood failure of plan 132, and the rule it settled on: a session
    /// reopens on the route a brand-new session would open on. The provider it
    /// was written on may be gone from configuration (the failure that started
    /// this) or merely no longer the default (the rule) — either way the hop is
    /// recorded, said out loud, and not repeated on the next open.
    #[test]
    fn a_reopened_session_starts_on_the_route_it_is_opened_with() {
        use std::sync::Arc;

        use crate::provider_route::ProviderCatalog;
        use crate::provider_route::ProviderCatalogEntry;
        use crate::provider_route::SessionProviderState;
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::Provider;

        let dir = temp_dir("route-reopen");
        let _ = std::fs::remove_dir_all(dir.path());
        let session = dir.path().join("session.jsonl");
        let fingerprint = Provider::mock(Vec::new()).endpoint_fingerprint();
        let entry = |id: &str| ProviderCatalogEntry {
            id: id.into(),
            api_family: ProviderApiFamily::Mock,
            endpoint_fingerprint: fingerprint.clone(),
            default_model: format!("{id}-model"),
            models: vec![format!("{id}-model")],
            context_window: None,
            max_output_tokens: None,
            availability: ProviderAvailabilityCode::Ready,
            default_effort: None,
            factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
        };

        // The session as it was written: one turn on a provider named `gone`,
        // the assistant reply carrying reasoning bound to that route.
        let old_catalog = Arc::new(ProviderCatalog::new(vec![entry("gone")]).unwrap());
        let old_route = old_catalog.initial_route("gone", None).unwrap();
        let mut history = History::new(dir.path().to_path_buf());
        history
            .attach_rollout(Rollout::new_with_initial_route(session.clone(), &old_route).unwrap());
        history.record(Message::user_text("question"));
        history.record_provider_assistant(
            vec![
                ContentBlock::Thinking {
                    thinking: "reasoning from the old rail".into(),
                    signature: "opaque".into(),
                },
                ContentBlock::Text {
                    text: "answer".into(),
                },
            ],
            &old_route.primary_attempt(),
        );
        let canonical = history.messages().to_vec();

        // Configuration has since dropped `gone` and defaults to `kept`.
        let new_catalog = Arc::new(ProviderCatalog::new(vec![entry("kept")]).unwrap());
        let default_route = new_catalog.initial_route("kept", None).unwrap();
        let (adopted, reopened) = history.adopt_provider_route(&default_route).unwrap();
        assert_eq!(
            reopened,
            Some(crate::provider_route::RouteReopened {
                from_provider: "gone".into(),
                from_model: "gone-model".into(),
                to_provider: "kept".into(),
                to_model: "kept-model".into(),
                continuity: ReasoningContinuity::Filtered,
            })
        );
        assert_eq!(adopted.revision(), 2);
        assert_eq!(adopted.provider_id(), "kept");

        // The canonical transcript is untouched; only the request view drops the
        // reasoning the new rail cannot replay — which the `reopened` receipt,
        // like an explicit switch, is what authorizes.
        assert_eq!(history.messages(), canonical.as_slice());
        let view = history
            .provider_request_view(&adopted.primary_attempt())
            .unwrap();
        assert_eq!(
            view[1].content,
            vec![ContentBlock::Text {
                text: "answer".into()
            }]
        );

        // Re-reading the file accepts what the hop wrote, a timeline whose first
        // receipt names a provider no longer in the catalog restores anyway, and
        // opening again on the same default writes nothing: reopening twice must
        // not stack revisions.
        drop(history);
        let reread = crate::rollout::resume_session(&session).unwrap();
        let timeline = reread.snapshot.provider_routes.clone();
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline[1].source, ProviderRouteSource::Reopened);
        assert_eq!(timeline[1].provider_id, "kept");
        assert_eq!(timeline[1].continuity, ReasoningContinuity::Filtered);
        assert_eq!(
            SessionProviderState::from_timeline(Arc::clone(&new_catalog), &timeline)
                .unwrap()
                .active_route()
                .provider_id,
            "kept"
        );
        let mut resumed = History::resume(dir.path().to_path_buf(), reread);
        let (again, reopened) = resumed.adopt_provider_route(&default_route).unwrap();
        assert_eq!(reopened, None);
        assert_eq!(again.revision(), 2);
        assert_eq!(again.continuity(), ReasoningContinuity::Filtered);
        assert_eq!(resumed.provider_routes(), timeline.as_slice());

        // And the rule the user settled on: the provider it was written on is
        // still configured, but is no longer the default, so reopening moves —
        // an in-session `/provider` does not outlive the session that ran it.
        let both = Arc::new(ProviderCatalog::new(vec![entry("kept"), entry("other")]).unwrap());
        let other_default = both.initial_route("other", None).unwrap();
        let (moved, reopened) = resumed.adopt_provider_route(&other_default).unwrap();
        assert_eq!(
            reopened.map(|reopened| reopened.to_provider),
            Some("other".to_string())
        );
        assert_eq!(moved.revision(), 3);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A preamble-only session (a writer killed before its first turn) replays
    /// with no timeline. Opening it must write the initial route instead of
    /// adopting onto a timeline that does not exist — the CLI used to fail here
    /// while the server branched on `has_provider_route`.
    #[test]
    fn a_timeline_less_history_initializes_its_route() {
        use crate::provider_route::ProviderCatalog;
        use kloop_provider::Provider;

        let dir = temp_dir("no-route-timeline");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join("20260102-000002.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","id":"20260102-000002#1","ts":0,"format_version":1,"runtime":{"cwd":"/work"}}"#,
                "\n"
            ),
        )
        .unwrap();
        let (_, opening) = ProviderCatalog::from_provider(
            "test",
            Provider::mock(Vec::new()),
            "mock",
            vec!["mock".into()],
        )
        .unwrap();
        let mut history = History::resume(
            dir.path().to_path_buf(),
            crate::rollout::resume_session(&path).unwrap(),
        );
        assert!(!history.has_provider_route());

        let (route, reopened) = history
            .adopt_or_initialize_provider_route(&opening)
            .unwrap();
        assert_eq!(route.revision(), opening.revision());
        assert!(reopened.is_none());
        assert_eq!(history.provider_routes().len(), 1);

        // Once the timeline exists, opening adopts instead of writing
        // revision 1 again.
        let (again, reopened) = history
            .adopt_or_initialize_provider_route(&opening)
            .unwrap();
        assert_eq!(again.revision(), opening.revision());
        assert!(reopened.is_none());
        assert_eq!(history.provider_routes().len(), 1);
        drop(history);

        let reread = crate::rollout::inspect_session(&path).unwrap();
        assert_eq!(reread.snapshot().provider_routes.len(), 1);
        drop(reread);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn small_tool_result_kept_verbatim() {
        let dir = temp_dir("small");
        let mut h = History::new(dir.path().to_path_buf());
        h.record(tool_result("hello".into()));
        assert_eq!(
            h.messages()[0],
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "hello".into(),
                    is_error: false,
                }],
                provider_provenance: None,
                injected: None,
                subdirectory_instructions: Vec::new(),
            }
        );
    }

    /// The staged input is in the request but not in the conversation: the
    /// model has to answer it, while compaction, the rollout and `messages()`
    /// still describe a session that has not committed to it.
    #[test]
    fn a_staged_input_rides_the_request_without_joining_the_conversation() {
        use crate::provider_route::ProviderCatalog;
        use crate::provider_route::ProviderCatalogEntry;
        use kloop_protocol::ProviderAvailabilityCode;
        use kloop_provider::Provider;
        use std::sync::Arc;

        let catalog = Arc::new(
            ProviderCatalog::new(vec![ProviderCatalogEntry {
                id: "a".into(),
                api_family: ProviderApiFamily::Mock,
                endpoint_fingerprint: Provider::mock(Vec::new()).endpoint_fingerprint(),
                default_model: "a-model".into(),
                models: vec!["a-model".into()],
                context_window: None,
                max_output_tokens: None,
                availability: ProviderAvailabilityCode::Ready,
                default_effort: None,
                factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
            }])
            .unwrap(),
        );
        let route = catalog.initial_route("a", None).unwrap();
        let dir = temp_dir("staged-view");
        let mut h = History::new(dir.path().to_path_buf());
        h.ensure_initial_provider_route(&route).unwrap();
        h.record(Message::user_text("earlier"));
        let before = h.estimated_tokens();

        h.stage(Message::user_text("just typed"));

        assert!(h.has_staged());
        assert_eq!(h.messages(), &[Message::user_text("earlier")]);
        assert_eq!(
            h.provider_request_view(&route.primary_attempt()).unwrap(),
            vec![
                Message::user_text("earlier"),
                Message::user_text("just typed"),
            ]
        );
        assert!(
            h.estimated_tokens() > before,
            "a staged input is in the next request, so it is in the estimate"
        );

        // Taken back: the session is exactly what it was before it was staged.
        assert_eq!(h.take_staged(), vec![Message::user_text("just typed")]);
        assert!(!h.has_staged());
        assert_eq!(h.messages(), &[Message::user_text("earlier")]);
        assert_eq!(h.estimated_tokens(), before);
    }

    /// The one write that must not commit the stage. A replacement computed
    /// from `messages()` never contained the staged input, so committing first
    /// would replace it away; it belongs after the summary either way, being
    /// the newest thing in the conversation.
    #[test]
    fn compaction_does_not_swallow_the_staged_input() {
        let dir = temp_dir("staged-compaction");
        let mut h = History::new(dir.path().to_path_buf());
        h.record(Message::user_text("old turn"));
        h.stage(Message::user_text("the new question"));

        assert_eq!(h.messages(), &[Message::user_text("old turn")]);
        h.replace_all(vec![Message::user_text("[summary]")]);
        assert!(h.has_staged(), "replace_all must leave the stage alone");

        // The next write of any kind commits it — after the summary.
        h.record(Message::user_text("and then"));
        assert_eq!(
            h.messages(),
            &[
                Message::user_text("[summary]"),
                Message::user_text("the new question"),
                Message::user_text("and then"),
            ]
        );
    }
}
