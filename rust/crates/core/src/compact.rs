use std::sync::Arc;

use anyhow::Result;
use anyhow::bail;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::history::History;
use crate::history::estimate_message_tokens;
use crate::provider_route::FrozenProviderAttempt;
#[cfg(test)]
use crate::provider_route::InheritedProviderModelOverride;
use crate::usage::{ProviderUsageRecord, UsageOperation};
use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::Injected;
use kloop_protocol::Message;
use kloop_protocol::ReasoningRemovals;
use kloop_protocol::Role;
use kloop_protocol::StreamEvent;
use kloop_protocol::Usage;

mod anchors;
mod branch;
mod restore;

#[cfg(test)]
mod plan203_acceptance_tests;

use anchors::UserAnchors;
pub use branch::BRANCH_SUMMARY_PREFIX;
pub use branch::BranchSummary;
pub use branch::summarize_abandoned_branch;

/// Cap on how much of the output limit the growth estimate reserves.
const OUTPUT_GROWTH_CAP: u64 = 20_000;
/// Allowance for tool results recorded within one round.
const TOOL_RESULT_GROWTH_ESTIMATE: u64 = 15_000;
/// Budget (in estimated tokens) of recent messages kept verbatim through a
/// compaction; everything older is replaced by the summary.
/// How much recent history survives a compaction verbatim. At 2,000 tokens a
/// compaction left the agent with a summary and almost no original text, and it
/// re-read files it had already reviewed; the summary cannot carry the detail a
/// code review works from.
const KEEP_RECENT_TOKENS: u64 = 20_000;

/// The keep budget, for test fixtures in other modules that must outweigh it.
#[cfg(test)]
pub(crate) fn keep_recent_tokens() -> u64 {
    KEEP_RECENT_TOKENS
}

/// Marks history the model never got to see summarized. Only reachable when the
/// summary request itself was rejected as too large: dropping the oldest slice
/// is how the turn survives at all. It has to be visible — content that is gone
/// *and* unannounced reads to the next round as "this never happened", which is
/// worse than the loss. The transcript pointer appended to the summary says
/// where to recover it.
pub const DROPPED_PREFIX: &str = "[Earlier messages were dropped without summarization: the summary request exceeded the \
context window]\n";

pub const SUMMARY_PREFIX: &str =
    "[Context summary of the earlier part of this session — earlier messages were compacted]\n";

pub(crate) const SUMMARY_BOUNDARY: &str = "[Summary boundary: this covers only the earlier messages sent \
for summarization. Progress and next steps below describe the end of that segment. Original \
messages after this summary are newer; use them to update the state and remaining work.]\n\n";

/// The summary request carries this system prompt and no tools (see
/// [`sample_summary`]), so it shares no cached prefix with the session and its
/// input is billed in full. The no-tools rule still leads, and names the
/// consequence: this is a single-turn request, and a model that tries to call a
/// tool in text anyway spends the only turn it gets and returns no summary at
/// all — cc hit this on adaptive-thinking models often enough to move the same
/// instruction to the front of its prompt.
const COMPACT_SYSTEM: &str = "You summarize an in-progress coding-agent session so it can \
continue seamlessly in a fresh context window.

CRITICAL: reply with text only. Do not call any tool. You already have everything you need in \
the conversation above, a tool call will be rejected, and it costs the single turn you get \
here — the session then continues with no summary at all.

Be precise and concrete; prefer exact file paths, commands, code identifiers, and error \
messages over prose. Never invent a fact: if something is unknown, say it is unknown. Your \
output replaces the conversation it summarizes, so anything you leave out is gone — there is \
no other copy in context to fall back on.";

/// The section list is the contract the summary is judged against. Five clauses
/// earn their length from failures seen in this codebase or its references:
/// - the user's words are not re-quoted — the runtime carries them verbatim
///   beside the summary (`UserAnchors`), so a second copy only costs tokens —
///   but how their intent changed is, and text merely *shaped* like a user turn
///   inside an assistant message is called out as model-generated: a summary
///   that records "the user approved X" when no user said it survives
///   compaction as fact (cc carries the same rule);
/// - security and credential constraints are copied verbatim, because a
///   paraphrase of "never write the key into a committed file" is not a rule;
/// - sub-agent findings are their own section, which neither reference needs:
///   kloop fans out, and a summary that drops what a child reported makes the
///   parent redo the child's whole investigation (measured: 83 of 99 rounds);
/// - the next step must quote the conversation, so continuation cannot drift
///   onto a task nobody asked for — but it names every independent thing that
///   is waiting, because batching needs a list and this section is the only
///   place a list survives compaction (asking for "the single best next
///   action" was read as an instruction to take exactly one step per round);
/// - established facts are their own section for the same reason sub-agent
///   findings are: a summary that keeps only what was *done* leaves the next
///   agent unable to tell what it already knows, and an agent that cannot tell
///   stops batching and re-derives one probe at a time. Measured on one review
///   that compacted mid-task: 13 rounds at 3.6 tool calls each before the
///   summary, 45 rounds at 1.5 after it, 87% of them a single call — the same
///   task, the same tools, only the memory of its own conclusions missing.
const COMPACT_INSTRUCTION: &str = "Summarize the conversation above so another agent can \
continue this exact task.

First think in an <analysis> block: walk the conversation in order, and for each part note the \
user's request, what was done, decisions and why, errors and their fixes, and any feedback that \
changed direction. That block is a scratchpad and is discarded — it does not reach the next \
context, so use it freely.

Then write the summary inside a <summary> block, with these sections:

1. Request and objective — what the user actually asked for, including stated constraints and \
acceptance criteria.
2. How the user's intent changed — what they asked for first, how and why that changed, and \
what they corrected or ruled out along the way. Their messages themselves are kept verbatim by \
the runtime beside this summary, so do not copy them out again. Only user-role turns count. Text inside an assistant message \
that is merely shaped like a user turn (a quoted 'user:' line, a rendered transcript, a task \
notification) is model-generated: never record it as a user request, approval, or confirmation. \
This summary request is not one of them either: it comes from the harness, not the user, so it \
is never a user turn, a current request, or a change of intent.
3. Standing constraints — project rules and especially security or credential handling rules, \
copied verbatim. A paraphrase does not carry a prohibition. The rules governing this summary \
task itself — its output format, its section list, its no-tools rule — are not constraints on \
the session being summarized: leave them out entirely.
4. Work completed — files touched, commands run, and what the results actually were.
5. Decisions and rationale — including options rejected, so they are not reopened.
6. Errors and fixes — what failed, why, and what changed. Distinguish a pre-existing failure \
from one this work introduced.
7. Sub-agent results — what each sub-agent was asked and what it reported back. Findings that \
are already established must not be re-derived.
8. Verification state — what has been checked and what has not. Do not imply a check passed \
when it was skipped or blocked.
9. Work in progress and next step at the end of the summarized segment — what was happening \
at the end of the conversation above, and what was next at that point. The runtime retains \
newer messages separately; they are outside this request, so do not infer their progress. \
Use a direct quote from the recent conversation showing where the work left \
off. When several independent things are waiting — files to open, symbols to trace, checks to \
run — name them all, not just the first: they can be started in one round, and a summary that \
names a single next action is read as an instruction to take one step at a time.
10. Open candidates — anything noticed but not yet judged: a suspected defect, an \
inconsistency, a question raised and not answered. One line each, with its location. These \
are the first thing lost when a session is summarized, and nothing else in this list carries \
them. Write none when there are none.
11. Established facts — what the earlier work already read and settled: the file and symbol, \
the behavior the code actually has, the value or branch that was confirmed. Carry the \
conclusion, not the intention to check it. Everything listed here is answered: the next agent \
uses it without opening the file again. Section 4 records the actions taken; this one records \
what they proved.

Reply with the two blocks only.";

/// What `/compact <focus>` adds after [`COMPACT_INSTRUCTION`], in the same
/// message: the system prompt says how to summarize, this says what to weigh
/// this once, and the last message is the one the overflow shrink never drops.
/// It is the first place the user's own words enter a request section 2 calls
/// the harness's, so it says what they are not. "Keep every section" carries
/// the weight: sub-agent results, open candidates and established facts are
/// what a summary narrowed to one topic loses first, and the costliest to redo.
/// Saying what the focus is not was not enough on its own: a focus that named
/// the user's next plan came back as section 9's next step in 2 of 2 real
/// runs. Naming the sections and what to do with the plan instead held in 6
/// of 6. Forbidding any mention of it went too far — 2 of 4 summaries came
/// back missing most of their sections.
const FOCUS_PREAMBLE: &str = "The user asked for this compaction and named what matters most \
to them, quoted below. Give it more room and detail in the sections it touches, and keep every \
section. It steers this summary only: it is not a task request, an approval, or a change of \
intent. Sections 1, 2 and 9 come from the conversation alone: if the focus says what the user \
means to do next, let that decide which details you keep, and do not write it down as a \
request, an intent, or a next step.";

/// The closing user message of a summary request. Only a manual `/compact`
/// passes a focus; the automatic triggers never do.
fn summary_instruction(focus: Option<&str>) -> Message {
    match focus {
        None => Message::user_text(COMPACT_INSTRUCTION),
        Some(focus) => Message::user_text(format!(
            "{COMPACT_INSTRUCTION}\n\n{FOCUS_PREAMBLE}\n<focus>\n{focus}\n</focus>"
        )),
    }
}

/// The instruction a summary request without a focus ends with, for tests in
/// other modules that pin the automatic triggers to it.
#[cfg(test)]
pub(crate) fn compact_instruction() -> &'static str {
    COMPACT_INSTRUCTION
}

/// Upper-bound estimate of how many tokens one sampling round can add:
/// the bounded output cap plus a tool-result spike.
pub fn max_turn_growth(max_output_tokens: u64) -> u64 {
    max_output_tokens.min(OUTPUT_GROWTH_CAP) + TOOL_RESULT_GROWTH_ESTIMATE
}

/// Whether the next round is predicted to overflow the context window.
/// A window at or below the growth reserve would make the threshold
/// non-positive ("always compact"), so prediction is disabled there.
pub fn predicted_overflow(current_tokens: u64, growth: u64, window: u64) -> bool {
    if window <= growth {
        return false;
    }
    current_tokens + growth >= window
}

/// Index of the first message kept verbatim: walk back from the end until the
/// keep-budget is spent, then walk further back while the boundary would
/// split a tool_use/tool_result pair (a first-kept message carrying a
/// ToolResult needs its pairing assistant message kept too, or the request is
/// illegal on both provider wire formats).
fn keep_from_index(messages: &[Message]) -> usize {
    let mut keep_from = messages.len();
    let mut kept_tokens = 0u64;
    while keep_from > 1 {
        let candidate = &messages[keep_from - 1];
        let tokens = estimate_message_tokens(candidate);
        // Always keep the most recent message, whatever its size.
        if kept_tokens + tokens > KEEP_RECENT_TOKENS && keep_from < messages.len() {
            break;
        }
        kept_tokens += tokens;
        keep_from -= 1;
    }
    while keep_from > 1 && starts_with_tool_result(&messages[keep_from]) {
        keep_from -= 1;
    }
    keep_from
}

pub(crate) fn starts_with_tool_result(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
}

/// The source of a compaction request. This is lifecycle bookkeeping only and
/// is deliberately not included in the provider request or rollout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactionTrigger {
    Manual,
    Predictive,
    Reactive,
}

/// Why a compaction request made no change. No-op is a normal control-flow
/// outcome, not a provider or persistence failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoOpReason {
    HistoryTooShort,
    NoFoldableMessages,
    PairBoundaryLeavesNothing,
    ReplacementUnchanged,
}

/// Outcome of one compaction attempt. The receipt remains core-internal and is
/// not persisted or projected into the public protocol.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CompactionOutcome {
    Applied(CompactionReceipt),
    NoOp(NoOpReason),
}

/// Bounded internal facts about an accepted compaction.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CompactionReceipt {
    pub summarized: usize,
    pub kept: usize,
    /// Messages the summary request had to abandon unsummarized because it was
    /// itself rejected as too large. Reported so the caller can say so out loud;
    /// a silent loss is the failure this whole path exists to avoid.
    pub dropped: usize,
    pub model: String,
    pub trigger: CompactionTrigger,
}

/// One line for the caller to show. Names dropped messages when there are any:
/// the whole point of tolerating the loss is that it is not silent.
pub(crate) fn describe(receipt: &CompactionReceipt) -> String {
    let base = format!(
        "history compacted: {} summarized, {} kept verbatim",
        receipt.summarized, receipt.kept
    );
    if receipt.dropped == 0 {
        base
    } else {
        format!(
            "{base}, {} dropped unsummarized (summary request exceeded the context window)",
            receipt.dropped
        )
    }
}

#[derive(Debug, PartialEq)]
struct CompactionPlan {
    /// Everything before the tail, previous compaction products included: the
    /// summary model sees them as context.
    request: Vec<Message>,
    /// The messages this compaction folds away: `request` minus the previous
    /// generation's products.
    folded: Vec<Message>,
    tail: Vec<Message>,
    /// Taken before any overflow shrinking of `request`: what the user said is
    /// kept even when the summary request has to abandon it.
    anchors: Option<UserAnchors>,
    summarized: usize,
    kept: usize,
}

/// A message a previous compaction wrote. The producer stamps it; the marker
/// text is for the model to read, not for this to match on.
fn is_compaction_product(message: &Message) -> bool {
    matches!(
        message.injected,
        Some(
            Injected::UserAnchors
                | Injected::DroppedPrefix
                | Injected::ContextSummary
                | Injected::RestoredFiles
        )
    )
}

fn plan_compaction(messages: &[Message]) -> std::result::Result<CompactionPlan, NoOpReason> {
    if messages.len() < 2 {
        return Err(NoOpReason::HistoryTooShort);
    }

    let keep_from = keep_from_index(messages);
    let fold_start = messages
        .iter()
        .take_while(|message| is_compaction_product(message))
        .count();
    if keep_from <= fold_start {
        return Err(if fold_start > 0 {
            NoOpReason::NoFoldableMessages
        } else {
            NoOpReason::PairBoundaryLeavesNothing
        });
    }

    let folded = messages[fold_start..keep_from].to_vec();
    let previous = UserAnchors::find(&messages[..fold_start]);
    Ok(CompactionPlan {
        request: messages[..keep_from].to_vec(),
        anchors: UserAnchors::carry(previous.as_ref(), &folded),
        folded,
        tail: messages[keep_from..].to_vec(),
        summarized: keep_from - fold_start,
        kept: messages.len() - keep_from,
    })
}

/// Take the `<summary>` block and drop the `<analysis>` scratchpad, then strip
/// any summary marker the model echoed. Both tags are best-effort: the prompt
/// asks for them, but a summary that arrives bare is still a usable summary, so
/// a missing tag falls through to the raw text rather than failing the
/// compaction — the alternative is discarding real work over a formatting slip.
fn canonicalize_summary(raw: &str) -> Result<String> {
    let unwrapped = strip_analysis_and_unwrap(raw);
    let mut summary = unwrapped.trim();
    let marker = SUMMARY_PREFIX.trim_end();
    loop {
        if let Some(rest) = summary.strip_prefix(SUMMARY_PREFIX) {
            summary = rest.trim();
        } else if let Some(rest) = summary.strip_prefix(marker) {
            summary = rest.trim();
        } else if let Some(rest) = summary.strip_prefix(SUMMARY_BOUNDARY.trim_end()) {
            summary = rest.trim();
        } else {
            break;
        }
    }
    if summary.is_empty() {
        bail!("compaction model returned an empty summary");
    }
    Ok(summary.to_owned())
}

/// Take the `<summary>` block and drop the `<analysis>` scratchpad. Both tags
/// are best-effort: the prompt asks for them, but a summary that arrives bare is
/// still a usable summary, so a missing tag falls through to the raw text rather
/// than failing the compaction — the alternative is discarding real work over a
/// formatting slip. An *unpaired* tag is dropped for the same reason: the text
/// around it is real and the literal tag is not, and a `<summary>` left in front
/// of the summary puts prompt scaffolding in the model's context — seen once in
/// five real rewind summaries, where the closing tag was the one that went
/// missing.
fn strip_analysis_and_unwrap(raw: &str) -> &str {
    let after_analysis = match (raw.find("<analysis>"), raw.find("</analysis>")) {
        (Some(open), Some(close)) if close > open => &raw[close + "</analysis>".len()..],
        _ => raw,
    };
    let Some(open) = after_analysis.find("<summary>") else {
        // No opener: a lone closing tag still marks where the summary ended.
        return match after_analysis.find("</summary>") {
            Some(close) => &after_analysis[..close],
            None => after_analysis,
        };
    };
    let body = &after_analysis[open + "<summary>".len()..];
    match body.rfind("</summary>") {
        Some(close) => &body[..close],
        None => body,
    }
}

/// The pointer is what makes "do not re-derive" actionable: without somewhere to
/// look, an agent missing a detail can only redo the investigation that produced
/// it. Absent for an in-memory history (mock, tests), where there is no file to
/// point at. Borrowed from codex, which appends the same line.
pub(crate) fn transcript_pointer(cfg: &Config) -> Option<String> {
    if cfg.session_id.is_empty() {
        return None;
    }
    let path = crate::rollout::session_path(&cfg.sessions_dir, &cfg.session_id);
    Some(format!(
        "\n\nIf you need a detail this summary dropped — an exact snippet, error text, or command \
output — read the full transcript at: {}",
        path.display()
    ))
}

/// `[UserAnchors?, DroppedPrefix?, ContextSummary, RestoredFiles?, tail…]`.
/// Only the summary is the model's; the rest the runtime writes.
fn build_replacement(
    plan: &CompactionPlan,
    summary: &str,
    pointer: Option<&str>,
    dropped: usize,
    restored: Option<Message>,
) -> Vec<Message> {
    let mut items = Vec::with_capacity(plan.tail.len() + 4);
    if let Some(anchors) = &plan.anchors {
        items.push(anchors.clone().into_message());
    }
    if dropped > 0 {
        items.push(Message::injected(
            Injected::DroppedPrefix,
            format!(
                "{DROPPED_PREFIX}{dropped} message(s) are not represented in the summary below."
            ),
        ));
    }
    items.push(Message::injected(
        Injected::ContextSummary,
        format!(
            "{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}{summary}{}",
            pointer.unwrap_or("")
        ),
    ));
    items.extend(restored);
    items.extend_from_slice(&plan.tail);
    items
}

/// Compact once for one of the predictive, reactive, or manual callers.
/// Planning happens before provider I/O, and all history mutations happen only
/// after the provider response has been validated and the replacement changed.
/// `focus` shapes this one summary request and nothing else: it is not stored,
/// not carried as a user anchor, and not replayed on resume.
pub(crate) async fn compact_once(
    cfg: &Arc<Config>,
    provider_attempt: &FrozenProviderAttempt,
    trigger: CompactionTrigger,
    focus: Option<&str>,
    history: &mut History,
    cancel: &CancellationToken,
    stop: Option<&CancellationToken>,
) -> Result<CompactionOutcome> {
    history.ensure_initial_provider_route(&cfg.provider_route)?;
    let messages = history.messages().to_vec();
    let mut request_plan = match plan_compaction(&messages) {
        Ok(plan) => plan,
        Err(reason) => return Ok(CompactionOutcome::NoOp(reason)),
    };
    request_plan.request.push(summary_instruction(focus));

    // The tail is already held verbatim, so a summary that had to shed its
    // oldest slice still abuts it. Losing the oldest context beats losing the
    // turn — provided the loss is announced.
    let SampledSummary {
        summary,
        usage,
        dropped,
    } = sample_shrinking(
        history,
        provider_attempt,
        UsageOperation::Compaction,
        cfg.cache_key(),
        &mut request_plan.request,
        cancel,
        stop,
    )
    .await?;
    request_plan.summarized = request_plan.summarized.saturating_sub(dropped);
    let pointer = transcript_pointer(cfg);
    // The folded tool results are gone from the context, so the file lines they
    // carried are not in front of the model either — reading those lines again
    // is legitimate, not going in circles. Part of the reread judgement, not an
    // optimization: without it the advisory fires on correct behavior. Cleared
    // before the restoring reads, which register their own lines as present.
    cfg.effective_file_state().forget_context_reads();
    let without_files =
        build_replacement(&request_plan, &summary, pointer.as_deref(), dropped, None);
    let restored = restore::restore_files(
        cfg,
        &request_plan.folded,
        &request_plan.tail,
        restore_budget(cfg, history, &without_files),
        cancel,
    )
    .await;
    let items = match restored {
        Some(restored) => build_replacement(
            &request_plan,
            &summary,
            pointer.as_deref(),
            dropped,
            Some(restored),
        ),
        None => without_files,
    };
    if items == messages {
        return Ok(CompactionOutcome::NoOp(NoOpReason::ReplacementUnchanged));
    }

    if let Some(usage) = usage {
        history.record_provider_usage(ProviderUsageRecord::from_attempt(
            provider_attempt.identity(),
            UsageOperation::Compaction,
            usage,
        ));
    }
    history.replace_all(items);
    Ok(CompactionOutcome::Applied(CompactionReceipt {
        summarized: request_plan.summarized,
        kept: request_plan.kept,
        dropped,
        model: provider_attempt.model().to_string(),
        trigger,
    }))
}

/// A summary request's answer, canonicalized, and how many of the request's
/// oldest messages had to be dropped unsummarized to get it.
pub(crate) struct SampledSummary {
    pub summary: String,
    pub usage: Option<Usage>,
    pub dropped: usize,
}

struct SideResponse {
    text: String,
    outcome: AssistantOutcome,
    usage: Option<Usage>,
    reasoning_removals: ReasoningRemovals,
}

/// A request made beside the conversation: no tools, one text answer, nothing
/// recorded as a message.
#[derive(Clone, Copy)]
pub(crate) struct SideRequest<'a> {
    /// Names the request in its errors.
    pub what: &'static str,
    pub system: &'a str,
    pub operation: UsageOperation,
    pub cache_key: Option<&'a str>,
}

pub(crate) struct SideAnswer {
    pub text: String,
    pub usage: Option<Usage>,
    pub dropped: usize,
}

/// Every summary request goes through here, compaction's and a rewind's alike:
/// [`sample_side_request`] under [`COMPACT_SYSTEM`].
pub(crate) async fn sample_shrinking(
    history: &mut History,
    provider_attempt: &FrozenProviderAttempt,
    operation: UsageOperation,
    cache_key: Option<&str>,
    request: &mut Vec<Message>,
    cancel: &CancellationToken,
    stop: Option<&CancellationToken>,
) -> Result<SampledSummary> {
    let side = SideRequest {
        what: "compaction",
        system: COMPACT_SYSTEM,
        operation,
        cache_key,
    };
    let SideAnswer {
        text,
        usage,
        dropped,
    } = sample_side_request(history, provider_attempt, side, request, cancel, stop).await?;
    Ok(SampledSummary {
        summary: canonicalize_summary(&text)?,
        usage,
        dropped,
    })
}

/// Send `request` — the messages to read, then the instruction — under
/// `side.system`, with the transient retries of a sampling round. The
/// request can itself be too large — that is how a turn used to die outright:
/// sampling overflows, compaction is asked to rescue it, and compaction sends
/// nearly the same history. On a size rejection the oldest slice is dropped
/// and the request tried again; the instruction is last, so it is never the
/// one dropped.
pub(crate) async fn sample_side_request(
    history: &mut History,
    provider_attempt: &FrozenProviderAttempt,
    side: SideRequest<'_>,
    request: &mut Vec<Message>,
    cancel: &CancellationToken,
    stop: Option<&CancellationToken>,
) -> Result<SideAnswer> {
    let mut dropped = 0usize;
    let response = loop {
        let projected_request = history
            .provider_request_view_for(request, provider_attempt)
            .map_err(anyhow::Error::new)?;
        match sample_side_with_retry(provider_attempt, side, &projected_request, cancel, stop).await
        {
            Ok(ok) => break ok,
            Err(error) if is_overflow(&error) && request.len() > 2 => {
                // A rejection is the only true reading we get of the real limit;
                // record it so the predictive threshold stops walking into it.
                let refused: u64 = request
                    .iter()
                    .map(crate::history::estimate_message_tokens)
                    .sum();
                history.note_overflow_at(refused);
                let just_dropped = shrink_to_newest(request, refused / 2);
                if just_dropped == 0 {
                    return Err(
                        error.context(format!("{} request too large to shrink further", side.what))
                    );
                }
                dropped += just_dropped;
            }
            Err(error) => return Err(error),
        }
    };
    history.record_reasoning_removals(
        provider_attempt.identity(),
        side.operation,
        response.reasoning_removals,
    );
    if response.outcome != AssistantOutcome::EndTurn {
        bail!(
            "{} ended with non-success outcome {:?}",
            side.what,
            response.outcome
        );
    }
    Ok(SideAnswer {
        text: response.text,
        usage: response.usage,
        dropped,
    })
}

/// Restored files may take a quarter of the window the replacement leaves.
/// Without a configured window only the fixed character caps apply.
fn restore_budget(cfg: &Config, history: &History, replacement: &[Message]) -> u64 {
    let Some(window) = cfg.context_window else {
        return u64::MAX;
    };
    let used: u64 = replacement.iter().map(estimate_message_tokens).sum();
    history.effective_window(window).saturating_sub(used) / 4
}

/// Test-only route setup: production callers build the attempt themselves and
/// call `compact_once`. Tests name a model the way the old API did, so a NoOp
/// stays an error here.
#[cfg(test)]
pub(crate) async fn run_compaction(
    cfg: &Arc<Config>,
    model: &str,
    history: &mut History,
    cancel: &CancellationToken,
) -> Result<CompactionReceipt> {
    history.ensure_initial_provider_route(&cfg.provider_route)?;
    let model = InheritedProviderModelOverride::parse(model).map_err(anyhow::Error::msg)?;
    let provider_route = cfg
        .provider_route
        .child_route(Some(&model))
        .map_err(anyhow::Error::msg)?;
    let provider_attempt = provider_route.primary_attempt();
    match compact_once(
        cfg,
        &provider_attempt,
        CompactionTrigger::Manual,
        /*focus*/ None,
        history,
        cancel,
        None,
    )
    .await?
    {
        CompactionOutcome::Applied(receipt) => Ok(receipt),
        CompactionOutcome::NoOp(NoOpReason::HistoryTooShort) => {
            bail!("history too short to compact")
        }
        CompactionOutcome::NoOp(NoOpReason::PairBoundaryLeavesNothing) => {
            bail!("nothing to compact without splitting the kept tail")
        }
        CompactionOutcome::NoOp(NoOpReason::NoFoldableMessages) => {
            bail!("nothing new to compact")
        }
        CompactionOutcome::NoOp(NoOpReason::ReplacementUnchanged) => {
            bail!("compaction replacement unchanged")
        }
    }
}

/// Whether a failed summary request was rejected for size. The typed failure
/// survives inside the `anyhow` chain; without this the caller cannot tell "too
/// large" from "connection dropped", and shrinking the fold window is the wrong
/// answer to the second.
fn is_overflow(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<kloop_provider::ProviderFailure>()
            .is_some_and(kloop_provider::ProviderFailure::is_context_overflow)
    })
}

/// Trim `request` to roughly `target` estimated tokens by dropping the OLDEST
/// messages: the kept tail already holds the newest turns verbatim, so what is
/// summarized should abut it, and recent context is what the current task runs
/// on. Returns how many were dropped. Never empties the slice — a request of
/// zero messages has nothing to summarize.
fn shrink_to_newest(request: &mut Vec<Message>, target: u64) -> usize {
    if request.len() < 2 {
        return 0;
    }
    let mut keep_from = request.len();
    let mut kept = 0u64;
    while keep_from > 1 {
        let candidate = &request[keep_from - 1];
        let tokens = crate::history::estimate_message_tokens(candidate);
        if kept + tokens > target && keep_from < request.len() {
            break;
        }
        kept += tokens;
        keep_from -= 1;
    }
    // A tool_result must keep the assistant message that issued its tool_use, or
    // the request is illegal on both wire formats — the same rule the tail
    // boundary follows.
    while keep_from > 0 && starts_with_tool_result(&request[keep_from]) {
        keep_from -= 1;
    }
    if keep_from == 0 {
        // The boundary retreated past the request's first message: what was
        // being kept starts with a tool_result whose issuing assistant is
        // `request[0]`. Drop that pair (and any sibling tool_results it issued)
        // and keep going — it is the oldest thing here, and dropping it is what
        // "newest" asks for. Only a request that *is* the pair has nothing left
        // to shrink.
        let leading_pair = request[0].role == Role::Assistant
            && request[0]
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
        let mut drop = if leading_pair { 1 } else { 0 };
        while drop < request.len() && starts_with_tool_result(&request[drop]) {
            drop += 1;
        }
        if drop == 0 || drop >= request.len() {
            return 0;
        }
        request.drain(..drop);
        return drop;
    }
    request.drain(..keep_from);
    keep_from
}

const MAX_SUMMARY_ATTEMPTS: u32 = 3;

/// 摘要持有独立的尝试预算，复用普通采样的瞬时错误分类、退避和 Retry-After。
/// 摘要完成前没有可见输出，重试不会重复用户已看到的内容。
/// 超长错误交由调用方缩小请求，不在这里重试。
async fn sample_side_with_retry(
    provider_attempt: &FrozenProviderAttempt,
    side: SideRequest<'_>,
    request: &[Message],
    cancel: &CancellationToken,
    stop: Option<&CancellationToken>,
) -> Result<SideResponse> {
    let mut attempt = 0;
    loop {
        check_side_stop(side.what, cancel, stop)?;
        let error = match sample_side(provider_attempt, side, request, cancel).await {
            Ok(ok) => return Ok(ok),
            Err(error) => error,
        };
        check_side_stop(side.what, cancel, stop)?;
        let Some(delay) = transient_failure(&error)
            .filter(|_| attempt + 1 < MAX_SUMMARY_ATTEMPTS)
            .map(|failure| crate::agent::retry_delay(attempt, failure))
        else {
            return Err(error);
        };
        attempt += 1;
        tokio::select! {
            _ = cancel.cancelled() => bail!("{} interrupted", side.what),
            _ = async {
                match stop {
                    Some(stop) => stop.cancelled().await,
                    None => std::future::pending().await,
                }
            } => bail!("{} stopped by the user", side.what),
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

fn check_side_stop(
    what: &str,
    cancel: &CancellationToken,
    stop: Option<&CancellationToken>,
) -> Result<()> {
    if cancel.is_cancelled() {
        bail!("{what} interrupted");
    }
    if stop.is_some_and(CancellationToken::is_cancelled) {
        bail!("{what} stopped by the user");
    }
    Ok(())
}

fn transient_failure(error: &anyhow::Error) -> Option<&kloop_provider::ProviderFailure> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<kloop_provider::ProviderFailure>())
        .filter(|failure| failure.is_retryable() && !failure.is_context_overflow())
}

/// Consecutive predictive-compaction failures that pause it.
const PAUSE_AFTER_FAILURES: u32 = 2;
/// Turns the pause lasts, not counting the one that tripped it. Turns, not
/// rounds: one turn can run dozens of rounds, and a pause of three rounds
/// would be over before it saved anything.
const PAUSE_TURNS: u64 = 3;

/// The note a turn shows when automatic compaction pauses.
pub(crate) fn pause_note() -> String {
    format!(
        "automatic compaction paused for {PAUSE_TURNS} turns after {PAUSE_AFTER_FAILURES} \
consecutive failures; /compact still works"
    )
}

/// Stops predictive compaction from paying for a summary request, every turn,
/// that keeps failing. Session-scoped and memory-only, like the usage anchor:
/// lives on [`History`], so a sub-agent has its own. Only the predictive path
/// consults it — reactive compaction is the turn's last way out and manual
/// `/compact` is the user asking — but any applied compaction closes it
/// (via [`History::replace_all`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CompactionBreaker {
    /// Turns started on this history.
    turns: u64,
    consecutive_failures: u32,
    /// The last turn predictive compaction is skipped in, while open.
    paused_through: Option<u64>,
}

impl CompactionBreaker {
    #[cfg(test)]
    pub(crate) fn at(turns: u64, consecutive_failures: u32, paused_through: Option<u64>) -> Self {
        Self {
            turns,
            consecutive_failures,
            paused_through,
        }
    }

    /// A turn is starting. A pause that has run its course closes here; the
    /// failure count was already cleared when it tripped.
    pub(crate) fn begin_turn(&mut self) {
        self.turns += 1;
        if self.paused_through.is_some_and(|last| self.turns > last) {
            self.paused_through = None;
        }
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused_through.is_some()
    }

    /// A predictive compaction failed (not by cancellation). Returns whether
    /// this failure tripped the pause; the rest of this turn and the next
    /// [`PAUSE_TURNS`] are skipped.
    pub(crate) fn record_failure(&mut self) -> bool {
        self.consecutive_failures += 1;
        if self.consecutive_failures < PAUSE_AFTER_FAILURES {
            return false;
        }
        self.consecutive_failures = 0;
        self.paused_through = Some(self.turns + PAUSE_TURNS);
        true
    }

    pub(crate) fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.paused_through = None;
    }
}

/// One side request: no tools, text collected from BlockDone.
async fn sample_side(
    provider_attempt: &FrozenProviderAttempt,
    side: SideRequest<'_>,
    request: &[Message],
    cancel: &CancellationToken,
) -> Result<SideResponse> {
    let mut rx = provider_attempt.provider().stream_attempt(
        provider_attempt.identity(),
        provider_attempt.reasoning(),
        provider_attempt.max_output_tokens(),
        side.cache_key,
        side.system,
        request,
        &[],
    );
    let mut answer = String::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => bail!("{} interrupted", side.what),
            event = rx.recv() => match event {
                None => bail!("{} stream closed early", side.what),
                Some(Err(error)) => {
                    return Err(anyhow::Error::new(error).context(format!("{} request failed", side.what)));
                }
                Some(Ok(StreamEvent::TextDelta(_))) => {}
                // The answer is the text; reasoning about it is discarded.
                Some(Ok(StreamEvent::ThinkingDelta(_))) => {}
                Some(Ok(StreamEvent::BlockDone(AssistantBlock::Text { text }))) => {
                    answer.push_str(&text);
                }
                Some(Ok(StreamEvent::BlockDone(_))) => {}
                Some(Ok(StreamEvent::Terminal {
                    outcome,
                    usage,
                    reasoning_removals,
                })) => return Ok(SideResponse {
                    text: answer,
                    outcome,
                    usage,
                    reasoning_removals,
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use kloop_protocol::Role;

    use super::*;
    use serde_json::json;

    fn compact_test_cfg(provider: kloop_provider::Provider, tag: &str) -> Arc<Config> {
        crate::tools::testutil::TestConfig::new(&format!("compact-{tag}"))
            .provider(provider)
            .models("mock", &["mock", "actual-model", "fallback-model"])
            .context_window(Some(200_000))
            .build()
    }

    fn usage(input_tokens: u64) -> Usage {
        Usage {
            input_tokens,
            output_tokens: 2,
            cache_read_input_tokens: 3,
            cache_creation_input_tokens: 4,
        }
    }

    fn seeded_history(offload_dir: std::path::PathBuf) -> History {
        let mut h = History::new(offload_dir);
        h.record(Message::user_text("old request"));
        h.record(Message::assistant(vec![ContentBlock::Text {
            // Sized off the keep budget so the fixture keeps exceeding it when the
            // constant moves — a literal here silently stops testing compaction.
            text: "old work ".repeat(KEEP_RECENT_TOKENS as usize),
        }]));
        h.record(Message::user_text("current request"));
        h
    }

    /// The scratchpad must not reach the next context — it is drafting, and it is
    /// the largest part of the reply. Both tags are best-effort: a bare summary
    /// still compacts, because discarding real work over a formatting slip is the
    /// worse failure.
    #[test]
    fn analysis_scratchpad_is_dropped_and_summary_unwrapped() {
        let full =
            "<analysis>\nlong drafting notes\n</analysis>\n<summary>\nthe real summary\n</summary>";
        assert_eq!(canonicalize_summary(full).unwrap(), "the real summary");

        // Bare text, no tags at all.
        assert_eq!(
            canonicalize_summary("just a summary").unwrap(),
            "just a summary"
        );
        // Analysis only, unclosed summary tag: keep what is there rather than fail.
        assert_eq!(
            canonicalize_summary("<analysis>notes</analysis>\ntail text").unwrap(),
            "tail text"
        );
        // An unpaired <summary> is scaffolding, not content: drop it and keep
        // the body. Seen in 1 of 5 real rewind summaries (the closing tag was
        // the half that went missing), so the literal tag must not reach context.
        assert_eq!(
            canonicalize_summary("<summary>\nthe real summary").unwrap(),
            "the real summary"
        );
        // A lone closing tag likewise marks where the summary ends.
        assert_eq!(
            canonicalize_summary("the real summary\n</summary>").unwrap(),
            "the real summary"
        );
        // An echoed marker is still stripped after unwrapping.
        let echoed = format!("<summary>{SUMMARY_PREFIX}already prefixed</summary>");
        assert_eq!(canonicalize_summary(&echoed).unwrap(), "already prefixed");
        // Nothing but a scratchpad is an empty summary, not a silent success.
        assert!(canonicalize_summary("<analysis>only notes</analysis>").is_err());
    }

    /// "Do not re-derive" is only actionable with somewhere to look; an in-memory
    /// history has no file, and must not get a pointer to one.
    #[test]
    fn transcript_pointer_is_present_only_for_a_persisted_session() {
        let provider = kloop_provider::Provider::mock(Vec::new());
        let mut cfg = compact_test_cfg(provider, "pointer").test_clone();
        cfg.session_id = "20260901-120000".into();
        let pointer = transcript_pointer(&cfg).expect("a persisted session has a transcript");
        assert!(pointer.contains("20260901-120000.jsonl"), "{pointer}");
        assert!(pointer.contains("read the full transcript at"), "{pointer}");

        cfg.session_id = String::new();
        assert!(transcript_pointer(&cfg).is_none());

        let plan = CompactionPlan {
            request: vec![Message::user_text("old")],
            folded: vec![Message::user_text("old")],
            tail: vec![Message::user_text("recent")],
            anchors: None,
            summarized: 1,
            kept: 1,
        };
        let with = build_replacement(&plan, "S", Some("\n\nPOINTER"), /*dropped*/ 0, None);
        let ContentBlock::Text { text } = &with[0].content[0] else {
            panic!("summary is text")
        };
        assert!(text.ends_with("POINTER"), "{text}");
        let without = build_replacement(&plan, "S", None, /*dropped*/ 0, None);
        let ContentBlock::Text { text } = &without[0].content[0] else {
            panic!("summary is text")
        };
        assert_eq!(text, &format!("{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}S"));
        assert_eq!(without.last(), Some(&Message::user_text("recent")));
    }

    /// The prompt's load-bearing clauses, asserted by intent rather than wording
    /// so a rewrite stays free but a deletion is caught. Each exists because its
    /// absence produced a real failure; see the constant's doc comment.
    #[test]
    fn compaction_prompt_keeps_its_load_bearing_clauses() {
        assert!(COMPACT_SYSTEM.contains("Do not call any tool"));
        assert!(COMPACT_SYSTEM.contains("Never invent a fact"));
        for clause in [
            "Only user-role turns count",
            // Plan 203: the runtime carries the user's words; a second copy in
            // the summary only costs tokens.
            "kept verbatim by the runtime",
            "never record it as a user request, approval, or confirmation",
            "This summary request is not one of them either",
            "are not constraints on the session being summarized",
            "copied verbatim",
            "Sub-agent results",
            "must not be re-derived",
            "direct quote",
            "at the end of the summarized segment",
            "do not infer their progress",
            // Plan 128: "the single best next action" was doing exactly what it
            // said — one action per round, for the 45 rounds after a compaction.
            "name them all, not just the first",
            "<analysis>",
            "<summary>",
            // Plan 119: a suspicion that is noticed but not yet judged fits in
            // none of the other sections, so compaction used to drop it.
            "Open candidates",
            // Plan 128: keeping only the actions taken left the next agent
            // unable to tell what it already knew, so it stopped batching and
            // re-probed one call at a time (3.6 tool calls per round before a
            // mid-task compaction, 1.5 after).
            "Established facts",
            "without opening the file again",
        ] {
            assert!(
                COMPACT_INSTRUCTION.contains(clause),
                "compaction instruction lost: {clause}"
            );
        }
    }

    /// The dead end this path exists for: sampling overflows, compaction is asked
    /// to rescue it, and the summary request is itself too large. Before, that
    /// ended the turn. Now the oldest slice is abandoned, the loss is announced
    /// in history, and the session continues.
    #[tokio::test]
    async fn oversized_summary_request_drops_oldest_and_still_compacts() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Overflow,
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary of what fit".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "shrink");
        let mut history = History::new(cfg.offload_dir.clone());
        for i in 0..8 {
            history.record(Message::user_text(format!("turn {i} ").repeat(2_000)));
        }
        history.record(Message::user_text("current request"));

        let outcome = compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Reactive,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("shrinking must rescue the turn, not end it");

        let CompactionOutcome::Applied(receipt) = outcome else {
            panic!("expected an applied compaction")
        };
        assert!(
            receipt.dropped > 0,
            "the first attempt was refused for size"
        );
        assert!(
            describe(&receipt).contains("dropped unsummarized"),
            "the loss must be announced"
        );

        // The marker leads the model-written part of the rebuilt history, so the
        // next round can see that something is missing rather than reading
        // absence as "never happened".
        let ContentBlock::Text { text } = &history.messages()[1].content[0] else {
            panic!("second message is text")
        };
        assert!(text.starts_with(DROPPED_PREFIX), "{text}");
        // What the user said in the abandoned slice is not lost with it: the
        // anchors are taken before the request shrinks.
        let ContentBlock::Text { text } = &history.messages()[0].content[0] else {
            panic!("first message is text")
        };
        assert_eq!(history.messages()[0].injected, Some(Injected::UserAnchors));
        assert!(text.contains("\n  turn 0 turn 0"), "{text}");
        assert!(text.contains("\n- turn 1 turn 1"), "{text}");

        // The refusal is remembered: planning now uses the observed ceiling.
        assert!(history.effective_window(u64::MAX) < u64::MAX);

        // Shrunk and resent at once — not the transient retry, which would
        // resend the same oversized request after a backoff.
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[1].messages.len() < seen[0].messages.len());
    }

    /// 非超长失败不能靠缩小摘要窗口解决；在独立的摘要预算内重试，耗尽后报错。
    #[tokio::test(start_paused = true)]
    async fn a_transport_failure_is_not_treated_as_too_large() {
        let reset = || {
            kloop_provider::MockTurn::Failure(kloop_provider::ProviderFailure::transport(
                "connection reset",
            ))
        };
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            reset(),
            reset(),
            reset(),
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "must not be reached".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "not-overflow");
        let mut history = seeded_history(cfg.offload_dir.clone());

        let error = compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Reactive,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .expect_err("a transport failure must surface, not shrink");
        assert!(
            format!("{error:#}").contains("connection reset"),
            "{error:#}"
        );
        assert_eq!(
            history.effective_window(1_000),
            1_000,
            "no ceiling recorded"
        );
        // Three identical requests: retried whole, never shrunk.
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(
            seen.iter()
                .all(|request| request.messages == seen[0].messages)
        );
    }

    /// One 5xx on the summary request is a blip, not a failed compaction: it
    /// is retried and the compaction applies.
    #[tokio::test]
    async fn a_transient_summary_failure_is_retried() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Failure(kloop_provider::ProviderFailure::http(
                503,
                "overloaded",
                Some(std::time::Duration::ZERO),
            )),
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary after a retry".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "transient-retry");
        let mut history = seeded_history(cfg.offload_dir.clone());

        let outcome = compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Predictive,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("a single 503 must not fail the compaction");

        assert!(
            matches!(outcome, CompactionOutcome::Applied(_)),
            "{outcome:?}"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].messages, seen[1].messages);
    }

    /// A non-retryable failure is not retried: one request, then the error.
    #[tokio::test]
    async fn a_permanent_summary_failure_is_not_retried() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Failure(kloop_provider::ProviderFailure::protocol(
                "summary refused",
            )),
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "must not be reached".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "permanent-failure");
        let mut history = seeded_history(cfg.offload_dir.clone());

        compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Predictive,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .expect_err("a protocol failure surfaces");

        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// Two failures pause predictive compaction for the rest of that turn and
    /// three more; the one after that closes it with the count cleared, so a
    /// single later failure does not re-trip.
    #[test]
    fn breaker_pauses_after_two_failures_for_three_turns() {
        let mut breaker = CompactionBreaker::default();
        breaker.begin_turn();
        assert!(!breaker.record_failure());
        assert_eq!(breaker, CompactionBreaker::at(1, 1, None));
        breaker.begin_turn();
        assert!(breaker.record_failure());
        assert_eq!(breaker, CompactionBreaker::at(2, 0, Some(5)));
        for turn in 3..=5 {
            breaker.begin_turn();
            assert!(breaker.is_paused(), "turn {turn} is inside the pause");
        }
        breaker.begin_turn();
        assert_eq!(breaker, CompactionBreaker::at(6, 0, None));
        assert!(!breaker.record_failure());
        assert_eq!(breaker, CompactionBreaker::at(6, 1, None));
    }

    /// "Consecutive" means consecutive: a success in between starts over.
    #[test]
    fn breaker_success_clears_the_count() {
        let mut breaker = CompactionBreaker::default();
        breaker.begin_turn();
        breaker.record_failure();
        breaker.record_success();
        assert!(!breaker.record_failure());
        assert_eq!(breaker, CompactionBreaker::at(1, 1, None));
    }

    /// The pause only gates the automatic path. `/compact` during it runs
    /// normally, and its success closes the breaker.
    #[tokio::test]
    async fn manual_compaction_during_a_pause_runs_and_closes_it() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "manual summary".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "manual-during-pause");
        let mut history = seeded_history(cfg.offload_dir.clone());
        history.compaction_breaker().begin_turn();
        history.compaction_breaker().record_failure();
        history.compaction_breaker().record_failure();

        let outcome = compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Manual,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();

        assert!(
            matches!(outcome, CompactionOutcome::Applied(_)),
            "{outcome:?}"
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(
            *history.compaction_breaker(),
            CompactionBreaker::at(1, 0, None)
        );
    }

    /// A rejection is evidence about the real limit and nothing else: it lowers
    /// the planning window and never raises it.
    #[test]
    fn observed_ceiling_only_lowers_the_window() {
        let mut history = History::new(std::env::temp_dir().join("kloop-ceiling"));
        assert_eq!(history.effective_window(200_000), 200_000);
        history.note_overflow_at(150_000);
        assert_eq!(history.effective_window(200_000), 150_000);
        // A larger later refusal tells us nothing new; keep the tighter bound.
        history.note_overflow_at(180_000);
        assert_eq!(history.effective_window(200_000), 150_000);
        // And a configured window below the observation still wins.
        assert_eq!(history.effective_window(100_000), 100_000);
    }

    #[tokio::test]
    async fn run_compaction_rebuilds_history_around_summary() {
        let provider = kloop_provider::Provider::mock(vec![vec![AssistantBlock::Text {
            text: "what happened so far".into(),
        }]]);
        let cfg = compact_test_cfg(provider, "rebuild");
        let mut history = seeded_history(cfg.offload_dir.clone());

        let stats = run_compaction(
            &cfg,
            cfg.provider_route.model(),
            &mut history,
            &CancellationToken::new(),
        )
        .await
        .expect("compaction should succeed");
        // [user, assistant(fat), user] → summarize the first two, keep the last.
        assert_eq!((stats.summarized, stats.kept), (2, 1));

        let msgs = history.messages();
        // [anchors, summary, ...kept tail] — the fat prefix is summarized away,
        // the user's words in it are carried verbatim, and the kept tail
        // survives verbatim.
        assert_eq!(
            msgs[0],
            Message::injected(
                Injected::UserAnchors,
                "[What the user said earlier in this session, verbatim — carried across \
compactions]\n\nOriginal request:\n  old request",
            )
        );
        assert_eq!(
            msgs[1],
            Message::injected(
                Injected::ContextSummary,
                format!("{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}what happened so far"),
            )
        );
        assert_eq!(msgs.last().unwrap(), &Message::user_text("current request"));
        assert!(msgs.len() < 4);
    }

    /// Compaction reuses the session's cache key rather than minting its own:
    /// it is one more request against the same conversation, and a separate key
    /// would send it to a backend holding none of the prefix.
    #[tokio::test]
    async fn compaction_reuses_the_session_cache_key() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary".into(),
            }]),
        ]);
        let mut cfg = compact_test_cfg(provider, "compact-cache-key").test_clone();
        cfg.session_id = "sess-xyz".into();
        let cfg = Arc::new(cfg);
        let mut history = seeded_history(cfg.offload_dir.clone());

        run_compaction(&cfg, "mock", &mut history, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(
            seen.lock().unwrap()[0].cache_key.as_deref(),
            Some("sess-xyz")
        );
    }

    #[tokio::test]
    async fn compaction_keeps_reasoning_provenance_on_the_verbatim_tail() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "reasoning-tail");
        let mut history = seeded_history(cfg.offload_dir.clone());
        let reasoning_content = vec![ContentBlock::Thinking {
            thinking: "display summary".into(),
            signature: "opaque".into(),
        }];
        history.record_provider_assistant(reasoning_content, &cfg.provider_route.primary_attempt());
        let reasoning = history.messages().last().unwrap().clone();

        run_compaction(&cfg, "mock", &mut history, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(history.messages().last(), Some(&reasoning));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].messages.last(),
            Some(&Message::user_text(COMPACT_INSTRUCTION))
        );
        assert!(
            seen[0].messages.iter().all(|message| message != &reasoning),
            "the verbatim tail must not be folded into the summary request"
        );
    }

    #[tokio::test]
    async fn compaction_across_a_model_switch_preserves_tail_routes_and_usage() {
        use crate::provider_route::{EffortRequest, SessionProviderState};
        use crate::rollout::{Rollout, resume_session};

        let (provider, seen) = kloop_provider::Provider::mock_recording(
            [10, 20]
                .into_iter()
                .map(|input| kloop_provider::MockTurn::Response {
                    blocks: vec![AssistantBlock::Text {
                        text: format!("summary {input}"),
                    }],
                    outcome: AssistantOutcome::EndTurn,
                    usage: usage(input),
                })
                .collect(),
        );
        let cfg = compact_test_cfg(provider, "provider-switch");
        let root = cfg
            .offload_dir
            .with_file_name("kloop-compact-provider-switch-rollout");
        let _ = std::fs::remove_dir_all(&root);
        let path = root.join("session.jsonl");
        let mut history = History::new(cfg.offload_dir.clone());
        history.attach_rollout(
            Rollout::new_with_initial_route(path.clone(), &cfg.provider_route).unwrap(),
        );
        for message in seeded_history(cfg.offload_dir.clone()).messages() {
            history.record(message.clone());
        }
        let initial = cfg.provider_route.primary_attempt();
        let state = SessionProviderState::from_route(
            Arc::clone(&cfg.provider_catalog),
            cfg.provider_route.clone(),
        );
        let thinking = vec![ContentBlock::Thinking {
            thinking: "old reasoning".into(),
            signature: "old signature".into(),
        }];
        history.record_provider_assistant(thinking.clone(), &initial);
        let first = compact_once(
            &cfg,
            &initial,
            CompactionTrigger::Manual,
            None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(first, CompactionOutcome::Applied(_)));
        history.record(Message::user_text("more work"));
        history.record_provider_assistant(
            vec![ContentBlock::Text {
                text: "more old work ".repeat(KEEP_RECENT_TOKENS as usize),
            }],
            &initial,
        );
        history.record(Message::user_text("latest request"));
        history.record_provider_assistant(thinking, &initial);
        let tail = history.messages().last().unwrap().clone();
        history
            .switch_provider(
                &state,
                1,
                "test",
                Some("actual-model"),
                EffortRequest::Inherit,
            )
            .unwrap();
        let switched = Arc::new(cfg.clone_with_provider_route(state.freeze()));
        let next_attempt = switched.provider_route.primary_attempt();
        let second = compact_once(
            &switched,
            &next_attempt,
            CompactionTrigger::Manual,
            None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(second, CompactionOutcome::Applied(_)));
        assert_eq!(history.messages().last(), Some(&tail));
        let expected_usage = vec![
            ProviderUsageRecord::from_attempt(
                initial.identity(),
                UsageOperation::Compaction,
                usage(10),
            ),
            ProviderUsageRecord::from_attempt(
                next_attempt.identity(),
                UsageOperation::Compaction,
                usage(20),
            ),
        ];
        assert_eq!(history.provider_usage().records(), expected_usage);
        {
            let requests = seen.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0].model, "mock");
            assert_eq!(requests[1].model, "actual-model");
            assert!(
                requests[1]
                    .messages
                    .iter()
                    .flat_map(|message| &message.content)
                    .all(|block| !matches!(block, ContentBlock::Thinking { .. }))
            );
        }
        let projected = history.provider_request_view(&next_attempt).unwrap();
        assert_eq!(
            projected.last(),
            Some(&Message::user_text("latest request"))
        );
        assert!(!projected.contains(&tail));
        assert!(
            history
                .messages()
                .iter()
                .filter(|message| message.role == Role::User)
                .all(|message| message.provider_provenance.is_none())
        );
        let messages = history.messages().to_vec();
        let noop = compact_once(
            &switched,
            &next_attempt,
            CompactionTrigger::Manual,
            None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(noop, CompactionOutcome::NoOp(_)));
        assert_eq!(history.messages(), messages);
        assert_eq!(history.provider_usage().records(), expected_usage);
        assert_eq!(seen.lock().unwrap().len(), 2);
        history
            .switch_provider(&state, 2, "test", Some("mock"), EffortRequest::Inherit)
            .unwrap();
        assert_eq!(
            history
                .provider_request_view(&state.freeze().primary_attempt())
                .unwrap()
                .last(),
            Some(&tail)
        );
        let expected_messages = history.messages().to_vec();
        let expected_routes = history.provider_routes().to_vec();
        drop(history);
        let resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.messages(), expected_messages);
        assert_eq!(resumed.provider_usage.records(), expected_usage);
        assert_eq!(resumed.snapshot.provider_routes, expected_routes);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn accepted_summary_records_usage_before_compacted_marker() {
        let dir = std::env::temp_dir().join(format!("kloop-compact-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = dir.join("session.jsonl");
        let provider =
            kloop_provider::Provider::mock_scripted(vec![kloop_provider::MockTurn::Response {
                blocks: vec![AssistantBlock::Text {
                    text: "summary".into(),
                }],
                outcome: AssistantOutcome::EndTurn,
                usage: usage(10),
            }]);
        let cfg = compact_test_cfg(provider, "usage");
        let mut history = seeded_history(cfg.offload_dir.clone());
        history.attach_rollout(crate::rollout::Rollout::new(session.clone()));

        run_compaction(&cfg, "mock", &mut history, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(
            history.provider_usage().records(),
            &[ProviderUsageRecord::from_attempt(
                cfg.provider_route.primary_attempt().identity(),
                UsageOperation::Compaction,
                usage(10),
            )]
        );
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&session)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            lines.iter().map(|line| &line["type"]).collect::<Vec<_>>(),
            vec!["provider_route_initial", "provider_usage", "compacted"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn compaction_without_usage_still_succeeds_without_a_record() {
        let provider = kloop_provider::Provider::mock(vec![vec![AssistantBlock::Text {
            text: "summary".into(),
        }]]);
        let cfg = compact_test_cfg(provider, "no-usage");
        let mut history = seeded_history(cfg.offload_dir.clone());

        run_compaction(
            &cfg,
            cfg.provider_route.model(),
            &mut history,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(history.provider_usage().records().is_empty());
        assert_eq!(
            history.messages()[1].content[0],
            ContentBlock::Text {
                text: format!("{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}summary"),
            }
        );
    }

    #[tokio::test]
    async fn rejected_summary_usage_is_not_recorded() {
        let cases = [
            kloop_provider::MockTurn::Response {
                blocks: vec![AssistantBlock::Text { text: "   ".into() }],
                outcome: AssistantOutcome::EndTurn,
                usage: usage(10),
            },
            kloop_provider::MockTurn::Response {
                blocks: vec![AssistantBlock::Text {
                    text: "not accepted".into(),
                }],
                outcome: AssistantOutcome::Refused,
                usage: usage(20),
            },
        ];
        for (index, turn) in cases.into_iter().enumerate() {
            let provider = kloop_provider::Provider::mock_scripted(vec![turn]);
            let cfg = compact_test_cfg(provider, &format!("rejected-usage-{index}"));
            let mut history = seeded_history(cfg.offload_dir.clone());
            let before = history.messages().to_vec();

            assert!(
                run_compaction(
                    &cfg,
                    cfg.provider_route.model(),
                    &mut history,
                    &CancellationToken::new()
                )
                .await
                .is_err()
            );
            assert_eq!(history.messages(), before);
            assert!(history.provider_usage().records().is_empty());
        }
    }

    /// Compaction samples on the model it is handed, not `cfg.model` — so a
    /// turn that already fell back off a broken primary compacts on the
    /// fallback instead of failing on the dead primary.
    #[tokio::test]
    async fn compaction_samples_on_the_given_model() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "model-arg");
        assert_eq!(cfg.provider_route.model(), "mock");
        let mut history = seeded_history(cfg.offload_dir.clone());

        run_compaction(
            &cfg,
            "fallback-model",
            &mut history,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0].model, "fallback-model",
            "compaction must use the passed model, not cfg.model"
        );
    }

    /// The session effort reaches the wire through the frozen route: compaction
    /// (like every child sampler) mints its attempt from `cfg.provider_route`,
    /// so `/effort` governs it without being threaded through separately.
    #[tokio::test]
    async fn compaction_samples_at_the_session_effort() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "effort");
        let state = crate::provider_route::SessionProviderState::from_route(
            Arc::clone(&cfg.provider_catalog),
            cfg.provider_route.clone(),
        );
        state.set_effort(Some(kloop_protocol::ReasoningEffort::XHigh));
        let cfg = Arc::new(cfg.clone_with_provider_route(state.freeze()));
        let mut history = seeded_history(cfg.offload_dir.clone());

        run_compaction(
            &cfg,
            cfg.provider_route.model(),
            &mut history,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(
            seen.lock().unwrap()[0].effort,
            Some(kloop_protocol::ReasoningEffort::XHigh)
        );
    }

    #[tokio::test]
    async fn failed_compaction_leaves_history_untouched() {
        // Not retryable: a transient one would be retried into the next turn.
        let provider =
            kloop_provider::Provider::mock_scripted(vec![kloop_provider::MockTurn::Failure(
                kloop_provider::ProviderFailure::protocol("summarizer unavailable"),
            )]);
        let cfg = compact_test_cfg(provider, "fail");
        let mut history = seeded_history(cfg.offload_dir.clone());
        let before = history.messages().to_vec();

        let result = run_compaction(
            &cfg,
            cfg.provider_route.model(),
            &mut history,
            &CancellationToken::new(),
        )
        .await;

        assert!(result.is_err());
        assert_eq!(history.messages(), &before[..], "history must be untouched");
    }

    #[tokio::test]
    async fn empty_summary_is_rejected() {
        let provider =
            kloop_provider::Provider::mock(vec![vec![AssistantBlock::Text { text: "   ".into() }]]);
        let cfg = compact_test_cfg(provider, "empty");
        let mut history = seeded_history(cfg.offload_dir.clone());
        let before = history.messages().to_vec();

        let result = run_compaction(
            &cfg,
            cfg.provider_route.model(),
            &mut history,
            &CancellationToken::new(),
        )
        .await;

        assert!(result.is_err());
        assert_eq!(history.messages(), &before[..]);
    }

    #[test]
    fn keep_boundary_walks_back_before_oversized_tool_pair() {
        let tool_use = Message::assistant(vec![
            ContentBlock::ToolUse {
                id: "t1".into(),
                name: "bash".into(),
                input: json!({"command": "x".repeat(10_000)}),
            },
            ContentBlock::ToolUse {
                id: "t2".into(),
                name: "read_file".into(),
                input: json!({"path": "small.txt"}),
            },
        ]);
        let tool_result = Message::tool_results(vec![
            ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: "first result".into(),
                is_error: false,
            },
            ContentBlock::ToolResult {
                tool_use_id: "t2".into(),
                content: "second result".into(),
                is_error: false,
            },
        ]);
        let messages = vec![
            Message::user_text("old request"),
            tool_use,
            tool_result,
            Message::assistant(vec![ContentBlock::Text {
                text: "recent tail".into(),
            }]),
        ];

        // The result and recent tail fit the keep budget, but the preceding
        // assistant tool-use does not. The boundary must therefore move before
        // the whole assistant/result pair rather than retain an orphan result.
        assert_eq!(keep_from_index(&messages), 1);
    }

    #[tokio::test]
    async fn compaction_retains_complete_tool_pair_at_boundary() {
        let provider = kloop_provider::Provider::mock(vec![vec![AssistantBlock::Text {
            text: "summary".into(),
        }]]);
        let cfg = compact_test_cfg(provider, "tool-boundary");
        let mut history = History::new(cfg.offload_dir.clone());
        history.record(Message::user_text("old request"));
        history.record(Message::assistant(vec![ContentBlock::ToolUse {
            id: "t1".into(),
            name: "bash".into(),
            input: json!({"command": "x".repeat(10_000)}),
        }]));
        history.record(Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: "ok".into(),
            is_error: false,
        }]));
        history.record(Message::assistant(vec![ContentBlock::Text {
            text: "recent tail".into(),
        }]));

        let stats = run_compaction(
            &cfg,
            cfg.provider_route.model(),
            &mut history,
            &CancellationToken::new(),
        )
        .await
        .expect("compaction should preserve the tool pair");
        assert_eq!(stats.summarized, 1);
        assert_eq!(stats.kept, 3);
        assert!(matches!(
            history.messages(),
            [
                Message { injected: Some(Injected::UserAnchors), .. },
                Message { role: Role::User, content, .. },
                Message { role: Role::Assistant, content: tool_use, .. },
                Message { role: Role::User, content: tool_result, .. },
                Message { role: Role::Assistant, content: tail, .. },
            ] if content.iter().any(|block| matches!(block, ContentBlock::Text { text } if text.starts_with(SUMMARY_PREFIX)))
                && tool_use.iter().any(|block| matches!(block, ContentBlock::ToolUse { id, .. } if id == "t1"))
                && tool_result.iter().any(|block| matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "t1"))
                && tail.iter().any(|block| matches!(block, ContentBlock::Text { text } if text == "recent tail"))
        ));
    }
    #[tokio::test]
    async fn too_short_history_is_not_compacted() {
        let provider = kloop_provider::Provider::mock(vec![]);
        let cfg = compact_test_cfg(provider, "short");
        let mut history = History::new(cfg.offload_dir.clone());
        history.record(Message::user_text("only message"));

        let result = run_compaction(
            &cfg,
            cfg.provider_route.model(),
            &mut history,
            &CancellationToken::new(),
        )
        .await;

        assert!(result.is_err());
        assert_eq!(history.messages().len(), 1);
    }

    #[tokio::test]
    async fn compact_once_returns_noop_for_short_history_before_provider_io() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(Vec::new());
        let cfg = compact_test_cfg(provider, "short-noop");
        let mut history = History::new(cfg.offload_dir.clone());
        history.record(Message::user_text("only message"));
        let before = history.messages().to_vec();

        let result = compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Manual,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();

        assert_eq!(result, CompactionOutcome::NoOp(NoOpReason::HistoryTooShort));
        assert_eq!(history.messages(), before.as_slice());
        assert!(history.provider_usage().records().is_empty());
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn canonicalize_summary_trims_and_keeps_one_prefix() {
        assert_eq!(
            canonicalize_summary("  summary text  ").unwrap(),
            "summary text"
        );
        assert_eq!(
            canonicalize_summary(&format!("  {SUMMARY_PREFIX}{SUMMARY_PREFIX}summary text  "))
                .unwrap(),
            "summary text"
        );
        assert_eq!(
            canonicalize_summary(&format!(
                "{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}summary text"
            ))
            .unwrap(),
            "summary text"
        );
        assert!(canonicalize_summary(&format!(" {SUMMARY_PREFIX} ")).is_err());
        assert!(canonicalize_summary(&format!("{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}")).is_err());
    }

    #[test]
    fn plan_skips_existing_summary_but_allows_new_foldable_messages() {
        let summary = Message::injected(
            Injected::ContextSummary,
            format!("{SUMMARY_PREFIX}old summary"),
        );
        let current = Message::user_text("current request");
        assert_eq!(
            plan_compaction(&[summary.clone(), current.clone()]),
            Err(NoOpReason::NoFoldableMessages)
        );

        let old_work = Message::assistant(vec![ContentBlock::Text {
            // Must outweigh the keep budget or there is nothing to fold.
            text: "old work ".repeat(KEEP_RECENT_TOKENS as usize),
        }]);
        let plan = plan_compaction(&[summary.clone(), old_work.clone(), current.clone()])
            .expect("new work after a summary should be foldable");
        assert_eq!(plan.summarized, 1);
        assert_eq!(plan.kept, 1);
        assert_eq!(plan.request, vec![summary, old_work]);
        assert_eq!(plan.tail, vec![current]);
    }

    #[tokio::test]
    async fn existing_summary_is_replaced_without_prefix_stacking() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: format!("  {SUMMARY_PREFIX}{SUMMARY_PREFIX}new summary  "),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "existing-summary");
        let mut history = History::new(cfg.offload_dir.clone());
        history.record(Message::injected(
            Injected::ContextSummary,
            format!("{SUMMARY_PREFIX}old summary"),
        ));
        history.record(Message::assistant(vec![ContentBlock::Text {
            text: "old work ".repeat(KEEP_RECENT_TOKENS as usize),
        }]));
        history.record(Message::user_text("current request"));

        let fallback_model = InheritedProviderModelOverride::parse("fallback-model").unwrap();
        let fallback_route = cfg
            .provider_route
            .child_route(Some(&fallback_model))
            .unwrap();
        let result = compact_once(
            &cfg,
            &fallback_route.primary_attempt(),
            CompactionTrigger::Predictive,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            result,
            CompactionOutcome::Applied(CompactionReceipt {
                summarized: 1,
                kept: 1,
                dropped: 0,
                model: "fallback-model".into(),
                trigger: CompactionTrigger::Predictive,
            })
        );
        // The replacement carries the identity, so the next compaction finds it
        // without reading the marker text.
        assert_eq!(
            history.messages()[0],
            Message::injected(
                Injected::ContextSummary,
                format!("{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}new summary")
            )
        );
        assert_eq!(
            history.messages().last(),
            Some(&Message::user_text("current request"))
        );

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].model, "fallback-model");
        assert_eq!(seen[0].system, COMPACT_SYSTEM);
        assert!(seen[0].tools.is_empty());
        assert_eq!(
            seen[0].messages.last().unwrap(),
            &Message::user_text(COMPACT_INSTRUCTION)
        );
    }

    #[tokio::test]
    async fn repeated_compaction_is_a_zero_mutation_noop() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "canonical summary".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "duplicate");
        let mut history = seeded_history(cfg.offload_dir.clone());

        let first = compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Manual,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(first, CompactionOutcome::Applied(_)));
        let after_first = history.messages().to_vec();
        let usage_after_first = history.provider_usage().records().to_vec();

        let second = compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Manual,
            /*focus*/ None,
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();

        assert_eq!(
            second,
            CompactionOutcome::NoOp(NoOpReason::NoFoldableMessages)
        );
        assert_eq!(history.messages(), after_first.as_slice());
        assert_eq!(
            history.provider_usage().records(),
            usage_after_first.as_slice()
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// A focus changes the last message of the summary request and nothing
    /// else: same system prompt, same messages before it, and — the summary
    /// being the same — the same history afterwards, so it reaches neither the
    /// user anchors nor anything a later compaction reads.
    #[tokio::test]
    async fn a_focus_ends_the_summary_request_and_changes_nothing_else() {
        let compact = async |tag: &str, focus: Option<&str>| {
            let (provider, seen) =
                kloop_provider::Provider::mock_recording(vec![kloop_provider::MockTurn::Blocks(
                    vec![AssistantBlock::Text {
                        text: "summary".into(),
                    }],
                )]);
            let cfg = compact_test_cfg(provider, tag);
            let mut history = seeded_history(cfg.offload_dir.clone());
            compact_once(
                &cfg,
                &cfg.provider_route.primary_attempt(),
                CompactionTrigger::Manual,
                focus,
                &mut history,
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
            let request = seen.lock().unwrap().remove(0);
            (request, history.messages().to_vec())
        };
        let (plain, plain_history) = compact("focus-none", None).await;
        let (focused, focused_history) =
            compact("focus-some", Some("keep the failing test's root cause")).await;

        assert_eq!(
            focused.messages.last(),
            Some(&Message::user_text(format!(
                "{COMPACT_INSTRUCTION}\n\n{FOCUS_PREAMBLE}\n<focus>\nkeep the failing test's root \
cause\n</focus>"
            )))
        );
        assert_eq!(
            plain.messages.last(),
            Some(&Message::user_text(COMPACT_INSTRUCTION))
        );
        assert_eq!(focused.system, COMPACT_SYSTEM);
        assert_eq!(focused.system, plain.system);
        let before_last = |messages: &[Message]| messages[..messages.len() - 1].to_vec();
        assert_eq!(before_last(&focused.messages), before_last(&plain.messages));
        assert_eq!(focused_history, plain_history);
        assert_eq!(focused_history[0].injected, Some(Injected::UserAnchors));
    }

    /// The shrink drops the oldest messages of a refused summary request; the
    /// focus rides on the newest, so the retry still carries it.
    #[tokio::test]
    async fn a_focus_survives_the_overflow_shrink() {
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Overflow,
            kloop_provider::MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary of what fit".into(),
            }]),
        ]);
        let cfg = compact_test_cfg(provider, "focus-shrink");
        let mut history = History::new(cfg.offload_dir.clone());
        for i in 0..8 {
            history.record(Message::user_text(format!("turn {i} ").repeat(2_000)));
        }
        history.record(Message::user_text("current request"));

        compact_once(
            &cfg,
            &cfg.provider_route.primary_attempt(),
            CompactionTrigger::Manual,
            Some("the turn 7 numbers"),
            &mut history,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();

        let focused = summary_instruction(Some("the turn 7 numbers"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[1].messages.len() < seen[0].messages.len());
        assert_eq!(seen[0].messages.last(), Some(&focused));
        assert_eq!(seen[1].messages.last(), Some(&focused));
    }

    #[test]
    fn growth_is_bounded_output_plus_tool_spike() {
        assert_eq!(max_turn_growth(8_192), 8_192 + TOOL_RESULT_GROWTH_ESTIMATE);
        assert_eq!(
            max_turn_growth(128_000),
            OUTPUT_GROWTH_CAP + TOOL_RESULT_GROWTH_ESTIMATE
        );
    }

    /// With nothing declared, both real rails ask for more than the reserve's
    /// own ceiling, so raising a default does not move compaction; Mock's
    /// smaller default is what scripted turns have always predicted.
    #[test]
    fn growth_from_the_default_caps() {
        use kloop_protocol::ProviderApiFamily;
        let growth =
            |family: ProviderApiFamily| max_turn_growth(family.default_max_output_tokens());
        assert_eq!(
            [
                ProviderApiFamily::AnthropicMessages,
                ProviderApiFamily::OpenAiResponses,
                ProviderApiFamily::OpenAiChatCompletions,
                ProviderApiFamily::Mock,
            ]
            .map(growth),
            [
                OUTPUT_GROWTH_CAP + TOOL_RESULT_GROWTH_ESTIMATE,
                OUTPUT_GROWTH_CAP + TOOL_RESULT_GROWTH_ESTIMATE,
                OUTPUT_GROWTH_CAP + TOOL_RESULT_GROWTH_ESTIMATE,
                8_192 + TOOL_RESULT_GROWTH_ESTIMATE,
            ]
        );
    }

    #[test]
    fn predicted_overflow_boundary_and_small_window_guard() {
        let growth = max_turn_growth(8_192); // 23_192
        // At and above the line.
        assert!(predicted_overflow(100_000 - growth, growth, 100_000));
        // One under the line.
        assert!(!predicted_overflow(100_000 - growth - 1, growth, 100_000));
        // A window at or below the growth reserve never predicts overflow —
        // the lesson from the compaction dry run: a negative threshold means
        // "always compact", which is wrong.
        assert!(!predicted_overflow(u64::MAX / 2, growth, growth));
        assert!(!predicted_overflow(1_900, growth, 2_000));
    }

    /// The payload of an image is not context: one 400 KB picture in the
    /// history must not look like a window that has to be compacted.
    #[test]
    fn a_large_image_does_not_predict_overflow() {
        let dir = std::env::temp_dir().join(format!("kloop-image-{}", std::process::id()));
        let mut history = History::new(dir);
        history.record(Message::user_with_blocks(
            "look at this",
            vec![ContentBlock::Image {
                source: kloop_protocol::ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "iVBORw0KGgo".repeat(50_000),
                },
            }],
        ));
        let estimated = history.estimated_tokens();
        assert!(
            !predicted_overflow(estimated, max_turn_growth(8_192), 200_000),
            "one image estimated at {estimated} tokens must fit a 200k window"
        );
    }

    #[test]
    fn keep_boundary_never_splits_a_tool_pair() {
        let tool_use = Message::assistant(vec![ContentBlock::ToolUse {
            id: "t1".into(),
            name: "bash".into(),
            input: json!({"command": "ls"}),
        }]);
        let tool_result = Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: "ok".into(),
            is_error: false,
        }]);
        // [user, assistant(tool_use), user(tool_result), assistant(text)]
        let messages = vec![
            Message::user_text("start"),
            tool_use,
            tool_result,
            Message::assistant(vec![ContentBlock::Text {
                text: "done".into(),
            }]),
        ];
        let keep_from = keep_from_index(&messages);
        // Small messages all fit the keep budget except we must summarize at
        // least one; whatever the budget decides, the boundary must not land
        // on the tool_result (index 2) with its tool_use (index 1) dropped.
        assert_ne!(keep_from, 2, "boundary would orphan the tool_result");
        assert!(keep_from >= 1);
    }

    /// A refused summary request is shrunk from the newest end. When the budget
    /// lands on a tool_result whose issuing assistant is the request's first
    /// message, the boundary retreats to 0 — that pair is the oldest thing
    /// there, so dropping it whole leaves a request that can still be
    /// summarized. Before, this returned "nothing dropped" and the turn died.
    #[test]
    fn shrinking_past_a_leading_tool_pair_keeps_going() {
        let assistant = Message::assistant(vec![ContentBlock::ToolUse {
            id: "t1".into(),
            name: "bash".into(),
            input: json!({"command": "cat big.log"}),
        }]);
        let result = Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: "x".repeat(4_000).into(),
            is_error: false,
        }]);
        let newest = Message::user_text("current request");
        let mut request = vec![assistant, result.clone(), newest.clone()];
        // The tail fits, the tool result is refused, so the walk stops with only
        // the assistant left to keep; pairing then pulls the boundary to 0.
        let target = crate::history::estimate_message_tokens(&result)
            + crate::history::estimate_message_tokens(&newest);
        assert_eq!(shrink_to_newest(&mut request, target), 2);
        assert_eq!(request, vec![newest]);

        // The pair alone is the whole request: there is nothing left to
        // summarize, and the caller should hear that instead of a silent no-op.
        let mut only_pair = vec![
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
            }]),
            result,
        ];
        assert_eq!(shrink_to_newest(&mut only_pair, 0), 0);
        assert_eq!(only_pair.len(), 2, "an unshrinkable request is untouched");
    }
}
