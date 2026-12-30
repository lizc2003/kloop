use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::compact;
use crate::config::Config;
use crate::event::Event;
use crate::execution_provenance::ExecutionRef;
use crate::history::History;
use crate::inbox::Inbox;
use crate::inbox::InboxItem;
use crate::provider_route::FrozenProviderAttempt;
use crate::tools::JournalNote;
use crate::tools::ToolCtx;
use crate::tools::ToolJournal;
use crate::tools::ToolJournalReceiver;
use crate::usage::{ProviderUsageRecord, UsageOperation};
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::Injected;
use kloop_protocol::Message;
use kloop_protocol::OutputLimitKind;
use kloop_protocol::ReasoningRemovals;

mod sampling;

use crate::request_reduction::RequestReduction;
pub use crate::rollout::TurnError;
use crate::rollout::TurnTerminal;
use sampling::SampleOk;
use sampling::Sampled;
pub(crate) use sampling::retry_delay;
use sampling::sample_with_retry;

/// The single output seam: core emits an [`Event`](crate::event::Event) stream
/// and each front-end projects it (the TUI into cells, the server/headless into
/// wire notifications, the plain REPL into stdout). A front-end that renders
/// only text and notes matches those and routes the rest through
/// [`Event::as_note`](crate::event::Event::as_note) — the old wide-trait default
/// downgrade, now in one place. `Approver::confirm` is a separate seam: an
/// approval is a request awaiting an answer, not a produced event.
pub trait Ui: Send + Sync {
    fn emit(&self, ev: &Event);

    /// 等到收到模型响应或进入请求失败的处理路径才提交 steer。
    /// 这之前中断时，暂存的 steer 交给下一轮。
    fn wait_for_steer_response(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndReason {
    Completed,
    MaxRounds,
    Aborted,
    /// The user answered an approval No (plan 216): the batch that asked
    /// finished, and the turn waits for what they say instead.
    Stopped,
    Error(TurnError),
}

impl EndReason {
    pub fn terminal_status(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::MaxRounds => "max_rounds",
            Self::Aborted => "aborted",
            Self::Stopped => "stopped",
            Self::Error(_) => "error",
        }
    }

    pub fn terminal_error(&self) -> Option<&TurnError> {
        match self {
            Self::Error(error) => Some(error),
            Self::Completed | Self::MaxRounds | Self::Aborted | Self::Stopped => None,
        }
    }

    pub fn terminal(&self) -> TurnTerminal {
        TurnTerminal {
            status: self.terminal_status().into(),
            error: self.terminal_error().map(ToString::to_string),
            typed_error: self.terminal_error().cloned(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TurnOutcome {
    pub reason: EndReason,
    pub final_text: String,
    pub rounds: usize,
    /// Present only for a Workflow child forced through the internal
    /// structured_output tool; ordinary turns always leave it None.
    pub structured_output: Option<Value>,
    /// The model asked for at least one tool. A `/goal` whose turns stop doing
    /// that is only talking.
    pub used_tools: bool,
}

impl TurnOutcome {
    /// The turn ended before its loop started, so it produced no text and no
    /// round.
    pub(crate) fn not_started(reason: EndReason) -> Self {
        Self {
            reason,
            final_text: String::new(),
            rounds: 0,
            structured_output: None,
            used_tools: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct TurnOptions {
    structured_schema: Option<Value>,
    /// The stop signal this turn answers to ([`ToolCtx::stop`]): fresh for a
    /// top-level or background turn, the parent's for a foreground child.
    stop: CancellationToken,
}

impl TurnOptions {
    fn stop_reason(&self, cancel: &CancellationToken) -> Option<EndReason> {
        if cancel.is_cancelled() {
            Some(EndReason::Aborted)
        } else if self.stop.is_cancelled() {
            Some(EndReason::Stopped)
        } else {
            None
        }
    }
}

#[cfg(test)]
pub(crate) async fn run_structured_turn(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    depth: u8,
    schema: Value,
) -> TurnOutcome {
    let options = TurnOptions {
        structured_schema: Some(schema),
        stop: CancellationToken::new(),
    };
    run_structured_turn_in_context(cfg, history, ui, cancel, depth, options, None).await
}

/// `stop` is the caller's own ([`ToolCtx::stop`]): a structured child runs in
/// the foreground, so the user's No inside it stops the turn that spawned it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_structured_turn_in_execution(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    stop: &CancellationToken,
    depth: u8,
    schema: Value,
    execution: ExecutionRef,
) -> TurnOutcome {
    let options = TurnOptions {
        structured_schema: Some(schema),
        stop: stop.clone(),
    };
    run_structured_turn_in_context(cfg, history, ui, cancel, depth, options, Some(execution)).await
}

async fn run_structured_turn_in_context(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    depth: u8,
    options: TurnOptions,
    enclosing_execution: Option<ExecutionRef>,
) -> TurnOutcome {
    run_turn_with_options(
        cfg,
        history,
        ui,
        cancel,
        depth,
        options,
        enclosing_execution,
    )
    .await
}

/// The agent loop. One "round" = one sampling request plus the tool calls it
/// asked for. Continuation is decided ONLY by the presence of tool_use blocks
/// in the sampled response — never by stop_reason. Hooks bracket the loop:
/// a blocking pre_turn hook means the turn never starts; post_turn runs on
/// every ending of a started turn (sub-agent turns included — they inherit
/// the parent's hook set and session id).
pub(crate) async fn run_turn(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    depth: u8,
) -> TurnOutcome {
    run_turn_with_options(
        cfg,
        history,
        ui,
        cancel,
        depth,
        TurnOptions::default(),
        None,
    )
    .await
}

/// Run a turn on `input` — the message the user just sent — staging it instead
/// of recording it. A turn the user interrupts before the model has produced
/// anything never happened: `items` and the session file are left exactly as
/// they were, no terminal line is written, and the input comes back as
/// `Some(message)` for the front-end to put in front of the user again. That is
/// what makes "I mistyped, esc" leave nothing behind to answer later.
///
/// Anything else — the model said a word, a tool ran, the provider failed, a
/// hook blocked the turn — records the input on its way, and the second element
/// is `None`.
pub(crate) async fn run_turn_with_input(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    depth: u8,
    input: Message,
) -> (TurnOutcome, Option<Message>) {
    history.stage(input);
    let outcome = run_turn_with_options(
        cfg,
        history,
        ui,
        cancel,
        depth,
        TurnOptions::default(),
        None,
    )
    .await;
    // The input is the first thing staged, so it is the first thing back. Hook
    // context staged behind it is discarded with the turn that asked for it.
    let returned = history.take_staged().into_iter().next();
    (outcome, returned)
}

/// `stop` decides whose turn a No inside this one ends: the caller's own
/// [`ToolCtx::stop`] for a foreground child, a fresh token for a background one.
pub(crate) async fn run_turn_in_execution(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    stop: &CancellationToken,
    depth: u8,
    execution: ExecutionRef,
) -> TurnOutcome {
    let options = TurnOptions {
        structured_schema: None,
        stop: stop.clone(),
    };
    run_turn_with_options(cfg, history, ui, cancel, depth, options, Some(execution)).await
}

/// Every exit records the turn's terminal state, so a rollout always says why
/// the turn stopped — including the exits that never reach the loop. Front ends
/// must not record it themselves: they would write a second line for the same
/// turn.
async fn run_turn_with_options(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    depth: u8,
    options: TurnOptions,
    enclosing_execution: Option<ExecutionRef>,
) -> TurnOutcome {
    // Workflow admission validates a schema before it creates a child, so this
    // guard covers a structured turn that reached the loop another way. Such a
    // turn may already have its prompt recorded, and leaving that prompt
    // unanswered with no terminal would make the file lie about why.
    if let Some(schema) = &options.structured_schema
        && let Err(error) = crate::structured_output::validate_schema(schema)
    {
        let reason = EndReason::Error(format!("{error:#}").into());
        history.record_turn_terminal(reason.terminal());
        report_persistence_warning(history, ui.as_ref());
        return TurnOutcome::not_started(reason);
    }
    if let Err(error) = history.ensure_initial_provider_route(&cfg.provider_route) {
        let reason =
            EndReason::Error(format!("provider route initialization failed: {error}").into());
        history.record_turn_terminal(reason.terminal());
        report_persistence_warning(history, ui.as_ref());
        return TurnOutcome::not_started(reason);
    }
    // A sub-agent (typed local identity set) fires subagent_start/subagent_stop instead
    // of pre_turn/post_turn — the split both cc and codex converge on (a
    // sub-agent's turn boundary is its own event, carrying its transcript and
    // result). The main agent keeps the plain turn hooks.
    let agent = cfg.agent_label();
    // The type run_agent dispatched to, read once from the live directory: a
    // sub-agent registers before its turn task is spawned and its lease outlives
    // the turn, so both hook points see the same value. The label ("agent-*") is
    // a random instance identity, never the type.
    let agent_type = if agent.is_empty() {
        None
    } else {
        cfg.agent_type()
    };
    // Read before the pre-turn hook stages its own context: only an input the
    // caller staged is the turn the front end can still take back. A run_turn
    // caller records its message itself, and an interrupt then must not read
    // the hook context as "the input is still staged".
    let input_staged = history.has_staged();
    let start = if agent.is_empty() {
        cfg.hooks.pre_turn(&cfg.session_id, ui.as_ref()).await
    } else {
        cfg.hooks
            .subagent_start(&cfg.session_id, agent, agent_type.as_deref(), ui.as_ref())
            .await
    };
    match start {
        crate::hooks::HookDecision::Block { reason } => {
            let which = if agent.is_empty() {
                "pre_turn"
            } else {
                "subagent_start"
            };
            let blocked =
                EndReason::Error(format!("turn blocked by {which} hook: {reason}").into());
            history.record_turn_terminal(blocked.terminal());
            report_persistence_warning(history, ui.as_ref());
            return TurnOutcome::not_started(blocked);
        }
        crate::hooks::HookDecision::Allow { context } => {
            for text in context {
                // Staged behind the turn's input, not recorded: context for a
                // turn that never runs is context for nothing, and recording it
                // here would also commit the input this turn may yet give back.
                history.stage(Message::injected(Injected::Hook, text));
            }
        }
    }
    let outcome = turn_rounds(
        cfg,
        history,
        ui,
        cancel,
        depth,
        &options,
        enclosing_execution.as_ref(),
    )
    .await;
    let stop_context = if agent.is_empty() {
        cfg.hooks.post_turn(&cfg.session_id, ui.as_ref()).await
    } else {
        // Copy the transcript path out before the mutable record() borrow.
        let transcript = history.rollout_path().map(|p| p.to_path_buf());
        cfg.hooks
            .subagent_stop(
                &cfg.session_id,
                agent,
                agent_type.as_deref(),
                transcript.as_deref(),
                &outcome.final_text,
                ui.as_ref(),
            )
            .await
    };
    // A turn the user interrupted before the model produced anything is a turn
    // that did not happen. Its input is still staged — the hook context staged
    // above is not what this asks about — so the session file has no record of
    // it, and writing a terminal (or the stop hook's context) here would both
    // commit that input and leave an `aborted` line standing for a turn with no
    // content. Two interrupts stay on the recorded path: an `Error` is worth
    // keeping ("this one failed" is history), and an interrupt with steering
    // queued behind it must keep the message that steering answers.
    if outcome.reason == EndReason::Aborted && cfg.inbox.is_empty() {
        if input_staged && history.has_staged() {
            // No terminal is written for this turn, but a write that failed on
            // the way here still has to reach the front end.
            report_persistence_warning(history, ui.as_ref());
            return outcome;
        }
        if !input_staged {
            // The caller recorded the input itself, so this turn did happen and
            // is about to get its terminal. The pre-turn hook context underneath
            // never reached a request; leaving it staged would prepend it to the
            // next turn, and hand it back as that turn's input if the next one
            // is interrupted.
            history.take_staged();
        }
    }
    for text in stop_context {
        history.record(Message::injected(Injected::Hook, text));
    }
    // The turn's last rollout line. Every message this turn produced — the stop
    // hook's injected context included — is already recorded, so the terminal is
    // a true separator and not a marker some later write can slip behind.
    history.record_turn_terminal(outcome.reason.terminal());
    report_persistence_warning(history, ui.as_ref());
    outcome
}

/// Show the one note a failed session write leaves behind. A write failure
/// means every later turn runs in memory only, which is exactly what the user
/// needs to hear before they close the session — and it has to arrive through
/// the same [`Ui`] as everything else, because a direct stderr write lands in
/// the middle of a TUI's frame.
pub(crate) fn report_persistence_warning(history: &mut History, ui: &dyn Ui) {
    if let Some(failure) = history.take_persistence_failure() {
        ui.emit(&Event::Note(crate::event::warning_note(&format!(
            "session persistence failed ({failure}); continuing without it"
        ))));
    }
}

fn specialize_run_agent_def(
    tools: &mut [kloop_protocol::ToolDef],
    agent_types: &[crate::agent_type::AgentType],
) {
    let Some(run_agent) = tools.iter_mut().find(|tool| tool.name == "run_agent") else {
        return;
    };
    let properties = run_agent.schema["properties"]
        .as_object_mut()
        .expect("run_agent schema properties are an object");
    if agent_types.is_empty() {
        properties.remove("agent_type");
        return;
    }
    let agent_type = properties
        .get_mut("agent_type")
        .expect("run_agent schema declares agent_type");
    agent_type["enum"] = Value::Array(
        std::iter::once(Value::Null)
            .chain(
                agent_types
                    .iter()
                    .map(|agent_type| Value::String(agent_type.name.clone())),
            )
            .collect(),
    );
    run_agent
        .description
        .push_str(&crate::agent_type::agent_types_hint(agent_types));
}

/// Build this round's tool array and the program-tool manifest it was built
/// from. Retried until one source snapshot survives the whole build: a dynamic
/// source (MCP `list_changed`) may publish a new catalog mid-build, and a
/// request assembled from two different catalogs is not a request either of
/// them would have answered.
fn build_tools(
    cfg: &Arc<Config>,
    depth: u8,
    options: &TurnOptions,
) -> std::result::Result<
    (
        Vec<kloop_protocol::ToolDef>,
        Arc<crate::tools::ProgramToolManifest>,
    ),
    String,
> {
    for _ in 0..8 {
        let before =
            crate::tools::capture_program_tool_manifest(&cfg.tool_sources, &cfg.shell_programs);
        let mut tools = crate::tools::all_tool_defs(
            depth,
            &cfg.tool_sources,
            cfg.defer_threshold,
            cfg.surface,
            &cfg.shell_programs,
        );
        // The `skill` tool exists only at depth 0 (like `task`) and only when a
        // model-invocable skill is loaded — user commands (`SkillSource::Command`)
        // are `/name`-only and don't warrant the tool on their own. Skills are a
        // top-level orchestration feature: a sub-agent gets a focused task, not the
        // whole skills catalog (which would otherwise ride every sub-agent request,
        // and a `fork` skill's own sub-agent could re-trigger it). Added after
        // all_tool_defs so it is not counted toward the defer threshold or exposed
        // to run_program's API — it is a prompt-activation seam, not a source tool.
        // Placed before the allowlist filter so a restricted agent type can gate it
        // like any tool.
        let has_model_skill = cfg.skills.iter().any(|s| s.source.model_invocable());
        if depth == 0 && has_model_skill && !tools.iter().any(|t| t.name == "skill") {
            tools.push(crate::tools::skill_tool_def());
        }
        // A custom agent type may restrict this sub-agent's tools; the main agent
        // (None) keeps them all.
        if cfg.tool_allowlist.is_some() {
            let allow = cfg.tool_allowlist.as_deref();
            tools.retain(|t| crate::agent_type::tool_available(allow, &t.name));
        }
        // Attach after the allowlist so a restricted sub-agent gets the
        // paragraph on a definition it can actually call, and before the
        // consistency snapshot so an instructions change during the read is
        // caught by the same retry loop as a catalog change.
        crate::tools::attach_inline_instructions(&mut tools, &cfg.tool_sources);
        let after =
            crate::tools::capture_program_tool_manifest(&cfg.tool_sources, &cfg.shell_programs);
        if !before.is_consistent() || !after.is_consistent() || before != after {
            continue;
        }
        if let Some(schema) = &options.structured_schema {
            // Appended after agent-type filtering: this is an internal completion
            // protocol, never a user-configurable capability or ordinary tool.
            tools.push(crate::structured_output::tool_def(schema));
        }
        if depth == 0 {
            specialize_run_agent_def(&mut tools, &cfg.agent_types);
        }
        return Ok((tools, Arc::new(after)));
    }
    Err(
        "tool catalog changed repeatedly while building the provider request; retry the turn"
            .into(),
    )
}

/// What a round phase decided about the rest of the turn.
enum RoundStep {
    /// Something was recorded that the model has to see; sample again.
    Retry,
    /// The turn is over.
    Stop(Ending),
}

/// One turn's state across its rounds. Every phase below takes it as `&mut
/// self` instead of a dozen positional borrows, and the loop in
/// [`turn_rounds`] is then only the order the phases run in.
struct Turn<'a> {
    cfg: &'a Arc<Config>,
    history: &'a mut History,
    ui: &'a Arc<dyn Ui>,
    cancel: &'a CancellationToken,
    depth: u8,
    options: &'a TurnOptions,
    enclosing_execution: Option<&'a ExecutionRef>,
    /// The complete route, frozen once. Every round, compaction and child
    /// admission in this operation derives attempts from this same snapshot.
    active_attempt: FrozenProviderAttempt,
    /// Reserved against the output cap this attempt actually asks for, which
    /// differs by rail and can be declared per provider and per model.
    growth: u64,
    /// A sub-agent's text is its deliverable and returns via the tool result;
    /// streaming it to the main UI would interleave with the parent's output.
    stream_text: bool,
    tools: Vec<kloop_protocol::ToolDef>,
    program_tool_manifest: Arc<crate::tools::ProgramToolManifest>,
    /// This round's synthetic first user message. Built once at the round
    /// boundary and read by every estimate and by the request itself: the same
    /// instructions describe the same request, and a depth-0 build walks the
    /// skills catalog and the deferred-tool list.
    injected: Option<String>,
    /// Overflow is recovered at most once per turn: compact, then retry. A
    /// second overflow after a successful compaction surfaces as an error.
    overflow_compact_attempted: bool,
    truncation_recoveries: u32,
    /// How many times a retryable stream error was resumed in this turn.
    /// Bounded so a persistently failing upstream still terminates the turn.
    stream_resumes: u32,
    /// The answer's segments in order. A round that continues a cut-off
    /// response appends to the last segment; a fresh response starts another
    /// one. Joining with a blank line is what `final_text` used to do per
    /// round, but pieces of one capped answer were never separate paragraphs.
    answer_segments: Vec<String>,
    /// The next round's text continues the last segment rather than starting a
    /// new one. Set after a truncation nudge and after a stream resume, and
    /// consumed by the next accepted round.
    answers_continue: bool,
    /// A cut-off round (output limit or stream resume) occurred, so EndTurn
    /// must hand back the whole accumulated answer instead of the last round's
    /// text. `false` keeps the ordinary behavior: a steer's answer supersedes
    /// what the model said before it.
    saw_truncation: bool,
    /// Turn-unique counter for streamed assistant/reasoning item ids (`msg-N`,
    /// `reasoning-N`): owned here so ids don't reset each round.
    item_seq: u64,
    rounds: usize,
    structured_failures: usize,
    /// A validated `structured_output` value already accepted this turn. Late
    /// work can pull the turn into another round after the model delivered; the
    /// value stays here so an EndTurn without a fresh call still completes with
    /// what the model already produced, instead of spending a failure nudge.
    accepted_structured: Option<Value>,
    used_tools: bool,
}

impl Turn<'_> {
    /// Take one accepted round's text into the answer. A round that follows a
    /// truncation nudge (or a stream resume) is the remainder of that same
    /// answer, so it appends without a separator; anything else starts a new
    /// segment. Every accepted round consumes the continuation flag, even one
    /// that produced no text: a tool-only answer to a "continue" nudge ends the
    /// chain just as surely as a new paragraph does.
    ///
    /// In a continuation, whitespace is content: the model may return the rest
    /// of a sentence as `" "` followed by `"world"` after a stream drop, and
    /// trimming that to nothing would glue the words together. Outside a
    /// continuation a whitespace-only round starts no segment, which is the
    /// old `append_produced` rule.
    fn absorb_answer_text(&mut self, text: &str) {
        let continues = std::mem::replace(&mut self.answers_continue, false);
        if continues {
            if text.is_empty() {
                return;
            }
            match self.answer_segments.last_mut() {
                Some(last) => last.push_str(text),
                None => self.answer_segments.push(text.to_owned()),
            }
        } else if !text.trim().is_empty() {
            self.answer_segments.push(text.to_owned());
        }
    }

    /// Everything the turn has said so far, in order. This is the deliverable
    /// every early exit hands back: history and the UI already hold it, and a
    /// parent agent sees only `final_text`, so an empty string there is
    /// indistinguishable from "produced nothing". `MaxRounds` was the instance
    /// that got measured; the same rule now covers every in-loop exit, error
    /// exits included — a round that fails after a tool call must not take the
    /// text before it down with it.
    fn deliverable_text(&self) -> String {
        self.answer_segments.join("\n\n")
    }

    /// The size of the request this round would send. Recomputed after
    /// predictive compaction and the pre-sampling reminders, because a rejected
    /// request's size is the measurement that becomes the session ceiling.
    fn next_request_estimate(&self) -> u64 {
        let workspace = self.cfg.effective_workspace();
        estimate_request(self.history, || {
            request_overhead_tokens(&workspace.system, &self.tools, self.injected.as_deref())
        })
    }

    /// MCP list_changed publishes a new source generation between sampling
    /// rounds. Never mutate an in-flight request; rebuild the next round from
    /// one fresh source snapshot instead.
    fn refresh_tools(&mut self) -> Result<(), Ending> {
        match build_tools(self.cfg, self.depth, self.options) {
            Ok((tools, manifest)) => {
                self.tools = tools;
                self.program_tool_manifest = manifest;
                Ok(())
            }
            Err(error) => Err(Ending::stop(EndReason::Error(error.into()), self.rounds)),
        }
    }

    /// Predictive: compact BEFORE sampling when this round's estimated growth
    /// would overflow the window — don't wait to be rejected.
    async fn compact_predictively(
        &mut self,
        estimated_tokens: u64,
        round: usize,
    ) -> Option<Ending> {
        let window = self.cfg.context_window?;
        if self.history.messages().len() < 2
            || !compact::predicted_overflow(
                estimated_tokens,
                self.growth,
                // A configured window is a claim; a rejection already observed
                // this session is a measurement, and it wins.
                self.history.effective_window(window),
            )
        {
            return None;
        }
        // Paused after repeated failures: skip silently — the pause was
        // announced once. A real overflow still has the reactive path.
        if self.history.compaction_breaker().is_paused() {
            return None;
        }
        if let Some(reason) = self.options.stop_reason(self.cancel) {
            return Some(Ending::stop(reason, round));
        }
        self.ui.emit(&Event::Note(
            "predicted context overflow; compacting history".into(),
        ));
        let compaction = compact::compact_once(
            self.cfg,
            &self.active_attempt,
            compact::CompactionTrigger::Predictive,
            /*focus*/ None,
            self.history,
            self.cancel,
            Some(&self.options.stop),
        )
        .await;
        match compaction {
            Ok(compact::CompactionOutcome::Applied(receipt)) => {
                self.ui.emit(&Event::Note(format!(
                    "history compacted: {} summarized, {} kept verbatim",
                    receipt.summarized, receipt.kept
                )));
                None
            }
            Ok(compact::CompactionOutcome::NoOp(_)) => None,
            Err(e) => {
                if let Some(reason) = self.options.stop_reason(self.cancel) {
                    return Some(Ending::stop(reason, round));
                }
                // Predictive failure is not fatal: fall through and let
                // the request itself succeed or overflow reactively. But each
                // attempt is the most expensive request of the round, so a
                // run of them pauses the path instead of paying every turn.
                self.ui
                    .emit(&Event::Note(format!("predictive compaction failed: {e:#}")));
                if self.history.compaction_breaker().record_failure() {
                    self.ui.emit(&Event::Note(compact::pause_note()));
                }
                None
            }
        }
    }

    /// Reactive: the provider rejected the request for size. Compact once per
    /// turn and retry; a second overflow is an error.
    async fn recover_from_overflow(&mut self, round: usize, estimated: u64) -> RoundStep {
        if let Some(reason) = self.options.stop_reason(self.cancel) {
            return RoundStep::Stop(Ending::stop(reason, round));
        }
        // The rejected request is the only true reading of the window this
        // session gets from the main path; record it before anything else so
        // the next predictive check stops aiming at a configured number the
        // provider has already refused.
        self.history.note_overflow_at(estimated);
        if self.cfg.context_window.is_none() || self.overflow_compact_attempted {
            return RoundStep::Stop(Ending::stop(
                EndReason::Error(
                    "context window exceeded (compaction unavailable or already tried)".into(),
                ),
                round,
            ));
        }
        self.overflow_compact_attempted = true;
        self.ui.emit(&Event::Note(
            "context window exceeded; compacting and retrying".into(),
        ));
        let compaction = compact::compact_once(
            self.cfg,
            &self.active_attempt,
            compact::CompactionTrigger::Reactive,
            /*focus*/ None,
            self.history,
            self.cancel,
            Some(&self.options.stop),
        )
        .await;
        let step = match compaction {
            Ok(compact::CompactionOutcome::Applied(receipt)) => {
                self.ui.emit(&Event::Note(compact::describe(&receipt)));
                RoundStep::Retry
            }
            Ok(compact::CompactionOutcome::NoOp(_)) => RoundStep::Stop(Ending::stop(
                EndReason::Error("reactive compaction made no changes".into()),
                round,
            )),
            Err(e) => RoundStep::Stop(Ending::stop(
                EndReason::Error(format!("reactive compaction failed: {e:#}").into()),
                round,
            )),
        };
        match self.options.stop_reason(self.cancel) {
            Some(reason) => RoundStep::Stop(Ending::stop(reason, round)),
            None => step,
        }
    }

    /// The stream died mid-response after the model had already said something.
    /// Sampling cannot retry that — replaying the same request would re-emit
    /// what the user has seen — but continuing is a different move: `blocks` is
    /// the replayable partial (no unsigned reasoning, no tool call), so what
    /// just landed is a well-formed assistant turn, and the next request
    /// carries it as context instead of repeating it. That costs one round
    /// where ending the turn costs the whole turn. It also stays on the same
    /// attempt: no fallback switch, nothing the user saw sent twice.
    ///
    /// Empty means nothing landed — a complete-but-undispatched tool call, say.
    /// "Continue where you left off" with no assistant turn to continue from is
    /// worse than ending here.
    fn resume_after_partial(
        &mut self,
        error: kloop_provider::ProviderFailure,
        blocks: Vec<ContentBlock>,
        round: usize,
    ) -> RoundStep {
        let round_text = text_content(&blocks);
        let partial_landed = !blocks.is_empty();
        record_provider_assistant(self.history, &self.active_attempt, blocks);
        self.absorb_answer_text(&round_text);
        self.saw_truncation = true;
        if partial_landed && error.is_retryable() && self.stream_resumes < STREAM_RESUME_LIMIT {
            self.stream_resumes += 1;
            let resumes = self.stream_resumes;
            self.ui.emit(&Event::Note(format!(
                "stream interrupted after partial output; continuing from it ({resumes}/{STREAM_RESUME_LIMIT}): {error}"
            )));
            // Same carry as a truncated round, and for the same reason:
            // the model is told to continue where it stopped, so the next
            // round returns only the remainder.
            self.answers_continue = true;
            self.history
                .record(Message::injected(Injected::Harness, STREAM_RESUME_MSG));
            return RoundStep::Retry;
        }
        RoundStep::Stop(Ending {
            reason: EndReason::Error(TurnError::ProviderFailure(error)),
            text: Some(self.deliverable_text()),
            rounds: round,
            structured: None,
        })
    }

    /// Turn a sampling verdict into this round's assistant output, or into the
    /// decision that ends (or restarts) the round.
    async fn settle_sample(
        &mut self,
        sampled: Sampled,
        round: usize,
        estimated: u64,
    ) -> std::result::Result<SampleOk, RoundStep> {
        match sampled {
            Sampled::Ok(ok) => Ok(ok),
            Sampled::Overflow => Err(self.recover_from_overflow(round, estimated).await),
            Sampled::Cancelled {
                partial,
                produced_nothing,
            } => {
                let final_text = text_content(&partial);
                if !produced_nothing {
                    // The round produced something even if none of it is
                    // replayable, so the turn happened and this turn's input
                    // belongs in the conversation. `record_provider_assistant`
                    // below cannot do it: an empty partial records nothing.
                    self.history.commit_staged();
                }
                record_provider_assistant(self.history, &self.active_attempt, partial);
                self.absorb_answer_text(&final_text);
                Err(RoundStep::Stop(Ending {
                    reason: self
                        .options
                        .stop_reason(self.cancel)
                        .unwrap_or(EndReason::Aborted),
                    text: Some(self.deliverable_text()),
                    rounds: round,
                    structured: None,
                }))
            }
            Sampled::Partial { error, blocks } => {
                if let Some(reason) = self.options.stop_reason(self.cancel) {
                    let final_text = text_content(&blocks);
                    record_provider_assistant(self.history, &self.active_attempt, blocks);
                    self.absorb_answer_text(&final_text);
                    Err(RoundStep::Stop(Ending::stop(reason, round)))
                } else {
                    Err(self.resume_after_partial(error, blocks, round))
                }
            }
            Sampled::Terminal(error) | Sampled::Failed(error) => {
                Err(RoundStep::Stop(Ending::stop(
                    self.options
                        .stop_reason(self.cancel)
                        .unwrap_or(EndReason::Error(TurnError::ProviderFailure(error))),
                    round,
                )))
            }
        }
    }

    /// Record one accepted round: check the provider's own claim against what
    /// it sent, ledger the usage, append the assistant message, and publish the
    /// running context estimate.
    fn absorb_round(
        &mut self,
        blocks: &[ContentBlock],
        usage: Option<kloop_protocol::Usage>,
        outcome: &AssistantOutcome,
        reasoning_removals: ReasoningRemovals,
        round: usize,
    ) -> Result<(), Ending> {
        // The round was accepted, so the turn is real and this turn's input
        // joins the conversation ahead of everything the round produced — the
        // usage line included, which records no place in the transcript and so
        // commits nothing itself. Explicit because an accepted round can have
        // nothing to record: an empty `blocks` appends no assistant message.
        self.history.commit_staged();
        if let Err(error) = validate_assistant_result(outcome, blocks) {
            return Err(Ending::stop(EndReason::Error(error.into()), round + 1));
        }
        if let Some(usage) = usage {
            self.history
                .record_provider_usage(ProviderUsageRecord::from_attempt(
                    self.active_attempt.identity(),
                    UsageOperation::Sampling,
                    usage,
                ));
        }
        self.history.record_reasoning_removals(
            self.active_attempt.identity(),
            UsageOperation::Sampling,
            reasoning_removals,
        );
        record_provider_assistant(self.history, &self.active_attempt, blocks.to_vec());
        self.absorb_answer_text(&text_content(blocks));
        if let Some(usage) = usage {
            // total() = uncached + cached input + output = full context size
            // at this request; anchors the char-heuristic estimate for items
            // recorded after this point.
            self.history.note_usage(usage.total());
        }
        // Publish the context size every round, not just at turn end: an
        // agentic turn runs for minutes and its gauge is watched while it runs
        // (a first turn would otherwise sit at the session's opening 0 the
        // whole time). A sub-agent's History is its own, so only the main
        // loop's estimate describes the session.
        if self.depth == 0 {
            self.ui.emit(&Event::Usage(self.next_request_estimate()));
        }
        Ok(())
    }

    /// What the provider said this round was. `None` means tool calls: the
    /// round goes on to dispatch them.
    fn classify_outcome(
        &mut self,
        outcome: &AssistantOutcome,
        blocks: &[ContentBlock],
        round: usize,
    ) -> Option<RoundStep> {
        // A No answered or an interrupt during the final sample still ends the
        // turn, before ordinary text, a provider error/refusal, or truncation
        // recovery can complete it. ToolUse still goes through dispatch so
        // every call gets a paired result (which records the stopped call as
        // not run).
        if !matches!(outcome, AssistantOutcome::ToolUse)
            && let Some(reason) = self.options.stop_reason(self.cancel)
        {
            return Some(RoundStep::Stop(Ending::stop(reason, round + 1)));
        }
        match outcome {
            AssistantOutcome::Refused
            | AssistantOutcome::Filtered
            | AssistantOutcome::Incomplete(_) => Some(RoundStep::Stop(Ending {
                reason: EndReason::Error(TurnError::ProviderOutcome(outcome.clone())),
                text: Some(self.deliverable_text()),
                rounds: round + 1,
                structured: None,
            })),
            AssistantOutcome::OutputLimit(kind) => {
                self.saw_truncation = true;
                let round_text = text_content(blocks);
                // "Continue where you left off" needs visible output to continue
                // from. A round that spent the whole cap reasoning has none, and
                // the next request is not guaranteed to see that reasoning (one
                // gateway was measured not counting it as input at all), so
                // asking again only redraws the same round — measured redrawing
                // it from scratch, cap exhausted again, every time.
                if *kind == OutputLimitKind::MaxOutputTokens && round_text.trim().is_empty() {
                    return Some(RoundStep::Stop(Ending {
                        reason: EndReason::Error(TurnError::OutputSpentOnReasoning {
                            max_output_tokens: self.active_attempt.max_output_tokens(),
                        }),
                        text: Some(self.deliverable_text()),
                        rounds: round + 1,
                        structured: None,
                    }));
                }
                if self.truncation_recoveries < TRUNCATION_RECOVERY_LIMIT {
                    self.truncation_recoveries += 1;
                    let recoveries = self.truncation_recoveries;
                    self.ui.emit(&Event::Note(format!(
                        "response truncated by output limit; asking the model to continue ({recoveries}/{TRUNCATION_RECOVERY_LIMIT})"
                    )));
                    // The next round returns only the remainder of this answer.
                    self.answers_continue = true;
                    self.history.record(Message::injected(
                        Injected::Harness,
                        TRUNCATION_CONTINUE_MSG,
                    ));
                    return Some(RoundStep::Retry);
                }
                Some(RoundStep::Stop(Ending {
                    reason: EndReason::Error(TurnError::ProviderOutcome(outcome.clone())),
                    text: Some(self.deliverable_text()),
                    rounds: round + 1,
                    structured: None,
                }))
            }
            AssistantOutcome::EndTurn => {
                if self.options.structured_schema.is_some() {
                    if self.accepted_structured.is_some() {
                        // The value was validated in an earlier round. Ask the
                        // same late-work question as an ordinary ending before
                        // taking it: a message that landed during this final
                        // sampling would otherwise be completed past and then
                        // dropped as undeliverable when the lease closes.
                        if let Some(step) = self.keep_going_for_late_work() {
                            return Some(step);
                        }
                        let value = self
                            .accepted_structured
                            .take()
                            .expect("checked immediately above");
                        return Some(RoundStep::Stop(Ending {
                            reason: EndReason::Completed,
                            text: None,
                            rounds: round + 1,
                            structured: Some(value),
                        }));
                    }
                    return Some(self.nudge_structured(
                        "structured output was not produced after 3 attempts",
                        round,
                    ));
                }
                // The turn would end here — but a steer that landed during this
                // final sampling must not be lost. Absorb it and keep going, so a
                // late "wait, also do X" is answered instead of dropped. (Steers
                // during tool execution are already delivered at the loop top.)
                if let Some(step) = self.keep_going_for_late_work() {
                    return Some(step);
                }
                let round_text = text_content(blocks);
                let final_text = if self.saw_truncation {
                    // The answer is assembled from every round: cut-off pieces
                    // already joined their continuations, and a tool round
                    // between them starts the next segment.
                    self.deliverable_text()
                } else {
                    // An ordinary ending is this round's answer; earlier text
                    // answered a steer and is superseded by it.
                    round_text
                };
                Some(RoundStep::Stop(Ending {
                    reason: EndReason::Completed,
                    text: Some(final_text),
                    rounds: round + 1,
                    structured: None,
                }))
            }
            AssistantOutcome::ToolUse => None,
        }
    }

    /// A steer that landed during this round, or a local agent that is not
    /// allowed to finish on its own, both mean the turn is not over.
    ///
    /// The guard decides without draining: pending inbox work stays queued for
    /// the next round top, which runs after predictive compaction. If the turn
    /// is interrupted before that round, the idle front-end still sees a
    /// non-empty inbox and starts a delivery turn; draining here used to record
    /// the message in a history that no request ever carried. When nothing is
    /// pending, the same critical section closes the steer window: past this
    /// point the turn only winds down, so a steer naming it must be refused
    /// rather than acknowledged and left for the next one.
    fn keep_going_for_late_work(&mut self) -> Option<RoundStep> {
        if !self.cfg.local_agent.can_finish_naturally() {
            return Some(RoundStep::Retry);
        }
        self.cfg
            .inbox
            .keeps_turn_going()
            .then_some(RoundStep::Retry)
    }

    /// A structured turn that produced no structured output: ask again, three
    /// times, then give up with `failure`.
    fn nudge_structured(&mut self, failure: &str, round: usize) -> RoundStep {
        self.structured_failures += 1;
        if self.structured_failures >= 3 {
            return RoundStep::Stop(Ending::stop(EndReason::Error(failure.into()), round + 1));
        }
        self.history.record(Message::injected(
            Injected::Harness,
            crate::structured_output::nudge(),
        ));
        RoundStep::Retry
    }

    /// Run this round's tool calls and fold their results into history.
    ///
    /// `invalid` names the calls whose arguments the model did not write as
    /// valid JSON. They are real `tool_use` blocks in `blocks` and each still
    /// needs its `tool_result`, but running one would mean running a command
    /// nobody wrote: they get the parser's complaint as a failed result and
    /// the model rewrites them next round.
    async fn dispatch_round(
        &mut self,
        blocks: &[ContentBlock],
        invalid: &[(String, String)],
        round: usize,
    ) -> RoundStep {
        // Collected and normalized once: the dispatch list and the lazy
        // subdirectory-instruction lookup must see the same calls, and
        // `call_tool` envelopes are unwrapped before either uses them.
        let tool_uses: Vec<(String, String, Value)> = crate::tools::normalize_tool_uses(
            blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { id, name, input } => {
                        Some((id.clone(), name.clone(), input.clone()))
                    }
                    ContentBlock::Text { .. }
                    | ContentBlock::Thinking { .. }
                    | ContentBlock::RedactedThinking { .. }
                    | ContentBlock::Image { .. }
                    | ContentBlock::ToolResult { .. } => None,
                })
                .collect(),
        );
        self.used_tools |= !tool_uses.is_empty();
        // Freeze the workspace before dispatch, at the same point each call
        // takes its own snapshot. If the round changes it (enter/exit
        // worktree), no single snapshot can label every result, so the lazy
        // attach below is skipped rather than attaching one tree's
        // instructions to another tree's files.
        let workspace = self.cfg.effective_workspace();
        let (journal, journal_notes) = ToolJournal::channel(self.history.approval_backlog());
        let ctx = ToolCtx {
            cfg: self.cfg.clone(),
            ui: self.ui.clone(),
            cancel: self.cancel.clone(),
            stop: self.options.stop.clone(),
            depth: self.depth,
            enclosing_execution: self.enclosing_execution.cloned(),
            hook_context: Arc::new(std::sync::Mutex::new(Vec::new())),
            from_program: false,
            program_tool_manifest: Some(Arc::clone(&self.program_tool_manifest)),
            // The assistant message carrying these tool_uses was just recorded,
            // so this is the id of the turn that a spawned sub-agent descends
            // from.
            parent_rollout_id: self.history.rollout_last_id().map(str::to_string),
            program_result: None,
            journal: Some(journal),
        };
        let dispatch_uses: Vec<_> = tool_uses
            .iter()
            .filter(|(id, _, _)| !invalid.iter().any(|(invalid_id, _)| invalid_id == id))
            .cloned()
            .collect();
        let schema = &self.options.structured_schema;
        let dispatch = async {
            match schema {
                Some(schema) => dispatch_structured_tools(dispatch_uses, &ctx, schema).await,
                None => (
                    crate::tools::dispatch_normalized_tools(dispatch_uses, &ctx).await,
                    None,
                    None,
                ),
            }
        };
        let (results, structured_output, accepted_id) =
            journal_tool_calls(self.history, journal_notes, dispatch).await;
        let results = merge_invalid_results(blocks, invalid, results);
        let mut message = Message::tool_results(results);
        let lazy_calls = tool_uses;
        let current = self.cfg.effective_workspace();
        let workspace_unchanged = current.workspace_epoch == workspace.workspace_epoch;
        if workspace_unchanged && !self.cancel.is_cancelled() {
            message.subdirectory_instructions =
                crate::instructions::discover_subdirectory_instructions(
                    &workspace.cwd,
                    workspace.identity.git_root(),
                    self.history.messages(),
                    &lazy_calls,
                    &message.content,
                    self.cancel,
                )
                .await;
        }
        // A validation receipt makes no promise about delivery. Cancel/stop
        // may still arrive while the receipt or the hook context is written.
        if self.options.stop_reason(self.cancel).is_some()
            && let Some(id) = accepted_id
        {
            for block in &mut message.content {
                if let ContentBlock::ToolResult { tool_use_id, .. } = block
                    && tool_use_id == &id
                {
                    *block = crate::structured_output::error_result(
                        id,
                        "the turn was stopped before this value was delivered",
                    );
                    break;
                }
            }
        }
        // Persist every tool result before handing back the round's verdict.
        self.history.record(message);
        // Tool-hook stdout follows the results it commented on, as extra
        // user-message context.
        for text in std::mem::take(&mut *ctx.hook_context.lock().unwrap_or_else(|e| e.into_inner()))
        {
            self.history.record(Message::injected(Injected::Hook, text));
        }
        if let Some(reason) = self.options.stop_reason(self.cancel) {
            return RoundStep::Stop(Ending::stop(reason, round + 1));
        }
        if let Some(value) = structured_output {
            self.accepted_structured = Some(value);
            if let Some(step) = self.keep_going_for_late_work() {
                return step;
            }
            return RoundStep::Stop(Ending {
                reason: EndReason::Completed,
                text: None,
                rounds: round + 1,
                structured: self.accepted_structured.take(),
            });
        }
        if self.options.structured_schema.is_some() {
            return self.nudge_structured(
                "valid structured output was not produced after 3 attempts",
                round,
            );
        }
        RoundStep::Retry
    }
}

async fn turn_rounds(
    cfg: &Arc<Config>,
    history: &mut History,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    depth: u8,
    options: &TurnOptions,
    enclosing_execution: Option<&ExecutionRef>,
) -> TurnOutcome {
    let (tools, program_tool_manifest) = match build_tools(cfg, depth, options) {
        Ok(built) => built,
        Err(error) => {
            return TurnOutcome::not_started(EndReason::Error(error.into()));
        }
    };
    history.compaction_breaker().begin_turn();
    let active_attempt = cfg.provider_route.primary_attempt();
    let mut turn = Turn {
        cfg,
        history,
        ui,
        cancel,
        depth,
        options,
        enclosing_execution,
        growth: compact::max_turn_growth(active_attempt.max_output_tokens()),
        active_attempt,
        stream_text: depth == 0,
        tools,
        program_tool_manifest,
        injected: None,
        overflow_compact_attempted: false,
        truncation_recoveries: 0,
        stream_resumes: 0,
        answer_segments: Vec::new(),
        answers_continue: false,
        saw_truncation: false,
        item_seq: 0,
        rounds: 0,
        structured_failures: 0,
        accepted_structured: None,
        used_tools: false,
    };
    let ending = 'turn: loop {
        // A write may have failed anywhere since the last boundary — a tool
        // dispatch's journal, compaction, a request stub. Say so before this
        // round asks the model anything.
        report_persistence_warning(turn.history, ui.as_ref());
        // An interrupt or a sibling's No may land after the previous batch
        // settled. Check both before choosing a round-limit outcome.
        if let Some(reason) = options.stop_reason(cancel) {
            break 'turn Ending::stop(reason, turn.rounds);
        }
        if cfg.max_rounds.is_some_and(|limit| turn.rounds >= limit) {
            // The default is exactly right here: hand back what was produced.
            break 'turn Ending::stop(EndReason::MaxRounds, turn.rounds);
        }
        if turn.rounds > 0
            && let Err(ending) = turn.refresh_tools()
        {
            break 'turn ending;
        }
        let round = turn.rounds;
        turn.rounds += 1;
        // Round-boundary work that may be reviewed or rewritten by compaction:
        // peer messages, reminders, and the injected context. Steering is
        // deliberately NOT drained here — it waits until after predictive
        // compaction (below), so an interrupt during that summary leaves it in
        // the inbox for the idle delivery turn instead of recording a message
        // no request carried.
        drain_local_mailbox(cfg, turn.history, ui);
        remind_todos(cfg, turn.history, depth);
        remind_changed_reads(cfg, turn.history).await;
        remind_background_shells(cfg, turn.history);
        // Without an anchor the system prompt, this round's tools and the
        // injected context are estimated here; a dynamic MCP refresh may have
        // replaced the tools or the deferred-tool notice since last round.
        let workspace = cfg.effective_workspace();
        // One build for the whole round: the predictive estimate, the ceiling
        // estimate, the request and the usage line all describe this request.
        turn.injected = injected_context(cfg, &workspace, depth);
        let predicted = turn
            .next_request_estimate()
            .saturating_add(cfg.inbox.pending_token_estimate());
        if let Some(ending) = turn.compact_predictively(predicted, round).await {
            break 'turn ending;
        }
        // Predictive compaction runs its own request and then restores files it
        // dropped; an interrupt or an approval No can land during that tail and
        // still leave the compaction `Applied`. Stop before draining so the
        // steer stays in the inbox for the idle delivery turn instead of being
        // announced for a request that never goes out.
        if let Some(reason) = options.stop_reason(cancel) {
            break 'turn Ending::stop(reason, round);
        }
        remind_background_shells(cfg, turn.history);
        let mut steering = drain_inbox(&cfg.inbox, turn.history, ui.as_ref());
        // Measure the request that is actually about to go out: predictive
        // compaction may have rewritten history, and the reminder above may
        // have added a message. If the provider rejects it, this is the number
        // recorded as the session's ceiling.
        let estimated = turn.next_request_estimate();
        let reduction = cfg.request_reduction.then(|| RequestReduction {
            cwd: &workspace.cwd,
            now: std::time::SystemTime::now(),
            identity: turn.active_attempt.identity(),
        });
        let mut sampled = match turn
            .history
            .request_view(&turn.active_attempt, reduction.as_ref())
        {
            Ok(view) => {
                let history = &mut *turn.history;
                let on_response = || {
                    if let Some(batch) = steering.take() {
                        batch.commit(history, ui.as_ref());
                    }
                };
                sample_with_retry(
                    cfg,
                    &turn.active_attempt,
                    view,
                    turn.injected.as_deref(),
                    &turn.tools,
                    ui,
                    cancel,
                    &options.stop,
                    turn.stream_text,
                    &workspace,
                    &mut turn.item_seq,
                    on_response,
                )
                .await
            }
            Err(error) => Sampled::Terminal(error),
        };
        if let Some(batch) = steering {
            if cancel.is_cancelled() {
                turn.history.truncate_staged(batch.staged_start);
                cfg.inbox.restore_front(batch.steers);
                sampled = Sampled::Cancelled {
                    partial: Vec::new(),
                    produced_nothing: true,
                };
            } else {
                // 保持失败轮次的历史与响应式压缩所用的上下文。
                batch.commit(turn.history, ui.as_ref());
            }
        }
        let SampleOk {
            blocks,
            usage,
            outcome,
            reasoning_removals,
            invalid_tool_inputs,
        } = match turn.settle_sample(sampled, round, estimated).await {
            Ok(ok) => ok,
            Err(RoundStep::Retry) => continue,
            Err(RoundStep::Stop(ending)) => break 'turn ending,
        };
        if let Err(ending) = turn.absorb_round(&blocks, usage, &outcome, reasoning_removals, round)
        {
            break 'turn ending;
        }
        let step = match turn.classify_outcome(&outcome, &blocks, round) {
            Some(step) => step,
            None => {
                turn.dispatch_round(&blocks, &invalid_tool_inputs, round)
                    .await
            }
        };
        match step {
            RoundStep::Retry => continue,
            RoundStep::Stop(ending) => break 'turn ending,
        }
    };

    // The turn's one exit. Everything above decides *why* it ended; only here is
    // the result assembled, and only here does `final_text` get a value — so an
    // exit that says nothing about text hands back what the turn produced instead
    // of an empty string. Exits *before* the loop still return directly: nothing
    // has been produced yet, and there is nothing to lose.
    TurnOutcome {
        reason: ending.reason,
        final_text: ending.text.unwrap_or_else(|| turn.deliverable_text()),
        rounds: ending.rounds,
        structured_output: ending.structured,
        used_tools: turn.used_tools,
    }
}

/// Run a round's dispatch while writing each note its calls send ("about to
/// run", a permission question) into the session file, acknowledging only once
/// the line is written. The dispatch holds a sender for as long as it runs, so
/// the notes stop exactly when it finishes; `biased` drains a waiting note
/// before looking at the dispatch again.
async fn journal_tool_calls<T>(
    history: &mut History,
    mut notes: ToolJournalReceiver,
    dispatch: impl Future<Output = T>,
) -> T {
    let mut dispatch = std::pin::pin!(dispatch);
    loop {
        tokio::select! {
            biased;
            Some((note, written)) = notes.recv() => {
                match note {
                    JournalNote::Started { tool_use_id } => history.note_tool_started(&tool_use_id),
                    JournalNote::Approval { tool_use_id, record } => {
                        history.note_approval(&tool_use_id, &record);
                    }
                }
                let _ = written.send(());
            }
            done = &mut dispatch => return done,
        }
    }
}

/// Put the failed results for unreadable calls back where their calls were.
/// Pairing is by id, but order is what a person reads in the transcript, so a
/// result sits next to the call it answers.
fn merge_invalid_results(
    blocks: &[ContentBlock],
    invalid: &[(String, String)],
    dispatched: Vec<ContentBlock>,
) -> Vec<ContentBlock> {
    if invalid.is_empty() {
        return dispatched;
    }
    let mut dispatched = VecDeque::from(dispatched);
    let mut merged = Vec::with_capacity(dispatched.len() + invalid.len());
    for block in blocks {
        let ContentBlock::ToolUse { id, .. } = block else {
            continue;
        };
        match invalid.iter().find(|(invalid_id, _)| invalid_id == id) {
            Some((id, message)) => merged.push(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: message.clone().into(),
                is_error: true,
            }),
            // Ordinary calls come back in request order, so the front of the
            // queue is this block's result.
            None => {
                if let Some(result) = dispatched.pop_front() {
                    merged.push(result);
                }
            }
        }
    }
    // A dispatcher that returned more results than there were calls (an
    // envelope unwrapped into several, say) keeps all of them: dropping a
    // result would orphan a call.
    merged.extend(dispatched);
    merged
}

async fn dispatch_structured_tools(
    tool_uses: Vec<(String, String, Value)>,
    ctx: &ToolCtx,
    schema: &Value,
) -> (Vec<ContentBlock>, Option<Value>, Option<String>) {
    let mut results: Vec<Option<ContentBlock>> = (0..tool_uses.len()).map(|_| None).collect();
    let mut ordinary_positions = Vec::new();
    let mut ordinary_calls = Vec::new();
    let mut accepted = None;
    let mut accepted_id = None;

    for (position, (id, name, input)) in tool_uses.into_iter().enumerate() {
        if name == crate::structured_output::TOOL_NAME {
            let result = if accepted.is_some() {
                crate::structured_output::error_result(
                    id,
                    "only one structured_output call may complete a turn",
                )
            } else {
                match crate::structured_output::input_value(schema, &input).and_then(|value| {
                    crate::structured_output::validate_value(schema, value).map(|()| value.clone())
                }) {
                    Ok(value) => {
                        accepted = Some(value);
                        accepted_id = Some(id.clone());
                        crate::structured_output::validated_result(id)
                    }
                    Err(error) => crate::structured_output::error_result(id, &error),
                }
            };
            results[position] = Some(result);
        } else {
            ordinary_positions.push(position);
            ordinary_calls.push((id, name, input));
        }
    }

    // `tool_uses` reached dispatch_round normalized, so execution must not
    // unwrap another call_tool layer here.
    let ordinary_results = crate::tools::dispatch_normalized_tools(ordinary_calls, ctx).await;
    for (position, result) in ordinary_positions.into_iter().zip(ordinary_results) {
        results[position] = Some(result);
    }

    (
        results
            .into_iter()
            .map(|result| result.expect("every tool use has one result"))
            .collect(),
        accepted,
        accepted_id,
    )
}

/// Defense in depth at the history/dispatch boundary. Adapters already enforce
/// these rules; core repeats them so no provider implementation can construct
/// replayable or dispatchable state outside the canonical assistant contract.
fn validate_assistant_result(
    outcome: &AssistantOutcome,
    blocks: &[ContentBlock],
) -> Result<(), String> {
    let mut tool_ids = HashSet::new();
    let mut has_tool = false;
    for block in blocks {
        match block {
            ContentBlock::Text { text } if text.is_empty() => {
                return Err("provider returned an empty assistant text block".into());
            }
            ContentBlock::RedactedThinking { data } if data.is_empty() => {
                return Err("provider returned an empty redacted thinking block".into());
            }
            ContentBlock::Thinking {
                thinking,
                signature,
            } if thinking.is_empty() && signature.is_empty() => {
                return Err("provider returned an empty thinking block".into());
            }
            ContentBlock::ToolUse { id, name, input } => {
                has_tool = true;
                if id.is_empty() || name.is_empty() {
                    return Err("provider returned a tool call with an empty identity".into());
                }
                if !input.is_object() {
                    return Err(format!(
                        "provider returned non-object input for tool {name}"
                    ));
                }
                if !tool_ids.insert(id) {
                    return Err("provider returned duplicate tool call ids".into());
                }
            }
            ContentBlock::Image { .. } | ContentBlock::ToolResult { .. } => {
                return Err("provider returned a non-assistant output block".into());
            }
            ContentBlock::Text { .. }
            | ContentBlock::Thinking { .. }
            | ContentBlock::RedactedThinking { .. } => {}
        }
    }
    match (matches!(outcome, AssistantOutcome::ToolUse), has_tool) {
        (true, false) => Err("provider reported tool use without a tool call".into()),
        (false, true) => Err("provider returned a tool call for a non-tool outcome".into()),
        _ => Ok(()),
    }
}

fn record_provider_assistant(
    history: &mut History,
    attempt: &FrozenProviderAttempt,
    blocks: Vec<ContentBlock>,
) {
    if blocks.is_empty() {
        return;
    }
    history.record_provider_assistant(blocks, attempt);
}

/// All text blocks of a sampled response, in provider order. Used both to end
/// a turn and to preserve every cut-off segment before a continuation nudge.
fn text_content(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// How one round decides the turn ends. Exists so the loop cannot build a
/// `TurnOutcome` itself: there is exactly one place that does, and it is the
/// place that knows what the turn produced. `text: None` means "hand back
/// everything the turn produced" and is the default an exit gets by saying
/// nothing; a site that means something narrower — the completed answer, a
/// truncated-then-continued deliverable — says so with `Some`. Writing
/// `Some(String::new())` is still possible, but now it is a visible claim that
/// this exit really has nothing, not an oversight.
struct Ending {
    reason: EndReason,
    text: Option<String>,
    rounds: usize,
    structured: Option<serde_json::Value>,
}

impl Ending {
    /// Stop without a narrowed deliverable: hand back everything the turn
    /// produced, with no structured result.
    fn stop(reason: EndReason, rounds: usize) -> Self {
        Self {
            reason,
            text: None,
            rounds,
            structured: None,
        }
    }
}

/// Cap on resuming a turn after a retryable mid-response stream failure. Bounds
/// a flapping upstream: each resume costs a round, and a stream that keeps dying
/// is a real outage the turn should surface rather than grind against.
const STREAM_RESUME_LIMIT: u32 = 3;
const STREAM_RESUME_MSG: &str = "Your previous response was cut off by a transient \
connection failure, not by you. Continue exactly where you left off.";

const TRUNCATION_RECOVERY_LIMIT: u32 = 3;
const TRUNCATION_CONTINUE_MSG: &str = "Your previous response was cut off by the output token \
limit. Continue exactly where you left off; break the remaining work into smaller pieces.";

struct StagedInbox {
    steers: Vec<InboxItem>,
    staged_start: usize,
}

impl StagedInbox {
    fn commit(self, history: &mut History, ui: &dyn Ui) {
        history.commit_staged();
        for event in self.steers.iter().filter_map(inbox_event) {
            ui.emit(&event);
        }
    }
}

/// 后台条目在请求前落盘，以便中断后仍可回放。同批 steer 放在它们后面暂存，
/// 两组各自保留原队列顺序。
fn drain_inbox(inbox: &Inbox, history: &mut History, ui: &dyn Ui) -> Option<StagedInbox> {
    let wait_for_response = ui.wait_for_steer_response();
    let mut steers = Vec::new();
    for mut item in inbox.drain() {
        match &mut item {
            InboxItem::Steer { .. } if wait_for_response => {
                steers.push(item);
                continue;
            }
            InboxItem::SubAgentResult { summary, .. }
            | InboxItem::ProgramResult { summary, .. } => {
                *summary = history.offload_text(std::mem::take(summary));
            }
            _ => {}
        }
        let event = inbox_event(&item);
        history.record(item.into_user_message());
        if let Some(event) = event {
            ui.emit(&event);
        }
    }
    if steers.is_empty() {
        return None;
    }
    let staged_start = history.staged_len();
    for steer in &steers {
        history.stage(steer.clone().into_user_message());
    }
    Some(StagedInbox {
        steers,
        staged_start,
    })
}

fn inbox_event(item: &InboxItem) -> Option<Event> {
    match item {
        InboxItem::ScheduledPrompt {
            id,
            origin,
            scheduled_for_ms,
            reason,
            missed,
            ..
        } => Some(Event::ScheduledTaskUpdated(crate::event::ScheduledTask {
            id: id.clone(),
            origin: *origin,
            status: crate::event::ScheduledTaskStatus::Fired,
            scheduled_for_ms: Some(*scheduled_for_ms),
            reason: reason.clone(),
            detail: (*missed).then(|| "missed while inactive; confirmation required".into()),
        })),
        InboxItem::SchedulerFailure { summary } => {
            Some(Event::ScheduledTaskUpdated(crate::event::ScheduledTask {
                id: "scheduler".into(),
                origin: crate::event::ScheduledTaskOrigin::Cron,
                status: crate::event::ScheduledTaskStatus::Failed,
                scheduled_for_ms: None,
                reason: None,
                detail: Some(summary.clone()),
            }))
        }
        InboxItem::Steer { text, .. } => Some(Event::SteerDelivered { text: text.clone() }),
        _ => None,
    }
}

/// Hand the model its own todo list back when the list has stood still (plan
/// 190). Its only other view of the list is its own `todo_write` arguments,
/// which a few rounds of tool output push out of reach.
///
/// This belongs here, at the round boundary, and nowhere near
/// [`injected_context`]: that is the synthetic first user message, at the head
/// of the cache prefix, where a per-round change would break the prefix for
/// the whole session. Appended at the end of history it is a small increment
/// after the prefix instead. `todo_write` is depth-0 only, so a sub-agent —
/// which cannot see or write the list — is never reminded of it.
fn remind_todos(cfg: &Config, history: &mut History, depth: u8) -> bool {
    if depth > 0 {
        return false;
    }
    let Some(reminder) = cfg.todos.round_boundary_reminder() else {
        return false;
    };
    let reminder = history.offload_text(reminder);
    history.record(Message::injected(Injected::Harness, reminder));
    true
}

/// Name the files the model read that changed on disk since (plan 197), as a
/// message of its own at the end of history — the same place and shape as
/// [`remind_todos`], and for the same reason: after the cache prefix, and in
/// the rollout so a replay or resume shows it where the model saw it.
///
/// Every depth: a sub-agent reads files too, into a `FileState` of its own.
///
/// The disk check is synchronous IO over every re-armable path, so it runs on
/// the blocking pool (plan 265); this round boundary waits for its answer but
/// not on a runtime worker.
async fn remind_changed_reads(cfg: &Config, history: &mut History) {
    let workspace = cfg.effective_workspace();
    let Some(reminder) = crate::tools::changed_reads_reminder_async(
        Arc::clone(&workspace.file_state),
        workspace.cwd.clone(),
    )
    .await
    else {
        return;
    };
    let reminder = history.offload_text(reminder);
    history.record(Message::injected(Injected::Harness, reminder));
}

fn remind_background_shells(cfg: &Config, history: &mut History) -> bool {
    if !crate::agent_type::tool_available(cfg.tool_allowlist.as_deref(), "bash_output") {
        return history.record_background_wait_reminder(None);
    }
    history.record_background_wait_reminder(cfg.background_shells.wait_reminder())
}

fn drain_local_mailbox(cfg: &Config, history: &mut History, ui: &Arc<dyn Ui>) {
    let Some(batch) = cfg.local_agent.claim_boundary() else {
        return;
    };
    for item in batch.items().iter().cloned() {
        history.record(item.into_user_message());
    }
    batch.commit(ui);
}

/// The plan-mode operating instructions, injected while the session is in plan
/// mode (plan 37): the hard gate blocks writes, this tells the model what to do
/// instead. Rides every depth — a sub-agent is read-only in plan mode too — but
/// only the top level presents a plan, so only it is told how.
///
/// The top-level text spells out what to DO with a choice that is the user's
/// (plan 216): the approval is a bare Yes/No, and a rule that only said "the
/// plan must be decided" still left a real model ending one plan in three with
/// "confirm which one". `questions` = this front-end answers ask_user_question.
fn plan_mode_reminder(depth: u8, questions: bool) -> String {
    const GATE: &str = "This session is in PLAN MODE. Only read-only exploration is allowed: \
        read files, search, and run read-only commands to understand the task. Do NOT modify \
        files or run commands with side effects — such calls are blocked by the permission gate.";
    if depth > 0 {
        return format!(
            "<plan-mode>\n{GATE} Report what you find; the top-level agent writes the plan.\n</plan-mode>"
        );
    }
    let ask = if questions {
        "call ask_user_question, then write the plan with their answer"
    } else {
        "ask in your reply and end your turn without calling exit_plan_mode, then write the plan \
         once they have answered"
    };
    format!(
        "<plan-mode>\n{GATE}\n\nWhen the plan is ready, call exit_plan_mode with the full plan \
         text. The user answers Yes, which means implement exactly this plan, or No, which stops the \
         turn so they can say what to change. So the plan has to be decided before you call it:\n\
         - If a choice changes what gets built — the approach, the behaviour, the interface or the \
         scope — and the user could reasonably want it either way, ask them before writing the plan, \
         even when you have a sensible default in mind (offer that default first, as the recommended \
         option): {ask}.\n\
         - Style and conventions (naming, docstring format, file layout) are yours: follow what the \
         code already does, or the common choice. What the code or the request already fixes is \
         not a question either.\n\
         - The plan has no alternatives, no optional steps and no open questions, and it does not \
         end by asking the user to confirm or pick: their Yes is the confirmation.\n\n\
         Make no changes until the plan is approved.\n</plan-mode>"
    )
}

// Thread-local: tests in one binary run in parallel, and a shared counter
// would count another test's turn.
#[cfg(test)]
thread_local! {
    static INJECTED_CONTEXT_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn injected_context_builds() -> usize {
    INJECTED_CONTEXT_BUILDS.with(std::cell::Cell::get)
}

/// The synthetic first user message: the plan-mode reminder (when in plan mode),
/// project instructions, project memory, the skills catalog, and the
/// deferred-tools notice, in that order. Project instructions, memory and the
/// skills catalog are session-stable; a dynamic MCP catalog may replace the
/// deferred-tools notice at a round boundary, while the mode reminder changes
/// only on explicit mode toggles. The skills catalog rides only depth-0
/// requests (skills are a top-level feature; see the `skill` tool registration
/// in `turn_rounds`).
fn injected_context(
    cfg: &Config,
    workspace: &crate::config::EffectiveWorkspace,
    depth: u8,
) -> Option<String> {
    #[cfg(test)]
    INJECTED_CONTEXT_BUILDS.with(|builds| builds.set(builds.get() + 1));
    let parts: Vec<String> = injected_segments(cfg, workspace, depth)
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

const SUBAGENT_MEMORY_NOTE: &str = "This is a sub-agent: project memory is read-only here. \
Report any fact worth keeping to the main agent; it owns the write.";

/// The parts of [`injected_context`], labeled, in request order. `/context`
/// reads the same list, so the breakdown cannot drift from what is sent.
pub(crate) fn injected_segments(
    cfg: &Config,
    workspace: &crate::config::EffectiveWorkspace,
    depth: u8,
) -> Vec<(&'static str, String)> {
    let plan_reminder = (workspace.permissions.mode() == crate::permissions::Mode::Plan)
        .then(|| plan_mode_reminder(depth, cfg.surface.questions));
    let skills_catalog = (depth == 0)
        .then(|| crate::skills::skills_catalog(&cfg.skills))
        .flatten();
    let project_memory = cfg.project_memory.as_ref().and_then(|memory| {
        let mut text = memory.index().map(str::to_owned);
        if depth > 0 {
            match text.as_mut() {
                Some(text) => {
                    text.push_str("\n\n");
                    text.push_str(SUBAGENT_MEMORY_NOTE);
                }
                None => text = Some(SUBAGENT_MEMORY_NOTE.to_string()),
            }
        }
        text
    });
    [
        ("plan-mode reminder", plan_reminder),
        ("project instructions", cfg.project_instructions.clone()),
        ("project memory", project_memory),
        ("skills catalog", skills_catalog),
        ("deferred-tool notice", crate::tools::deferred_notice(cfg)),
    ]
    .into_iter()
    .filter_map(|(label, text)| text.map(|text| (label, text)))
    .collect()
}

/// What the next request is estimated to cost. A provider-reported anchor is
/// the whole previous request — system prompt, tool array and injected first
/// message included — so only what history added since is on top of it.
/// Without one, history's estimate covers history alone and `overhead` supplies
/// the other three; adding them on top of an anchor would count them twice.
fn estimate_request(history: &History, overhead: impl FnOnce() -> u64) -> u64 {
    match history.has_usage_anchor() {
        true => history.estimated_tokens(),
        false => history.estimated_tokens() + overhead(),
    }
}

/// The part of a request that is not history.
fn request_overhead_tokens(
    system: &str,
    tools: &[kloop_protocol::ToolDef],
    injected: Option<&str>,
) -> u64 {
    let tools: u64 = tools
        .iter()
        .map(crate::history::estimate_tool_def_tokens)
        .sum();
    crate::history::estimate_text_tokens(system)
        + tools
        + injected.map_or(0, crate::history::estimate_text_tokens)
}

/// The context size a front end shows between turns (`/cost`, the gauge): the
/// next depth-0 request, estimated as [`estimate_request`] does inside a turn.
pub fn context_estimate(cfg: &Arc<Config>, history: &History) -> u64 {
    estimate_request(history, || {
        let workspace = cfg.effective_workspace();
        // A catalog that will not hold still long enough to build is left out
        // rather than failing a display number; the turn itself will say so.
        let tools = top_level_tool_defs(cfg).unwrap_or_default();
        request_overhead_tokens(
            &workspace.system,
            &tools,
            injected_context(cfg, &workspace, 0).as_deref(),
        )
    })
}

/// The depth-0 tool array a turn started now would send. `/context` sizes it.
pub(crate) fn top_level_tool_defs(
    cfg: &Arc<Config>,
) -> std::result::Result<Vec<kloop_protocol::ToolDef>, String> {
    build_tools(cfg, 0, &TurnOptions::default()).map(|(tools, _)| tools)
}

#[cfg(test)]
mod stop_tests;
#[cfg(test)]
mod tests;
