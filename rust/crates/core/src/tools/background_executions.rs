//! Session-scoped registry for detached Agent, Program, and Workflow executions.
//!
//! All three producers run on their own cancellation token and reinject their
//! result into the parent's inbox. The registry keeps their shared lifecycle and
//! concurrency cap while retaining the resource kind needed by `stop_agent`,
//! `stop_program`, and `stop_workflow`. `wait_for_activity` observes this registry
//! plus background shells and the inbox without draining any result.
//!
//! [`crate::tools::BackgroundShells`] remains separate: a shell owns an output
//! file and reinjects only a terminal pointer, not a result body.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;

use super::ToolCtx;
use super::args;
use super::contract;
use crate::execution_provenance::DeliveryRoute;
use crate::execution_provenance::ExecutionKind as ProvenanceExecutionKind;
use crate::execution_provenance::ExecutionProvenanceReceipt;
use crate::execution_provenance::ExecutionRegistration;
use crate::execution_provenance::TerminalOwner;

/// How many background executions may run at once. A loose cap to catch runaway
/// fan-out. The parent collects results at step boundaries and may observe activity
/// through `wait_for_activity`, so this bounds concurrency, not total work.
const MAX_BACKGROUND_EXECUTIONS: usize = 8;

const DEFAULT_WAIT_MS: u64 = 30_000;
const MIN_WAIT_MS: u64 = 10_000;
const MAX_WAIT_MS: u64 = 3_600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExecutionKind {
    Agent,
    Program,
    Workflow,
}

impl ExecutionKind {
    fn from_receipt(receipt: &ExecutionProvenanceReceipt) -> Result<Self, String> {
        match receipt.execution().kind() {
            ProvenanceExecutionKind::Agent => Ok(Self::Agent),
            ProvenanceExecutionKind::Program => Ok(Self::Program),
            ProvenanceExecutionKind::Workflow => Ok(Self::Workflow),
            ProvenanceExecutionKind::Shell => {
                Err("background shells belong to BackgroundShells".into())
            }
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Program => "program",
            Self::Workflow => "workflow",
        }
    }

    fn stop_tool(self) -> &'static str {
        match self {
            Self::Agent => "stop_agent",
            Self::Program => "stop_program",
            Self::Workflow => "stop_workflow",
        }
    }

    fn id_arg(self) -> &'static str {
        match self {
            Self::Agent => "agent_id",
            Self::Program => "program_id",
            Self::Workflow => "workflow_id",
        }
    }
}

fn kind_from_id(id: &str) -> Option<ExecutionKind> {
    match id {
        id if id.starts_with("agent-") => Some(ExecutionKind::Agent),
        id if id.starts_with("program-") => Some(ExecutionKind::Program),
        id if id.starts_with("workflow-") => Some(ExecutionKind::Workflow),
        _ => None,
    }
}

pub(super) fn execution_stop_hint(id: &str) -> Option<String> {
    kind_from_id(id).map(|kind| {
        format!(
            "{id} is a {} id; use {} {{{}: \"{id}\"}} instead",
            kind.noun(),
            kind.stop_tool(),
            kind.id_arg()
        )
    })
}

#[cfg(test)]
fn test_background_receipt(
    kind: ExecutionKind,
    id: &str,
) -> Result<Arc<ExecutionProvenanceReceipt>, String> {
    use crate::config::EffectiveWorkspace;
    use crate::execution_provenance::AdmissionAuthority;
    use crate::execution_provenance::AdmissionOrigin;
    use crate::execution_provenance::AgentExecutionId;
    use crate::execution_provenance::DurableExecutionId;
    use crate::execution_provenance::MailboxRoute;
    use crate::execution_provenance::ProgramExecutionId;
    use crate::execution_provenance::ProgramRunId;
    use crate::execution_provenance::ResolvedExecutionAdmission;
    use crate::execution_provenance::TerminalRoute;
    use crate::execution_provenance::TransientExecutionId;
    use crate::execution_provenance::WorkflowExecutionId;
    use crate::execution_provenance::WorkflowRunId;
    use crate::execution_provenance::WorkspaceDisposition;
    use crate::execution_provenance::WorkspaceProvenance;
    use kloop_protocol::LocalAgentId;
    use kloop_protocol::LocalContextId;

    let context_id = LocalContextId::new("local-context-1").unwrap();
    let (execution, durable, mailbox, origin) = match kind {
        ExecutionKind::Agent => (
            TransientExecutionId::Agent(
                AgentExecutionId::parse(id).map_err(|error| format!("{error:#}"))?,
            ),
            None,
            MailboxRoute::Agent {
                context_id: context_id.clone(),
                parent: LocalAgentId::Main,
                child: id.parse()?,
            },
            AdmissionOrigin::RunAgent,
        ),
        ExecutionKind::Program => (
            TransientExecutionId::Program(
                ProgramExecutionId::parse(id).map_err(|error| format!("{error:#}"))?,
            ),
            Some(DurableExecutionId::Program(
                ProgramRunId::parse("run-1-1").unwrap(),
            )),
            MailboxRoute::NotMailboxPeer,
            AdmissionOrigin::Program,
        ),
        ExecutionKind::Workflow => (
            TransientExecutionId::Workflow(
                WorkflowExecutionId::parse(id).map_err(|error| format!("{error:#}"))?,
            ),
            Some(DurableExecutionId::Workflow(
                WorkflowRunId::parse("wf_1-1").unwrap(),
            )),
            MailboxRoute::NotMailboxPeer,
            AdmissionOrigin::Workflow,
        ),
    };
    let workspace = EffectiveWorkspace {
        identity: crate::project::WorkspaceIdentity::ephemeral(std::env::temp_dir()),
        workspace_epoch: 0,
        cwd: std::env::temp_dir(),
        permissions: Arc::new(crate::permissions::Permissions::allow_all()),
        file_state: Arc::default(),
        sandbox: None,
        system: String::new(),
        branch: None,
    };
    ExecutionProvenanceReceipt::mint(ResolvedExecutionAdmission {
        session_id: "",
        parent: None,
        execution,
        durable,
        mailbox,
        authority: AdmissionAuthority::new(context_id, LocalAgentId::Main, 0),
        parent_rollout_id: None,
        workspace: WorkspaceProvenance::capture(&workspace, WorkspaceDisposition::Base),
        origin,
        terminal: TerminalRoute::new(
            TerminalOwner::BackgroundExecutions,
            DeliveryRoute::ParentInboxBody,
        ),
    })
    .map_err(|error| format!("{error:#}"))
}

/// Terminal state of a background execution. `MaxRounds` only arises for a
/// sub-agent; the rest are shared by all three producers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionStatus {
    Running,
    Completed,
    Failed,
    MaxRounds,
    Aborted,
}

fn status_text(status: ExecutionStatus) -> &'static str {
    match status {
        ExecutionStatus::Running => "running",
        ExecutionStatus::Completed => "completed",
        ExecutionStatus::Failed => "failed",
        ExecutionStatus::MaxRounds => "stopped at round limit",
        ExecutionStatus::Aborted => "stopped",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecutionState {
    Running,
    CancelRequested,
    Finishing(ExecutionStatus),
    Terminal(ExecutionStatus),
}

impl ExecutionState {
    fn is_active(self) -> bool {
        !matches!(self, Self::Terminal(_))
    }

    #[cfg(test)]
    fn report_status(self) -> ExecutionStatus {
        match self {
            Self::Running => ExecutionStatus::Running,
            Self::CancelRequested => ExecutionStatus::Aborted,
            Self::Finishing(status) | Self::Terminal(status) => status,
        }
    }
}

pub(super) type BackgroundExecutionRegistration = ExecutionRegistration;

struct Entry {
    kind: ExecutionKind,
    receipt: Arc<ExecutionProvenanceReceipt>,
    /// First line of the prompt/source, for reporting what is outstanding.
    description: String,
    state: ExecutionState,
    /// The execution's OWN cancel token — independent of any turn's cancel, so a
    /// finished parent turn never kills still-running background work.
    cancel: CancellationToken,
    /// The worker, not its supervisor. Explicit session shutdown first requests
    /// cooperative cancellation, then aborts this handle at its deadline; the
    /// supervisor observes the JoinError and still publishes one terminal state.
    abort: Option<AbortHandle>,
}

#[derive(Default)]
struct Registry {
    closed: bool,
    executions: HashMap<String, Entry>,
}

/// Session-scoped registry of background agent, program, and Workflow executions.
/// Normal shutdown is explicit because detached workers themselves hold an `Arc`
/// to this registry; last-Arc `Drop` is only a fallback.
pub struct BackgroundExecutions {
    state: Mutex<Registry>,
    activity: watch::Sender<u64>,
}

impl Default for BackgroundExecutions {
    fn default() -> Self {
        let (activity, _) = watch::channel(0);
        Self {
            state: Mutex::new(Registry::default()),
            activity,
        }
    }
}

impl BackgroundExecutions {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Reserve a slot for a newly admitted execution. Its typed receipt is the
    /// canonical identity retained through stop and terminal publication.
    pub(super) fn register_receipt(
        &self,
        receipt: Arc<ExecutionProvenanceReceipt>,
        description: &str,
        cancel: CancellationToken,
    ) -> Result<BackgroundExecutionRegistration, String> {
        let kind = ExecutionKind::from_receipt(&receipt)?;
        if receipt.terminal().owner() != TerminalOwner::BackgroundExecutions
            || receipt.terminal().delivery() != DeliveryRoute::ParentInboxBody
        {
            return Err("background execution receipt has the wrong terminal route".into());
        }
        let id = receipt.execution().as_str();
        let mut registry = self.state.lock().unwrap();
        if registry.closed {
            return Err("the session is closing; no new background executions may start".into());
        }
        if registry.executions.contains_key(id) {
            return Err(format!(
                "background execution id {id} is already registered"
            ));
        }
        let running = registry
            .executions
            .values()
            .filter(|entry| entry.state.is_active())
            .count();
        if running >= MAX_BACKGROUND_EXECUTIONS {
            return Err(format!(
                "too many background executions already running ({running}); wait for some to \
                 finish (use wait_for_activity) before dispatching more"
            ));
        }
        registry.executions.insert(
            id.into(),
            Entry {
                kind,
                receipt: Arc::clone(&receipt),
                description: description.into(),
                state: ExecutionState::Running,
                cancel,
                abort: None,
            },
        );
        Ok(ExecutionRegistration::new(receipt))
    }

    #[cfg(test)]
    pub(super) fn register(
        &self,
        kind: ExecutionKind,
        id: &str,
        description: &str,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        self.register_receipt(test_background_receipt(kind, id)?, description, cancel)
            .map(|_| ())
    }

    #[cfg(test)]
    fn test_registration(&self, id: &str) -> Option<BackgroundExecutionRegistration> {
        let registry = self.state.lock().unwrap();
        let entry = registry.executions.get(id)?;
        Some(ExecutionRegistration::new(Arc::clone(&entry.receipt)))
    }

    #[cfg(test)]
    pub(super) fn attach_abort(&self, id: &str, abort: AbortHandle) {
        let Some(registration) = self.test_registration(id) else {
            abort.abort();
            return;
        };
        self.attach_abort_registration(&registration, abort);
    }

    #[cfg(test)]
    pub(super) fn finish(
        &self,
        id: &str,
        observed: ExecutionStatus,
        publish: impl FnOnce(ExecutionStatus, bool),
    ) -> Option<ExecutionStatus> {
        let registration = self.test_registration(id)?;
        self.finish_registration(&registration, observed, |_, status, deliver| {
            publish(status, deliver);
        })
    }

    /// Attach the worker after spawning it. Shutdown can race this step: an execution
    /// already marked for cancellation is aborted immediately instead of becoming
    /// an untracked detached worker.
    pub(super) fn attach_abort_registration(
        &self,
        registration: &BackgroundExecutionRegistration,
        abort: AbortHandle,
    ) {
        let id = registration.id();
        let abort_now = {
            let mut registry = self.state.lock().unwrap();
            let closed = registry.closed;
            match registry.executions.get_mut(id) {
                Some(entry)
                    if registration.shares_receipt(&entry.receipt)
                        && entry.state == ExecutionState::Running
                        && !closed =>
                {
                    entry.abort = Some(abort);
                    return;
                }
                Some(entry)
                    if registration.shares_receipt(&entry.receipt) && entry.state.is_active() =>
                {
                    entry.abort = Some(abort.clone());
                    true
                }
                _ => true,
            }
        };
        if abort_now {
            abort.abort();
        }
    }

    /// Atomically arbitrate natural completion against cancellation and publish
    /// the corresponding inbox activity while the registry remains in an active
    /// `Finishing` state. A waiter awakened by `publish` cannot observe zero
    /// running executions before the delivery exists. Returns the terminal state only
    /// for the caller that won the one-shot transition.
    #[cfg(test)]
    pub(super) fn finish_registration(
        &self,
        registration: &BackgroundExecutionRegistration,
        observed: ExecutionStatus,
        publish: impl FnOnce(&ExecutionProvenanceReceipt, ExecutionStatus, bool),
    ) -> Option<ExecutionStatus> {
        let (terminal, deliver, receipt) = self.reserve_finish(registration, observed)?;
        publish(&receipt, terminal, deliver);
        self.complete_finish(registration, terminal);
        Some(terminal)
    }

    /// Claim the terminal arbitration under the registry lock before any
    /// caller-side publication work. A stop requested before this point wins
    /// (Aborted, no delivery); one requested afterwards observes a finishing
    /// execution instead of racing its file or result publication.
    fn reserve_finish(
        &self,
        registration: &BackgroundExecutionRegistration,
        observed: ExecutionStatus,
    ) -> Option<(ExecutionStatus, bool, Arc<ExecutionProvenanceReceipt>)> {
        debug_assert!(observed != ExecutionStatus::Running);
        let id = registration.id();
        let mut registry = self.state.lock().unwrap();
        let entry = registry.executions.get_mut(id)?;
        if !registration.shares_receipt(&entry.receipt) {
            return None;
        }
        let (terminal, deliver) = match entry.state {
            ExecutionState::Running => (observed, true),
            ExecutionState::CancelRequested => (ExecutionStatus::Aborted, false),
            ExecutionState::Finishing(_) | ExecutionState::Terminal(_) => return None,
        };
        entry.state = ExecutionState::Finishing(terminal);
        Some((terminal, deliver, Arc::clone(&entry.receipt)))
    }

    fn complete_finish(
        &self,
        registration: &BackgroundExecutionRegistration,
        terminal: ExecutionStatus,
    ) {
        let id = registration.id();
        {
            let mut registry = self.state.lock().unwrap();
            let entry = registry
                .executions
                .get_mut(id)
                .expect("finishing background execution disappeared");
            debug_assert!(registration.shares_receipt(&entry.receipt));
            debug_assert_eq!(entry.state, ExecutionState::Finishing(terminal));
            entry.state = ExecutionState::Terminal(terminal);
        }
        let next = (*self.activity.borrow()).wrapping_add(1);
        self.activity.send_replace(next);
    }

    /// Finish one background execution and publish both sides of the terminal
    /// state: the inbox delivery (or a bare activity wake-up when there is no
    /// body) and the lifecycle row. `prepare` runs after the registry has
    /// claimed the terminal decision and may adjust the final status (for
    /// example a result-file write failure), returning the payload path and
    /// inbox item that belong to that same decision.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_and_deliver(
        &self,
        registration: &BackgroundExecutionRegistration,
        observed: ExecutionStatus,
        ui: &Arc<dyn crate::agent::Ui>,
        id: &str,
        run_id: Option<&str>,
        kind: crate::event::BackgroundTaskKind,
        description: &str,
        detail: impl FnOnce(ExecutionStatus) -> Option<String>,
        prepare: impl FnOnce(
            ExecutionStatus,
            bool,
        ) -> (
            ExecutionStatus,
            Option<String>,
            Option<crate::inbox::InboxItem>,
        ),
        inbox: &crate::inbox::Inbox,
    ) -> Option<ExecutionStatus> {
        let (initial, deliver, receipt) = self.reserve_finish(registration, observed)?;
        debug_assert_eq!(receipt.execution().as_str(), id);
        debug_assert!(deliver || initial == ExecutionStatus::Aborted);
        let (terminal, output_path, item) = prepare(initial, deliver);
        debug_assert!(deliver || terminal == ExecutionStatus::Aborted);
        if terminal != initial {
            let mut registry = self.state.lock().unwrap();
            let entry = registry
                .executions
                .get_mut(id)
                .expect("finishing background execution disappeared");
            debug_assert!(registration.shares_receipt(&entry.receipt));
            debug_assert_eq!(entry.state, ExecutionState::Finishing(initial));
            entry.state = ExecutionState::Finishing(terminal);
        }
        match item {
            Some(item) => inbox.push(item),
            None => inbox.notify_activity(),
        }
        self.complete_finish(registration, terminal);
        super::background_registry::emit(
            ui,
            id,
            run_id,
            kind,
            description,
            terminal,
            output_path,
            detail(terminal),
        );
        Some(terminal)
    }

    /// Outstanding executions in one lock: every active one, and how many of
    /// those already finished and are only waiting for delivery. A waiter must
    /// not read zero before the delivery exists, so both live in the same read.
    pub(crate) fn active_count(&self) -> super::background_registry::ActiveCount {
        let registry = self.state.lock().unwrap();
        registry
            .executions
            .values()
            .fold(Default::default(), |count, entry| {
                super::background_registry::ActiveCount {
                    active: count.active + usize::from(entry.state.is_active()),
                    delivering: count.delivering
                        + usize::from(matches!(entry.state, ExecutionState::Finishing(_))),
                }
            })
    }

    /// Executions whose end will still push a result into the inbox and so wake
    /// the session. One that was asked to stop ends without delivering anything,
    /// and whoever waited for it would wait forever.
    pub(crate) fn will_deliver(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .executions
            .values()
            .any(|entry| match entry.state {
                ExecutionState::Running => true,
                ExecutionState::Finishing(status) => status != ExecutionStatus::Aborted,
                ExecutionState::CancelRequested | ExecutionState::Terminal(_) => false,
            })
    }

    pub fn running_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .executions
            .values()
            .filter(|entry| entry.state.is_active())
            .count()
    }

    #[cfg(test)]
    fn status(&self, id: &str) -> Option<ExecutionStatus> {
        self.state
            .lock()
            .unwrap()
            .executions
            .get(id)
            .map(|entry| entry.state.report_status())
    }

    /// Linearize a resource-specific stop against natural completion. A known ID
    /// from another resource points the caller at that resource's stop tool.
    fn request_stop(&self, expected: ExecutionKind, id: &str) -> Result<String, String> {
        if let Some(actual) = kind_from_id(id) {
            if actual != expected {
                return Err(execution_stop_hint(id).expect("typed execution id has a stop hint"));
            }
        } else if id.starts_with("bg-") {
            return Err(format!(
                "{id} is a bash id; use stop_bash {{bash_id: \"{id}\"}} instead"
            ));
        } else if id.starts_with("run-") {
            return Err(format!(
                "{id} is a durable Program resume id; stop_program requires the program-* execution id returned by run_program"
            ));
        } else if id.starts_with("wf_") {
            return Err(format!(
                "{id} is a durable workflow run id; stop_workflow requires the workflow-* execution id returned by workflow"
            ));
        }

        let (description, cancel) = {
            let mut registry = self.state.lock().unwrap();
            let Some(entry) = registry.executions.get_mut(id) else {
                return Err(format!(
                    "no running background {} with id {id}",
                    expected.noun()
                ));
            };
            if entry.kind != expected {
                return Err(format!(
                    "{id} belongs to a {}; use {} instead",
                    entry.kind.noun(),
                    entry.kind.stop_tool()
                ));
            }
            match entry.state {
                ExecutionState::Running => {
                    entry.state = ExecutionState::CancelRequested;
                    (entry.description.clone(), entry.cancel.clone())
                }
                ExecutionState::CancelRequested => {
                    return Err(format!("stop already requested for {id}"));
                }
                ExecutionState::Finishing(_) => {
                    return Err(format!("{id} is finishing and can no longer be stopped"));
                }
                ExecutionState::Terminal(status) => {
                    return Err(format!(
                        "{id} is not running (status: {})",
                        status_text(status)
                    ));
                }
            }
        };
        cancel.cancel();
        Ok(description)
    }

    /// Close the registry, cooperatively stop every active worker, and wait for
    /// their supervisors to publish terminal states. At the deadline abort the
    /// workers; supervisors still run and finish the lifecycle.
    pub(crate) async fn shutdown(&self, timeout: Duration) -> usize {
        super::background_registry::shutdown(
            &self.activity,
            timeout,
            || {
                let cancels = {
                    let mut registry = self.state.lock().unwrap();
                    registry.closed = true;
                    registry
                        .executions
                        .values_mut()
                        .filter_map(|entry| match entry.state {
                            ExecutionState::Running => {
                                entry.state = ExecutionState::CancelRequested;
                                Some(entry.cancel.clone())
                            }
                            ExecutionState::CancelRequested
                            | ExecutionState::Finishing(_)
                            | ExecutionState::Terminal(_) => None,
                        })
                        .collect::<Vec<_>>()
                };
                for cancel in cancels {
                    cancel.cancel();
                }
            },
            || {
                let aborts: Vec<AbortHandle> = self
                    .state
                    .lock()
                    .unwrap()
                    .executions
                    .values()
                    .filter(|entry| entry.state.is_active())
                    .filter_map(|entry| entry.abort.clone())
                    .collect();
                for abort in aborts {
                    abort.abort();
                }
            },
            || self.running_count(),
        )
        .await
    }
}

impl Drop for BackgroundExecutions {
    /// Synchronous fallback for runtimes that cannot call explicit shutdown.
    /// Normal session teardown uses [`BackgroundExecutions::shutdown`] because live
    /// detached workers retain this registry and can postpone last-Arc `Drop`.
    fn drop(&mut self) {
        for entry in self.state.lock().unwrap().executions.values() {
            if entry.state.is_active() {
                entry.cancel.cancel();
                if let Some(abort) = &entry.abort {
                    abort.abort();
                }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitForActivityInput {
    #[serde(default)]
    timeout_ms: Option<u64>,
}

#[cfg(test)]
pub(super) fn contract_parse(input: &Value) -> Result<()> {
    serde_json::from_value::<WaitForActivityInput>(input.clone())
        .map(|_| ())
        .map_err(Into::into)
}

/// Block until a background execution finishes, a shell reaches terminal state,
/// new inbox input arrives, or the deadline passes. This deliberately does NOT
/// drain: results are delivered at the next round boundary.
pub(super) async fn wait_for_activity_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    let parsed: WaitForActivityInput =
        serde_json::from_value(input.clone()).context("wait_for_activity: invalid input")?;
    let timeout_ms = parsed
        .timeout_ms
        .unwrap_or(DEFAULT_WAIT_MS)
        .clamp(MIN_WAIT_MS, MAX_WAIT_MS);
    let inbox = &ctx.cfg.inbox;
    // Subscribe before checking all sources. Every producer publishes terminal
    // delivery through the inbox, so a completion racing these checks advances
    // this receiver instead of becoming a lost wakeup.
    let mut activity = inbox.subscribe_activity();

    let work = ActiveWork::read(ctx);
    if work.executions == 0 && work.shells == 0 && inbox.is_empty() {
        return Ok(
            "No background activity is running and nothing is pending. Start work with \
             run_agent {\"background\": true}, run_program {\"background\": true}, \
             workflow, or bash {\"background\": true}; otherwise continue."
                .into(),
        );
    }
    if !inbox.is_empty() {
        return Ok(status_report(
            "Background activity is ready and will be delivered on the next step.",
            &work,
        ));
    }
    tokio::select! {
        _ = activity.changed() => Ok(status_report(
            "Background work finished or new input arrived. No result was consumed; pending results will be delivered automatically on the next step.",
            &ActiveWork::read(ctx),
        )),
        _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => Ok(status_report(
            &format!("Timed out after {}s with no activity. This is not a background failure and consumed no result; pending results will still be delivered automatically. Do not call wait_for_activity again as a polling loop.", timeout_ms / 1000),
            &ActiveWork::read(ctx),
        )),
        _ = ctx.cancel.cancelled() => Ok("Wait interrupted.".into()),
    }
}

/// What `wait_for_activity` counts as outstanding. Both registries keep a
/// finished-but-undelivered item in their running count on purpose — a waiter
/// must not read zero before the delivery exists — so the report keeps those
/// apart instead of calling work that already finished "still running".
struct ActiveWork {
    executions: usize,
    shells: usize,
    delivering: usize,
}

impl ActiveWork {
    /// Both halves of each registry come from one lock there, so `delivering`
    /// never exceeds `total` here — the counts move together.
    fn read(ctx: &ToolCtx) -> Self {
        let executions = &ctx.cfg.background_executions;
        let shells = &ctx.cfg.background_shells;
        let executions = executions.active_count();
        let shells = shells.active_count();
        Self {
            executions: executions.active,
            shells: shells.active,
            delivering: executions.delivering + shells.delivering,
        }
    }

    fn total(&self) -> usize {
        self.executions + self.shells
    }
}

fn status_report(head: &str, work: &ActiveWork) -> String {
    let total = work.total();
    if total == 0 {
        return format!("{head} No background work is still running.");
    }
    debug_assert!(
        work.delivering <= total,
        "delivering cannot exceed the active work it belongs to"
    );
    let running = total - work.delivering;
    let mut state = match running {
        0 => "No background work is still running".to_string(),
        1 => "1 background item is still running".to_string(),
        _ => format!("{running} background items are still running"),
    };
    match work.delivering {
        0 => {}
        1 => state.push_str("; 1 item already finished and its result is being delivered"),
        n => state.push_str(&format!(
            "; {n} items already finished and their results are being delivered"
        )),
    }
    format!(
        "{head} {state} ({} agent/program/workflow, {} shell).",
        work.executions, work.shells
    )
}

async fn stop_tool(
    input: &Value,
    ctx: &ToolCtx,
    kind: ExecutionKind,
    tool: &str,
) -> Result<String> {
    contract::strict(input, tool)?;
    let id = args::required_str(input, kind.id_arg(), tool)?;
    match ctx.cfg.background_executions.request_stop(kind, id) {
        Ok(description) => Ok(format!(
            "Stopping background {} {id} ({description}). It will not report a result.",
            kind.noun()
        )),
        Err(error) => bail!(error),
    }
}

pub(super) async fn stop_agent_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    stop_tool(input, ctx, ExecutionKind::Agent, "stop_agent").await
}

pub(super) async fn stop_program_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    stop_tool(input, ctx, ExecutionKind::Program, "stop_program").await
}

pub(super) async fn stop_workflow_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    stop_tool(input, ctx, ExecutionKind::Workflow, "stop_workflow").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::InboxItem;
    use crate::tools::testutil::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    /// A timed-out wait must not call work that already finished "still
    /// running": the model reads that as a reason to wait again.
    #[test]
    fn the_wait_report_names_finished_delivery_separately_from_running_work() {
        assert_eq!(
            status_report(
                "Waiting.",
                &ActiveWork {
                    executions: 1,
                    shells: 0,
                    delivering: 1,
                }
            ),
            "Waiting. No background work is still running; 1 item already finished and its \
             result is being delivered (1 agent/program/workflow, 0 shell)."
        );
        assert_eq!(
            status_report(
                "Waiting.",
                &ActiveWork {
                    executions: 3,
                    shells: 1,
                    delivering: 2,
                }
            ),
            "Waiting. 2 background items are still running; 2 items already finished and \
             their results are being delivered (3 agent/program/workflow, 1 shell)."
        );
        assert_eq!(
            status_report(
                "Waiting.",
                &ActiveWork {
                    executions: 0,
                    shells: 1,
                    delivering: 0,
                }
            ),
            "Waiting. 1 background item is still running (0 agent/program/workflow, 1 shell)."
        );
    }

    #[tokio::test]
    async fn wait_returns_immediately_when_nothing_is_running() {
        let ctx = test_ctx(0, "wait-idle");
        let (out, is_error) = run_tool("wait_for_activity", json!({}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("No background activity is running"), "{out}");
    }

    #[tokio::test]
    async fn wait_reports_pending_without_draining() {
        let ctx = test_ctx(0, "wait-pending");
        ctx.cfg.inbox.push(InboxItem::SubAgentResult {
            label: "agent-1".into(),
            summary: "done".into(),
        });
        let (out, is_error) = run_tool("wait_for_activity", json!({}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("ready and will be delivered"), "{out}");
        assert!(!ctx.cfg.inbox.is_empty(), "wait must not drain the inbox");
    }

    #[tokio::test(start_paused = true)]
    async fn wait_timeout_is_non_terminal_and_consumes_nothing() {
        let ctx = test_ctx(0, "wait-timeout");
        ctx.cfg
            .background_executions
            .register(
                ExecutionKind::Agent,
                "agent-99",
                "still running",
                CancellationToken::new(),
            )
            .unwrap();

        let (output, is_error) = run_tool(
            "wait_for_activity",
            json!({"timeout_ms": MIN_WAIT_MS}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{output}");
        assert!(output.contains("not a background failure"), "{output}");
        assert!(output.contains("consumed no result"), "{output}");
        assert!(
            output.contains("Do not call wait_for_activity again"),
            "{output}"
        );
        assert_eq!(ctx.cfg.background_executions.running_count(), 1);
        assert!(ctx.cfg.inbox.is_empty());
    }

    /// The two root-only background controls the door's old five-name list did
    /// not cover, and why each one mattered. The registry is ONE Arc for the
    /// whole session — a child Config keeps its parent's — so a sub-agent that
    /// reached `request_stop` could cancel work it does not own: the id is all
    /// the tool checks. `wait_for_activity` counts that same shared registry
    /// but sleeps on the inbox a child gets a private copy of, so it could only
    /// ever run out the clock — up to the hour the model itself is free to ask
    /// for.
    #[tokio::test(start_paused = true)]
    async fn a_child_cannot_stop_or_wait_on_the_session_wide_background_registry() {
        let root = test_ctx(0, "child-background-controls");
        let cancel = CancellationToken::new();
        root.cfg
            .background_executions
            .register(
                ExecutionKind::Agent,
                "agent-99",
                "root's work",
                cancel.clone(),
            )
            .unwrap();
        let child = ToolCtx {
            depth: 1,
            ..root.clone()
        };

        let (stopped, is_error) =
            run_tool("stop_agent", json!({"agent_id": "agent-99"}), &child).await;
        assert!(is_error, "{stopped}");
        assert_eq!(
            stopped,
            "tool 'stop_agent' is only available to the root agent"
        );
        assert!(!cancel.is_cancelled(), "a child cancelled the root's work");

        let (waited, is_error) = run_tool("wait_for_activity", json!({}), &child).await;
        assert!(is_error, "{waited}");
        assert_eq!(
            waited,
            "tool 'wait_for_activity' is only available to the root agent"
        );

        // The same call from the root does reach the registry, so what stopped
        // the child was the door — not a registry it could not have seen.
        let (stopped, is_error) =
            run_tool("stop_agent", json!({"agent_id": "agent-99"}), &root).await;
        assert!(!is_error, "{stopped}");
        assert!(cancel.is_cancelled(), "{stopped}");
    }

    #[tokio::test]
    async fn wait_rejects_resource_ids_and_wrong_timeout_types() {
        let ctx = test_ctx(0, "wait-strict-input");
        let (with_id, id_error) =
            run_tool("wait_for_activity", json!({"agent_id": "agent-1"}), &ctx).await;
        assert!(id_error);
        assert!(with_id.contains("unknown field `agent_id`"), "{with_id}");

        let (wrong_timeout, timeout_error) =
            run_tool("wait_for_activity", json!({"timeout_ms": "30000"}), &ctx).await;
        assert!(timeout_error);
        assert!(wrong_timeout.contains("invalid type"), "{wrong_timeout}");
    }

    #[tokio::test]
    async fn stop_inputs_reject_unknown_fields() {
        let ctx = test_ctx(0, "stop-strict-input");
        for (tool, input, field) in [
            (
                "stop_agent",
                json!({"agent_id": "agent-1", "program_id": "program-1"}),
                "program_id",
            ),
            (
                "stop_program",
                json!({"program_id": "program-1", "agent_id": "agent-1"}),
                "agent_id",
            ),
            (
                "stop_workflow",
                json!({"workflow_id": "workflow-1", "program_id": "program-1"}),
                "program_id",
            ),
        ] {
            let (output, is_error) = run_tool(tool, input, &ctx).await;
            assert!(is_error, "{tool}: {output}");
            assert!(
                output.contains(&format!("unknown field `{field}`")),
                "{output}"
            );
        }
    }

    #[tokio::test]
    async fn wait_observes_a_background_shell_without_draining_its_result() {
        let ctx = test_ctx(0, "wait-shell");
        let (launched, launch_error) = run_tool(
            "bash",
            json!({"command": "sleep 0.2; printf shell-done", "background": true}),
            &ctx,
        )
        .await;
        assert!(!launch_error, "{launched}");
        let (waited, wait_error) =
            run_tool("wait_for_activity", json!({"timeout_ms": 10_000}), &ctx).await;
        assert!(!wait_error, "{waited}");
        assert!(!waited.contains("No background activity"), "{waited}");
        assert!(
            !ctx.cfg.inbox.is_empty(),
            "wait must not drain shell completion"
        );
    }

    #[test]
    fn resource_kind_controls_registration_and_matching_stop() {
        let registry = BackgroundExecutions::default();
        let mismatch = registry
            .register(
                ExecutionKind::Program,
                "agent-1",
                "wrong prefix",
                CancellationToken::new(),
            )
            .unwrap_err();
        assert!(mismatch.contains("Program execution id has the wrong shape"));

        for (kind, id, description) in [
            (ExecutionKind::Agent, "agent-1", "agent"),
            (ExecutionKind::Program, "program-1", "program"),
            (ExecutionKind::Workflow, "workflow-1", "workflow"),
        ] {
            let cancel = CancellationToken::new();
            registry
                .register(kind, id, description, cancel.clone())
                .unwrap();
            assert_eq!(registry.request_stop(kind, id).unwrap(), description);
            assert!(
                cancel.is_cancelled(),
                "{kind:?} cancellation was not signalled"
            );
        }
    }

    #[tokio::test]
    async fn typed_stop_rejects_every_other_resource_id_with_a_directed_hint() {
        let ctx = test_ctx(0, "typed-stop-boundaries");
        let cases = [
            (
                "stop_agent",
                json!({"agent_id": "program-1"}),
                "use stop_program {program_id: \"program-1\"}",
            ),
            (
                "stop_agent",
                json!({"agent_id": "workflow-1"}),
                "use stop_workflow {workflow_id: \"workflow-1\"}",
            ),
            (
                "stop_agent",
                json!({"agent_id": "bg-1"}),
                "use stop_bash {bash_id: \"bg-1\"}",
            ),
            (
                "stop_program",
                json!({"program_id": "agent-1"}),
                "use stop_agent {agent_id: \"agent-1\"}",
            ),
            (
                "stop_program",
                json!({"program_id": "workflow-1"}),
                "use stop_workflow {workflow_id: \"workflow-1\"}",
            ),
            (
                "stop_program",
                json!({"program_id": "bg-1"}),
                "use stop_bash {bash_id: \"bg-1\"}",
            ),
            (
                "stop_workflow",
                json!({"workflow_id": "agent-1"}),
                "use stop_agent {agent_id: \"agent-1\"}",
            ),
            (
                "stop_workflow",
                json!({"workflow_id": "program-1"}),
                "use stop_program {program_id: \"program-1\"}",
            ),
            (
                "stop_workflow",
                json!({"workflow_id": "bg-1"}),
                "use stop_bash {bash_id: \"bg-1\"}",
            ),
        ];
        for (tool, input, hint) in cases {
            let (output, is_error) = run_tool(tool, input, &ctx).await;
            assert!(is_error, "{tool}: {output}");
            assert!(output.contains(hint), "{tool}: {output}");
        }

        for (tool, input) in [
            ("stop_agent", json!({"agent_id": "run-plan69"})),
            ("stop_program", json!({"program_id": "run-plan69"})),
            ("stop_workflow", json!({"workflow_id": "run-plan69"})),
        ] {
            let (durable, durable_error) = run_tool(tool, input, &ctx).await;
            assert!(durable_error, "{tool}: {durable}");
            assert!(durable.contains("durable Program resume id"), "{durable}");
            assert!(durable.contains("program-* execution id"), "{durable}");
        }

        for (tool, input) in [
            ("stop_agent", json!({"agent_id": "wf_plan66"})),
            ("stop_program", json!({"program_id": "wf_plan66"})),
            ("stop_workflow", json!({"workflow_id": "wf_plan66"})),
        ] {
            let (durable, durable_error) = run_tool(tool, input, &ctx).await;
            assert!(durable_error, "{tool}: {durable}");
            assert!(durable.contains("durable workflow run id"), "{durable}");
            assert!(durable.contains("workflow-* execution id"), "{durable}");
        }
    }

    #[test]
    fn register_enforces_the_concurrency_cap() {
        let registry = BackgroundExecutions::default();
        for i in 0..MAX_BACKGROUND_EXECUTIONS {
            registry
                .register(
                    ExecutionKind::Agent,
                    &format!("agent-{}", i + 1),
                    "t",
                    CancellationToken::new(),
                )
                .unwrap();
        }
        assert_eq!(registry.running_count(), MAX_BACKGROUND_EXECUTIONS);
        let error = registry
            .register(
                ExecutionKind::Agent,
                "agent-99",
                "t",
                CancellationToken::new(),
            )
            .unwrap_err();
        assert!(error.contains("too many background executions"), "{error}");
    }

    #[test]
    fn duplicate_registration_is_rejected() {
        let registry = BackgroundExecutions::default();
        registry
            .register(
                ExecutionKind::Agent,
                "agent-1",
                "first",
                CancellationToken::new(),
            )
            .unwrap();
        let error = registry
            .register(
                ExecutionKind::Agent,
                "agent-1",
                "second",
                CancellationToken::new(),
            )
            .unwrap_err();
        assert!(error.contains("already registered"), "{error}");
    }

    #[test]
    fn typed_registration_rejects_a_stale_receipt_handle() {
        let registry = BackgroundExecutions::default();
        let receipt = test_background_receipt(ExecutionKind::Agent, "agent-301").unwrap();
        let registration = registry
            .register_receipt(Arc::clone(&receipt), "typed", CancellationToken::new())
            .unwrap();
        let forged = ExecutionRegistration::new(
            test_background_receipt(ExecutionKind::Agent, "agent-301").unwrap(),
        );
        assert!(
            registry
                .finish_registration(&forged, ExecutionStatus::Completed, |_, _, _| {})
                .is_none()
        );
        assert_eq!(registry.status("agent-301"), Some(ExecutionStatus::Running));
        let published = AtomicUsize::new(0);
        assert_eq!(
            registry.finish_registration(
                &registration,
                ExecutionStatus::Completed,
                |registered, status, deliver| {
                    assert!(std::ptr::eq(registered, receipt.as_ref()));
                    assert_eq!(
                        registered.execution().kind(),
                        ProvenanceExecutionKind::Agent
                    );
                    assert_eq!(
                        registered.terminal().owner(),
                        TerminalOwner::BackgroundExecutions
                    );
                    assert_eq!(
                        registered.terminal().delivery(),
                        DeliveryRoute::ParentInboxBody
                    );
                    assert_eq!(status, ExecutionStatus::Completed);
                    assert!(deliver);
                    published.fetch_add(1, Ordering::SeqCst);
                },
            ),
            Some(ExecutionStatus::Completed)
        );
        assert_eq!(published.load(Ordering::SeqCst), 1);
    }

    /// A `/goal` waits only for work that will wake the session again.
    #[test]
    fn work_that_was_asked_to_stop_no_longer_promises_a_delivery() {
        let registry = BackgroundExecutions::default();
        let register = |id: &str| {
            registry
                .register(ExecutionKind::Agent, id, "t", CancellationToken::new())
                .unwrap()
        };
        assert!(!registry.will_deliver());
        register("agent-1");
        assert!(registry.will_deliver());
        registry.finish("agent-1", ExecutionStatus::Completed, |_, deliver| {
            assert!(deliver && registry.will_deliver());
        });
        assert!(!registry.will_deliver());

        register("agent-2");
        registry
            .request_stop(ExecutionKind::Agent, "agent-2")
            .unwrap();
        assert_eq!(registry.running_count(), 1, "still winding down");
        assert!(!registry.will_deliver());
        registry.finish("agent-2", ExecutionStatus::Completed, |_, deliver| {
            assert!(!deliver && !registry.will_deliver());
        });
    }

    #[test]
    fn finishing_frees_a_slot_once_delivery_exists() {
        let registry = BackgroundExecutions::default();
        for i in 0..MAX_BACKGROUND_EXECUTIONS {
            registry
                .register(
                    ExecutionKind::Agent,
                    &format!("agent-{}", i + 1),
                    "t",
                    CancellationToken::new(),
                )
                .unwrap();
        }
        let published = AtomicUsize::new(0);
        registry.finish("agent-1", ExecutionStatus::Completed, |status, deliver| {
            assert_eq!(status, ExecutionStatus::Completed);
            assert!(deliver);
            assert_eq!(
                registry.running_count(),
                MAX_BACKGROUND_EXECUTIONS,
                "Finishing must remain active until delivery exists"
            );
            assert_eq!(
                registry.active_count(),
                super::super::background_registry::ActiveCount {
                    active: MAX_BACKGROUND_EXECUTIONS,
                    delivering: 1,
                },
                "the one mid-delivery row is what the wait report calls delivering"
            );
            published.store(1, Ordering::SeqCst);
        });
        assert_eq!(published.load(Ordering::SeqCst), 1);
        assert_eq!(registry.running_count(), MAX_BACKGROUND_EXECUTIONS - 1);
        registry
            .register(
                ExecutionKind::Agent,
                "agent-99",
                "t",
                CancellationToken::new(),
            )
            .unwrap();
    }

    #[test]
    fn finish_prepare_observes_the_same_cancel_verdict_as_the_terminal_state() {
        let ctx = test_ctx(0, "finish-prepare-cancel");
        let registry = &ctx.cfg.background_executions;
        registry
            .register(
                ExecutionKind::Workflow,
                "workflow-1",
                "desc",
                CancellationToken::new(),
            )
            .unwrap();
        let registration = registry.test_registration("workflow-1").unwrap();
        registry
            .request_stop(ExecutionKind::Workflow, "workflow-1")
            .unwrap();
        let mut prepared = None;
        let terminal = registry
            .finish_and_deliver(
                &registration,
                ExecutionStatus::Completed,
                &ctx.ui,
                "workflow-1",
                None,
                crate::event::BackgroundTaskKind::Workflow,
                "desc",
                super::super::background_registry::status_detail,
                |actual, deliver| {
                    prepared = Some((actual, deliver));
                    (actual, None, None)
                },
                &ctx.cfg.inbox,
            )
            .unwrap();
        assert_eq!(prepared, Some((ExecutionStatus::Aborted, false)));
        assert_eq!(terminal, ExecutionStatus::Aborted);
    }

    #[test]
    fn stop_during_publication_does_not_report_a_provisional_success() {
        let ctx = test_ctx(0, "stop-during-publication");
        let registry = &ctx.cfg.background_executions;
        let id = "workflow-1";
        registry
            .register(
                ExecutionKind::Workflow,
                id,
                "desc",
                CancellationToken::new(),
            )
            .unwrap();
        let registration = registry.test_registration(id).unwrap();
        let terminal = registry.finish_and_deliver(
            &registration,
            ExecutionStatus::Completed,
            &ctx.ui,
            id,
            None,
            crate::event::BackgroundTaskKind::Workflow,
            "desc",
            super::super::background_registry::status_detail,
            |_, _| {
                assert_eq!(
                    registry.request_stop(ExecutionKind::Workflow, id),
                    Err(format!("{id} is finishing and can no longer be stopped")),
                );
                (ExecutionStatus::Failed, None, None)
            },
            &ctx.cfg.inbox,
        );
        assert_eq!(terminal, Some(ExecutionStatus::Failed));
        assert_eq!(registry.status(id), terminal);
    }

    #[test]
    fn stop_wins_the_terminal_race_and_suppresses_delivery() {
        let registry = BackgroundExecutions::default();
        let cancel = CancellationToken::new();
        registry
            .register(
                ExecutionKind::Agent,
                "agent-1",
                "build the thing",
                cancel.clone(),
            )
            .unwrap();
        let description = registry
            .request_stop(ExecutionKind::Agent, "agent-1")
            .unwrap();
        assert_eq!(description, "build the thing");
        assert!(cancel.is_cancelled());
        assert!(
            registry
                .request_stop(ExecutionKind::Agent, "agent-1")
                .unwrap_err()
                .contains("already requested")
        );

        let delivered = AtomicUsize::new(0);
        assert_eq!(
            registry.finish("agent-1", ExecutionStatus::Completed, |status, deliver| {
                assert_eq!(status, ExecutionStatus::Aborted);
                assert!(!deliver);
                delivered.fetch_add(usize::from(deliver), Ordering::SeqCst);
            }),
            Some(ExecutionStatus::Aborted)
        );
        assert_eq!(delivered.load(Ordering::SeqCst), 0);
        assert_eq!(registry.status("agent-1"), Some(ExecutionStatus::Aborted));
        assert_eq!(registry.running_count(), 0);
    }

    #[test]
    fn completion_wins_before_stop_and_finishes_only_once() {
        let registry = BackgroundExecutions::default();
        registry
            .register(
                ExecutionKind::Agent,
                "agent-1",
                "done",
                CancellationToken::new(),
            )
            .unwrap();
        let deliveries = AtomicUsize::new(0);
        assert_eq!(
            registry.finish("agent-1", ExecutionStatus::Completed, |_, deliver| {
                deliveries.fetch_add(usize::from(deliver), Ordering::SeqCst);
            }),
            Some(ExecutionStatus::Completed)
        );
        assert_eq!(
            registry.finish("agent-1", ExecutionStatus::Failed, |_, _| {
                deliveries.fetch_add(1, Ordering::SeqCst);
            }),
            None
        );
        assert_eq!(deliveries.load(Ordering::SeqCst), 1);
        assert!(
            registry
                .request_stop(ExecutionKind::Agent, "agent-1")
                .unwrap_err()
                .contains("completed")
        );
    }

    #[tokio::test]
    async fn explicit_shutdown_cancels_real_worker_topology() {
        let registry = BackgroundExecutions::new();
        let cancel = CancellationToken::new();
        registry
            .register(ExecutionKind::Agent, "agent-1", "t", cancel.clone())
            .unwrap();
        let worker = tokio::spawn({
            let cancel = cancel.clone();
            async move { cancel.cancelled().await }
        });
        registry.attach_abort("agent-1", worker.abort_handle());
        let supervisor = tokio::spawn({
            let registry = registry.clone();
            async move {
                let _ = worker.await;
                registry.finish("agent-1", ExecutionStatus::Aborted, |_, _| {});
            }
        });

        assert_eq!(registry.shutdown(Duration::from_secs(1)).await, 0);
        supervisor.await.unwrap();
        assert!(cancel.is_cancelled());
        assert_eq!(registry.status("agent-1"), Some(ExecutionStatus::Aborted));
    }

    #[test]
    fn drop_is_a_best_effort_fallback() {
        let cancel = CancellationToken::new();
        {
            let registry = BackgroundExecutions::default();
            registry
                .register(ExecutionKind::Agent, "agent-1", "t", cancel.clone())
                .unwrap();
        }
        assert!(cancel.is_cancelled());
    }
}
