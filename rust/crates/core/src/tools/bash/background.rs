//! 会话级后台 Bash 注册表、进程监控与输出、停止工具。
//! Native `background: true` returns immediately with an id and an output file
//! (stdout/stderr interleaved at the fd level — no reader tasks, no pipe
//! deadlock), `bash_output` blocks on completion by default, `stop_bash`
//! kills the whole owned process tree (Unix process group or Windows Job).
//! Interrupting a turn never touches
//! background shells; stop_bash, the size watchdog, and explicit session
//! shutdown reap them. State changes emit session-scoped background-task
//! events. cc's auto-backgrounding and model-visible Monitor tool are not ported.

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use serde_json::Value;
use tokio::sync::mpsc::Receiver;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::BashInput;
use super::FOREGROUND_REAP_TIMEOUT;
use super::shell_spec;
use crate::agent::Ui;
use crate::config::EffectiveWorkspace;
use crate::event::BackgroundTask;
use crate::event::BackgroundTaskKind;
use crate::event::BackgroundTaskStatus;
use crate::event::Event;
use crate::execution_provenance::AdmissionAuthority;
use crate::execution_provenance::AdmissionOrigin;
use crate::execution_provenance::BackgroundShellId;
use crate::execution_provenance::DeliveryRoute;
use crate::execution_provenance::ExecutionProvenanceReceipt;
use crate::execution_provenance::ExecutionRegistration;
use crate::execution_provenance::MailboxRoute;
use crate::execution_provenance::ResolvedExecutionAdmission;
use crate::execution_provenance::TerminalOwner;
use crate::execution_provenance::TerminalRoute;
use crate::execution_provenance::TransientExecutionId;
use crate::execution_provenance::WorkspaceProvenance;
use crate::inbox::Inbox;
use crate::inbox::InboxItem;
use crate::sandbox;
use crate::sandbox::SandboxPolicy;
use crate::shell_programs::ShellProgram;
use crate::tools::ToolCtx;
use crate::tools::args;
use crate::tools::contract;
use crate::tools::str_arg;
use kloop_process_spawn::ProcessStdio;
use kloop_process_spawn::ProcessTreeChild;
use kloop_process_spawn::ProcessTreeKiller;

/// Tail returned inline by bash_output; the rest stays in the output file
/// (cc's BASH_MAX_OUTPUT_DEFAULT is 30k chars).
const OUTPUT_TAIL_BYTES: u64 = 30_000;
/// Watchdog cap on the output file — a runaway `yes`-style command gets its
/// tree terminated instead of filling the disk (cc caps at 5GB; kloop is
/// stingier).
const OUTPUT_FILE_CAP: u64 = 1 << 30;
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(5);
/// Promoted output moves through a bounded channel; two slots hold the captured
/// prefixes and the rest bound how far a fast producer can run ahead of the
/// file writer.
const FORWARD_CHUNKS: usize = 16;
/// bash_output blocking defaults, straight from cc's TaskOutput.
const BLOCK_TIMEOUT_DEFAULT_MS: u64 = 30_000;
const BLOCK_TIMEOUT_MAX_MS: u64 = 600_000;
/// How long `stop_bash` waits for the monitor to confirm the kill before it
/// reports the truth — that the stop was requested but the shell is still
/// stopping — instead of claiming a state it has not observed.
const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

pub(in crate::tools) async fn bash_output_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    contract::strict(input, "bash_output")?;
    let id = str_arg(input, "bash_id", "bash_output")?;
    let block = args::bool_or(input, "block", true, "bash_output")?;
    let timeout_ms = args::integer_arg(input, "timeout_ms", "bash_output")?
        .map_or(BLOCK_TIMEOUT_DEFAULT_MS, |value| {
            u64::try_from(value).unwrap_or(u64::MAX)
        })
        .min(BLOCK_TIMEOUT_MAX_MS);
    let shells = &ctx.cfg.background_shells;
    // The registry bumps `activity` on every terminal transition, so the wait
    // wakes on the one change that matters instead of polling the table.
    let mut activity = shells.activity();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let Some((status, path, sandboxed)) = crate::tools::background_registry::wait_until(
        &mut activity,
        deadline,
        || shells.snapshot(id),
        |(status, _, _)| !block || !status.is_active(),
    )
    .await
    else {
        bail!("bash_output: no background command with id {id}");
    };
    let status_line = wait_status_line(id, &status, block, timeout_ms);
    let mut tail = read_tail(&path).await;
    if let (BgStatus::Exited(code), Some(sb)) = (&status, sandboxed)
        && if *code == Some(0) {
            // A zero a pipe or `;` may have masked: strong evidence only.
            sb.status_may_be_masked
                && sandbox::classify_masked_denial(&tail, sb.network_disabled).is_some()
        } else {
            sandbox::is_likely_sandbox_denied(*code, &tail, sb.network_disabled)
        }
    {
        tail.push_str(if sb.requires_protection {
            sandbox::PROTECTION_REQUIRED
        } else {
            sandbox::BACKGROUND_DENIAL_HINT
        });
    }
    Ok(format!(
        "{status_line}\noutput file: {}\n--- output ---\n{tail}",
        path.display()
    ))
}

pub(in crate::tools) async fn stop_bash_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    contract::strict(input, "stop_bash")?;
    let id = args::required_str(input, "bash_id", "stop_bash")?;
    if let Some(hint) = crate::tools::background_executions::execution_stop_hint(id) {
        bail!(hint);
    }
    let shells = &ctx.cfg.background_shells;
    let command = shells
        .request_kill(id)
        .map_err(|e| anyhow!("stop_bash: {e}"))?;
    // The monitor task does the killing; wait for it to confirm so the
    // reported status is final rather than racy. A shell that has not stopped
    // within the window is reported as still stopping — claiming "Stopped" for
    // a tree that is still dying is how a later call gets a surprise.
    let mut activity = shells.activity();
    let deadline = tokio::time::Instant::now() + STOP_CONFIRM_TIMEOUT;
    let status = crate::tools::background_registry::wait_until(
        &mut activity,
        deadline,
        || shells.snapshot(id).map(|(status, _, _)| status),
        |status| !status.is_active(),
    )
    .await
    .unwrap_or(BgStatus::Stopping);
    Ok(stop_report(id, &command, &status))
}

/// What `stop_bash` says once its confirmation window closed. Reporting the
/// state actually observed matters: a later `bash_output` on a shell that was
/// announced as stopped, but was still dying, is otherwise a surprise.
fn stop_report(id: &str, command: &str, status: &BgStatus) -> String {
    if status.is_active() {
        format!(
            "stop requested for {id} ({command}); it is still {}",
            status_text(status)
        )
    } else {
        format!("Stopped {id} ({command})")
    }
}

#[derive(Clone, Debug)]
enum BgStatus {
    Running,
    /// A user/session stop won, but the monitor has not reaped the child yet.
    Stopping,
    /// A terminal publisher won, but has not completed frontend/inbox delivery.
    Finishing,
    /// Normal termination; None = killed by an external signal.
    Exited(Option<i32>),
    /// Cancelled through this registry, with the reason.
    Killed(String),
    /// The registry killed it because a lifecycle guard failed.
    Failed(String),
}

impl BgStatus {
    fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::Stopping | Self::Finishing)
    }
}

/// The one line `bash_output` answers with. A wait that ran out of time says so
/// and names how long it waited — for every active state. `Finishing` says what
/// is actually outstanding: the command is over, only the delivery is not, and
/// calling that "still running" sends the model back to wait for work that has
/// already finished.
fn wait_status_line(id: &str, status: &BgStatus, block: bool, timeout_ms: u64) -> String {
    match status {
        BgStatus::Finishing if block => format!(
            "{id}: the command finished; its result is still being delivered after {timeout_ms}ms"
        ),
        _ if block && status.is_active() => {
            format!("{id}: still {} after {timeout_ms}ms", status_text(status))
        }
        _ => format!("{id}: {}", status_text(status)),
    }
}

fn status_text(status: &BgStatus) -> String {
    match status {
        BgStatus::Running => "running".into(),
        BgStatus::Stopping => "stopping".into(),
        BgStatus::Finishing => "finished; its result is being delivered".into(),
        BgStatus::Exited(Some(0)) => "completed (exit 0)".into(),
        BgStatus::Exited(Some(code)) => format!("failed (exit {code})"),
        BgStatus::Exited(None) => "failed (killed by signal)".into(),
        BgStatus::Killed(reason) => format!("killed ({reason})"),
        BgStatus::Failed(reason) => format!("failed ({reason})"),
    }
}

/// The one operational sentence shared by both ways a shell becomes
/// background work: an explicit `background: true` call, and a foreground call
/// whose budget expired.
pub(super) fn wait_instructions(id: &str) -> String {
    format!(
        "If your next step depends on this command, wait with bash_output \
         {{\"bash_id\":\"{id}\",\"block\":true,\"timeout_ms\":{BLOCK_TIMEOUT_MAX_MS}}}. \
         It returns as soon as the command finishes; timeout_ms is only a maximum wait. \
         Do not use sleep or shell polling to wait for it. Use block=false to peek \
         without waiting; stop it with stop_bash."
    )
}

/// The receipt appended to a foreground result whose command kept running.
/// It replaces the failed-call marker: the work was not lost, only moved.
pub(super) fn promoted_receipt(promoted: &super::PromotedShell) -> String {
    format!(
        "\n[the foreground budget of {}ms expired; the command continues in the background \
         with ID: {}. Output is being written to: {}. You will be notified when it changes \
         state.]\n{}",
        promoted.timeout_ms,
        promoted.id,
        promoted.path.display(),
        wait_instructions(&promoted.id)
    )
}

/// What bash_output needs to know about the sandbox a background shell ran
/// in, captured at spawn time for denial annotation.
#[derive(Clone, Copy)]
struct BgSandbox {
    network_disabled: bool,
    requires_protection: bool,
    /// A zero exit may hide a denied earlier command ([`super::status_may_be_masked`]).
    status_may_be_masked: bool,
}

type BackgroundShellRegistration = ExecutionRegistration;

struct BgShell {
    receipt: Arc<ExecutionProvenanceReceipt>,
    command: String,
    output_path: PathBuf,
    status: BgStatus,
    kill: CancellationToken,
    stop_reason: Arc<Mutex<Option<String>>>,
    killer: Option<ProcessTreeKiller>,
    /// Some = ran inside the OS sandbox.
    sandbox: Option<BgSandbox>,
}

#[derive(Default)]
struct ShellRegistry {
    closed: bool,
    shells: HashMap<String, BgShell>,
}

/// Session-scoped registry of background shells (one per Config; sub-agents
/// share the parent's through the Config clone). Normal teardown calls
/// [`BackgroundShells::shutdown`]; `Drop` is only the synchronous fallback.
pub struct BackgroundShells {
    state: Mutex<ShellRegistry>,
    activity: watch::Sender<u64>,
}

impl Default for BackgroundShells {
    fn default() -> Self {
        let (activity, _) = watch::channel(0);
        Self {
            state: Mutex::new(ShellRegistry::default()),
            activity,
        }
    }
}

/// The provenance receipt shared by a native background call and a foreground
/// run that timed out into the same registry.
fn mint_receipt(
    id: &str,
    ctx: &ToolCtx,
    workspace: &EffectiveWorkspace,
) -> Result<Arc<ExecutionProvenanceReceipt>> {
    ExecutionProvenanceReceipt::mint(ResolvedExecutionAdmission {
        session_id: &ctx.cfg.session_id,
        parent: ctx.enclosing_execution.clone(),
        execution: TransientExecutionId::Shell(BackgroundShellId::parse(id)?),
        durable: None,
        mailbox: MailboxRoute::NotMailboxPeer,
        authority: AdmissionAuthority::new(
            ctx.cfg.local_agent.context_id(),
            ctx.cfg.agent_id().clone(),
            ctx.depth,
        ),
        parent_rollout_id: ctx.parent_rollout_id.as_deref(),
        workspace: WorkspaceProvenance::capture_current(workspace),
        origin: AdmissionOrigin::BackgroundShell,
        terminal: TerminalRoute::new(
            TerminalOwner::BackgroundShells,
            DeliveryRoute::ShellOutputPointer,
        ),
    })
}

/// A promoted shell that is registered and whose readers already write to the
/// output file. Committing starts the monitor that owns the child; the two
/// steps are split so every fallible operation happens while the foreground
/// caller still owns the child and can fall back to killing it.
pub(super) struct PreparedPromotion {
    registration: ExecutionRegistration,
    snapshot: super::PromotionSnapshot,
    kill: CancellationToken,
    killer: ProcessTreeKiller,
    writer: JoinHandle<Result<()>>,
    command: String,
    description: String,
    ui: Arc<dyn Ui>,
    inbox: Arc<Inbox>,
}

/// The pipe readers and file writer a promoted shell brings with it.
struct ForwardedIo {
    readers: [JoinHandle<Result<()>>; 2],
    writer: JoinHandle<Result<()>>,
}

async fn write_forwarded(file: std::fs::File, mut chunks: Receiver<Vec<u8>>) -> Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let mut file = tokio::fs::File::from_std(file);
    while let Some(chunk) = chunks.recv().await {
        if !chunk.is_empty() {
            file.write_all(&chunk)
                .await
                .context("bash: cannot write promoted output")?;
        }
        // 后一笔写入会检查前一笔的结果。队列空时先等最后一笔完成，
        // 否则只写一条日志就进入空闲的服务可能永远收不到写入错误。
        if chunks.is_empty() {
            file.flush()
                .await
                .context("bash: cannot flush promoted output")?;
        }
    }
    Ok(())
}

/// 逃离进程组的后代可能一直持有管道。沿用前台的读取时限，必要时中止
/// reader，让发送端释放，writer 得以刷完队列尾部。
async fn finish_forwarded_readers(
    [stdout_reader, stderr_reader]: [JoinHandle<Result<()>>; 2],
    problems: &mut Vec<String>,
) {
    let (stdout, stderr) = tokio::join!(
        super::finish_reader(stdout_reader, "bash"),
        super::finish_reader(stderr_reader, "bash"),
    );
    for (stream, result) in [("stdout", stdout), ("stderr", stderr)] {
        match result {
            Ok(true) => problems.push(format!(
                "{stream} pipe stayed open after exit; promoted output may be incomplete"
            )),
            Ok(false) => {}
            Err(error) => problems.push(format!("{stream} reader failed: {error:#}")),
        }
    }
}

fn output_writer_problem(result: Result<Result<()>, tokio::task::JoinError>) -> Option<String> {
    match result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(format!("output writer failed: {error:#}")),
        Err(error) => Some(format!("output writer task failed: {error}")),
    }
}

impl BackgroundShells {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// The output file lives outside the sandbox's writable roots, but the
    /// child writes it through an inherited fd — seatbelt checks at open
    /// time, not per write (verified against the real sandbox-exec).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_background(
        self: &Arc<Self>,
        input: &BashInput,
        cwd: &Path,
        sandbox: Option<&SandboxPolicy>,
        bash: &ShellProgram,
        ctx: &ToolCtx,
        workspace: &EffectiveWorkspace,
        verdict: &crate::permissions::Verdict,
        facts: Option<&crate::shell::BashFacts>,
    ) -> Result<String> {
        let command = input.command.as_str();
        if verdict.protection == crate::permissions::Protection::Required && sandbox.is_none() {
            bail!(sandbox::PROTECTION_REQUIRED);
        }
        // Fast refusal before anything is created: a closed session must not
        // start a command at all, not start it and kill it after the fact. The
        // same check runs again under the lock after the spawn for the race
        // with a shutdown that lands in between.
        let closed = self.state.lock().unwrap().closed;
        if closed {
            bail!("bash: the session is closing; no new background commands may start");
        }
        let description = input.description.as_deref().unwrap_or("");
        let offload_dir = &ctx.cfg.offload_dir;
        std::fs::create_dir_all(offload_dir)
            .with_context(|| format!("bash: cannot create {}", offload_dir.display()))?;
        let (id, path, stdout) = crate::resource_id::create_file(offload_dir, "bg-", ".out")
            .context("bash: cannot allocate output file")?;
        // The file is ours from here on: every failure before the registry
        // takes it (mint, clone, spawn, a closed registry) must remove it, or
        // the offload dir fills with empty `bg-*.out` that no tool can reach.
        let mut output_guard = crate::cleanup::RemoveFileOnDrop::new(path.clone());
        let receipt = mint_receipt(&id, ctx, workspace)?;
        let registration = ExecutionRegistration::new(Arc::clone(&receipt));
        let stderr = stdout
            .try_clone()
            .context("bash: cannot clone output file")?;
        let mut spec = shell_spec(
            command,
            cwd,
            sandbox,
            bash,
            &ctx.cfg.shell_login_env,
            ctx.ui.as_ref(),
        );
        spec.stdin = ProcessStdio::Null;
        spec.stdout = ProcessStdio::File(stdout);
        spec.stderr = ProcessStdio::File(stderr);
        #[cfg(test)]
        test_hook::before_spawn(command);
        // Spawn outside the registry lock: creating a process tree can block
        // (the Windows debug path waits for a startup report), and `running_count`,
        // `snapshot`, and `wait_reminder` must not wait behind it (plan 265).
        // Synchronous on purpose: cancellation may drop this future, and a
        // blocking task detached from it could still start a child after the
        // call was reported interrupted (plan 326 review).
        let child =
            kloop_process_spawn::spawn_process_tree(spec).context("bash: failed to spawn sh")?;
        let killer = child.killer();
        let kill = CancellationToken::new();
        let stop_reason = Arc::new(Mutex::new(None));
        {
            let mut registry = self.state.lock().unwrap();
            if registry.closed {
                // Shutdown closed the table while the tree was being created.
                // Nothing will ever track this child, so drop it before it can
                // run untracked — `ProcessTreeChild`'s `Drop` kills the tree —
                // and answer the same refusal as before the race.
                drop(registry);
                let _ = killer.terminate();
                bail!("bash: the session is closing; no new background commands may start");
            }
            registry.shells.insert(
                id.clone(),
                BgShell {
                    receipt,
                    command: command.to_string(),
                    output_path: path.clone(),
                    status: BgStatus::Running,
                    kill: kill.clone(),
                    stop_reason,
                    killer: Some(killer.clone()),
                    sandbox: sandbox.map(|policy| BgSandbox {
                        network_disabled: !policy.allow_network,
                        requires_protection: verdict.protection
                            == crate::permissions::Protection::Required,
                        status_may_be_masked: super::status_may_be_masked(command, facts),
                    }),
                },
            );
        };
        // The monitor owns the output file from here; a later failure cannot
        // leave an unowned file behind.
        output_guard.disarm();
        ctx.ui.emit(&Event::BackgroundTaskUpdated(BackgroundTask {
            id: id.clone(),
            run_id: None,
            kind: BackgroundTaskKind::Bash,
            description: description.to_string(),
            command: Some(command.to_string()),
            status: BackgroundTaskStatus::Running,
            output_path: Some(path.to_string_lossy().to_string()),
            detail: None,
        }));
        // A Weak, not an Arc: an owning ref would keep the registry alive as
        // long as any shell runs, so the synchronous Drop fallback could not fire.
        let state = BackgroundMonitor {
            shells: Arc::downgrade(self),
            registration,
            command: command.to_string(),
            description: description.to_string(),
            child,
            killer,
            kill,
            output_path: path.clone(),
            ui: ctx.ui.clone(),
            inbox: ctx.cfg.inbox.clone(),
            forwarded: None,
        };
        tokio::spawn(monitor(state, kill_tree));
        Ok(format!(
            "Command running in background with ID: {id}. Output is being written to: {}. \
             You will be notified when it changes state. {}",
            path.display(),
            wait_instructions(&id)
        ))
    }

    /// Take over a foreground run that outlived its budget. The child is still
    /// alive and its pipes are still drained by the foreground readers; this
    /// creates the output file, registers the shell, and switches both readers
    /// to the file writer. [`Self::commit_promotion`] then starts the monitor
    /// that owns the child.
    pub(super) fn prepare_promotion(
        self: &Arc<Self>,
        promotion: &super::Promotion<'_>,
        stdout_capture: &Arc<Mutex<super::BoundedStream>>,
        stderr_capture: &Arc<Mutex<super::BoundedStream>>,
        killer: &ProcessTreeKiller,
    ) -> Result<PreparedPromotion> {
        let ctx = promotion.ctx;
        let workspace = promotion.workspace;
        const CLOSED: &str = "bash: the session is closing; the command was stopped instead of \
                               moved to the background";
        if self.state.lock().unwrap().closed {
            bail!(CLOSED);
        }
        let offload_dir = &ctx.cfg.offload_dir;
        std::fs::create_dir_all(offload_dir)
            .with_context(|| format!("bash: cannot create {}", offload_dir.display()))?;
        let (id, path, file) = crate::resource_id::create_file(offload_dir, "bg-", ".out")
            .context("bash: cannot allocate output file")?;
        // Every failure before the registry takes the file must remove it; the
        // registry and its monitor own it from the insert onward.
        let mut output_guard = crate::cleanup::RemoveFileOnDrop::new(path.clone());
        let receipt = mint_receipt(&id, ctx, workspace)?;
        let registration = ExecutionRegistration::new(Arc::clone(&receipt));
        let (forward, chunks) = tokio::sync::mpsc::channel(FORWARD_CHUNKS);
        let writer = tokio::spawn(write_forwarded(file, chunks));
        let command = promotion.command.to_string();
        let description = promotion.description.to_string();
        let kill = CancellationToken::new();
        let sandbox = promotion.sandbox.map(|policy| BgSandbox {
            network_disabled: !policy.allow_network,
            requires_protection: promotion.protection == crate::permissions::Protection::Required,
            status_may_be_masked: super::status_may_be_masked(promotion.command, promotion.facts),
        });
        {
            let mut registry = self.state.lock().unwrap();
            if registry.closed {
                drop(registry);
                bail!(CLOSED);
            }
            registry.shells.insert(
                id.clone(),
                BgShell {
                    receipt,
                    command: command.clone(),
                    output_path: path.clone(),
                    status: BgStatus::Running,
                    kill: kill.clone(),
                    stop_reason: Arc::new(Mutex::new(None)),
                    killer: Some(killer.clone()),
                    sandbox,
                },
            );
        }
        // Registered before the switch, so a stop or shutdown that lands right
        // here already owns a shell whose output file and kill token exist.
        let (stdout, stderr, omitted_bytes) =
            super::forward_captures(stdout_capture, stderr_capture, &forward);
        ctx.ui.emit(&Event::BackgroundTaskUpdated(BackgroundTask {
            id: id.clone(),
            run_id: None,
            kind: BackgroundTaskKind::Bash,
            description: description.clone(),
            command: Some(command.clone()),
            status: BackgroundTaskStatus::Running,
            output_path: Some(path.to_string_lossy().to_string()),
            detail: None,
        }));
        output_guard.disarm();
        Ok(PreparedPromotion {
            registration,
            snapshot: super::PromotionSnapshot {
                stdout,
                stderr,
                omitted_bytes,
                shell: super::PromotedShell {
                    id,
                    path,
                    timeout_ms: promotion.timeout_ms,
                },
            },
            kill,
            killer: killer.clone(),
            writer,
            command,
            description,
            ui: ctx.ui.clone(),
            inbox: ctx.cfg.inbox.clone(),
        })
    }

    /// Start the monitor for a prepared promotion. The child, the two pipe
    /// readers, and the file writer all move into it; from here the shell is
    /// indistinguishable from one started with `background: true`.
    pub(super) fn commit_promotion(
        self: &Arc<Self>,
        prepared: PreparedPromotion,
        child: ProcessTreeChild,
        stdout_reader: JoinHandle<Result<()>>,
        stderr_reader: JoinHandle<Result<()>>,
    ) -> super::PromotionSnapshot {
        let PreparedPromotion {
            registration,
            snapshot,
            kill,
            killer,
            writer,
            command,
            description,
            ui,
            inbox,
        } = prepared;
        let state = BackgroundMonitor {
            shells: Arc::downgrade(self),
            registration,
            command,
            description,
            child,
            killer,
            kill,
            output_path: snapshot.shell.path.clone(),
            ui,
            inbox,
            forwarded: Some(ForwardedIo {
                readers: [stdout_reader, stderr_reader],
                writer,
            }),
        };
        tokio::spawn(monitor(state, kill_tree));
        snapshot
    }

    /// Outstanding shells in one lock: every active one, and how many of those
    /// already exited and are only waiting for delivery. Read together so a
    /// waiter cannot be told about more deliveries than active shells.
    pub(crate) fn active_count(&self) -> crate::tools::background_registry::ActiveCount {
        let registry = self.state.lock().unwrap();
        registry
            .shells
            .values()
            .fold(Default::default(), |count, shell| {
                crate::tools::background_registry::ActiveCount {
                    active: count.active + usize::from(shell.status.is_active()),
                    delivering: count.delivering
                        + usize::from(matches!(shell.status, BgStatus::Finishing)),
                }
            })
    }

    /// Completed entries stay in the registry so `bash_output` can still read
    /// an old id's output after the command finished; the linear scans over
    /// them are bounded by the session's background calls (plan 326).
    pub fn running_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .shells
            .values()
            .filter(|shell| shell.status.is_active())
            .count()
    }

    pub(crate) fn wait_reminder(&self) -> Option<String> {
        Self::wait_reminder_for_ids(self.running_ids())
    }

    pub(crate) fn running_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .state
            .lock()
            .unwrap()
            .shells
            .iter()
            .filter(|(_, shell)| shell.status.is_active())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    pub(crate) fn wait_reminder_for_ids(mut ids: Vec<String>) -> Option<String> {
        ids.sort();
        let id = ids.first()?;
        let commands = ids
            .iter()
            .map(|id| format!("- {id}"))
            .collect::<Vec<_>>()
            .join("\n");
        Some(format!(
            "<system-reminder>\nBackground bash commands are still running:\n{commands}\n\
             If your next step needs a command's result, wait for its ID with bash_output \
             {{\"bash_id\":\"{id}\",\"block\":true,\"timeout_ms\":{BLOCK_TIMEOUT_MAX_MS}}}. \
             timeout_ms is only an upper bound; completion returns immediately. Do not use \
             bash sleep or shell polling to wait for these commands, even if their actual \
             results are written to a separate log file. After bash_output finishes, read \
             that log as needed. Independent work can continue without waiting.\n\
             </system-reminder>"
        ))
    }

    /// Wake on the next terminal transition of any shell. Subscribing before
    /// the snapshot read is what makes the pair race-free: a change either is
    /// already visible in the read or wakes the receiver.
    fn activity(&self) -> watch::Receiver<u64> {
        self.activity.subscribe()
    }

    fn snapshot(&self, id: &str) -> Option<(BgStatus, PathBuf, Option<BgSandbox>)> {
        let registry = self.state.lock().unwrap();
        let shell = registry.shells.get(id)?;
        Some((
            shell.status.clone(),
            shell.output_path.clone(),
            shell.sandbox,
        ))
    }

    /// Atomically mark a running shell as stopping before firing its monitor
    /// token. A duplicate kill therefore reports the stable in-progress state
    /// instead of racing another successful request.
    fn request_kill(&self, id: &str) -> Result<String, String> {
        let (command, kill) = {
            let mut registry = self.state.lock().unwrap();
            let Some(shell) = registry.shells.get_mut(id) else {
                return Err(format!("no background command with id {id}"));
            };
            match shell.status {
                BgStatus::Running => {
                    shell.status = BgStatus::Stopping;
                    *shell.stop_reason.lock().unwrap() = Some("stopped".into());
                    (shell.command.clone(), shell.kill.clone())
                }
                BgStatus::Stopping => return Err(format!("stop already requested for {id}")),
                _ => {
                    return Err(format!(
                        "{id} is not running (status: {})",
                        status_text(&shell.status)
                    ));
                }
            }
        };
        kill.cancel();
        Ok(command)
    }

    /// Claim the one terminal transition. A stop that linearized first overrides
    /// a concurrently observed natural exit. `Finishing` stays active until the
    /// frontend event and inbox delivery have both been published.
    fn begin_finish(
        &self,
        registration: &BackgroundShellRegistration,
        observed: BgStatus,
    ) -> Option<BgStatus> {
        debug_assert!(!observed.is_active());
        let mut registry = self.state.lock().unwrap();
        let shell = registry.shells.get_mut(registration.id())?;
        if !registration.shares_receipt(&shell.receipt) {
            return None;
        }
        let terminal = match &shell.status {
            BgStatus::Running => observed,
            BgStatus::Stopping => BgStatus::Killed(
                shell
                    .stop_reason
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "stopped".into()),
            ),
            BgStatus::Finishing
            | BgStatus::Exited(_)
            | BgStatus::Killed(_)
            | BgStatus::Failed(_) => return None,
        };
        shell.status = BgStatus::Finishing;
        shell.killer = None;
        Some(terminal)
    }

    fn complete_finish(
        &self,
        registration: &BackgroundShellRegistration,
        status: BgStatus,
    ) -> bool {
        let changed = {
            let mut registry = self.state.lock().unwrap();
            let Some(shell) = registry.shells.get_mut(registration.id()) else {
                return false;
            };
            if !registration.shares_receipt(&shell.receipt)
                || !matches!(shell.status, BgStatus::Finishing)
            {
                return false;
            }
            shell.status = status;
            true
        };
        let next = (*self.activity.borrow()).wrapping_add(1);
        self.activity.send_replace(next);
        changed
    }

    /// Close the registry, cancel every active process tree, and wait for the
    /// monitors to reap their direct children. Returns the number still active
    /// after `timeout` (normally zero).
    pub(crate) async fn shutdown(&self, timeout: Duration) -> usize {
        crate::tools::background_registry::shutdown(
            &self.activity,
            timeout,
            || {
                let kills = {
                    let mut registry = self.state.lock().unwrap();
                    registry.closed = true;
                    registry
                        .shells
                        .values_mut()
                        .filter_map(|shell| match shell.status {
                            BgStatus::Running => {
                                shell.status = BgStatus::Stopping;
                                *shell.stop_reason.lock().unwrap() =
                                    Some("session shutdown".into());
                                Some(shell.kill.clone())
                            }
                            BgStatus::Stopping => Some(shell.kill.clone()),
                            BgStatus::Finishing
                            | BgStatus::Exited(_)
                            | BgStatus::Killed(_)
                            | BgStatus::Failed(_) => None,
                        })
                        .collect::<Vec<_>>()
                };
                for kill in kills {
                    kill.cancel();
                }
            },
            || {
                let killers = self
                    .state
                    .lock()
                    .unwrap()
                    .shells
                    .values()
                    .filter(|shell| shell.status.is_active())
                    .filter_map(|shell| shell.killer.clone())
                    .collect::<Vec<_>>();
                for killer in killers {
                    let _ = killer.terminate();
                }
            },
            || self.running_count(),
        )
        .await
    }
}

impl Drop for BackgroundShells {
    /// Synchronous fallback when the session cannot await `shutdown`.
    fn drop(&mut self) {
        let registry = self.state.get_mut().unwrap();
        registry.closed = true;
        for shell in registry.shells.values_mut() {
            if shell.status.is_active() {
                *shell.stop_reason.lock().unwrap() = Some("session dropped".into());
                shell.kill.cancel();
                if let Some(killer) = &shell.killer {
                    let _ = killer.terminate();
                }
            }
        }
    }
}

struct BackgroundMonitor {
    shells: Weak<BackgroundShells>,
    registration: BackgroundShellRegistration,
    command: String,
    /// The model's one-line label, empty when it gave none; the terminal
    /// notification uses it (via [`BackgroundTask::label`]) instead of re-quoting
    /// the command.
    description: String,
    child: ProcessTreeChild,
    killer: ProcessTreeKiller,
    kill: CancellationToken,
    output_path: PathBuf,
    ui: Arc<dyn Ui>,
    inbox: Arc<Inbox>,
    /// Present only when a foreground run was promoted: its pipes are owned by
    /// reader tasks that now forward into the same output file.
    forwarded: Option<ForwardedIo>,
}

/// Ask the tree to die; the failure text comes back so the watchdog can retry.
fn kill_tree(killer: &ProcessTreeKiller) -> Option<String> {
    killer
        .terminate()
        .err()
        .map(|error| format!("failed to terminate process tree: {error}"))
}

/// Owns the child: waits for exit, executes kill requests, and enforces the
/// output-file cap. Deliberately not tied to any turn's cancel token — that
/// is what makes the shell "background".
async fn monitor(
    monitor: BackgroundMonitor,
    terminate: impl Fn(&ProcessTreeKiller) -> Option<String>,
) {
    let BackgroundMonitor {
        shells,
        registration,
        command,
        description,
        mut child,
        killer,
        kill,
        output_path,
        ui,
        inbox,
        forwarded,
    } = monitor;
    let (readers, mut writer) = match forwarded {
        Some(io) => (Some(io.readers), Some(io.writer)),
        None => (None, None),
    };
    let id = registration.id().to_string();
    let mut watchdog = tokio::time::interval(WATCHDOG_INTERVAL);
    watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut failure_reason: Option<String> = None;
    let mut output_problems = Vec::new();
    let mut stop_requested = false;
    let mut output_cap_hit = false;
    // Watchdog 重试最近一次失败的终止请求。
    let mut terminate_error: Option<String> = None;
    let exit = loop {
        tokio::select! {
            status = child.wait() => break status,
            _ = kill.cancelled(), if !stop_requested => {
                stop_requested = true;
                terminate_error = terminate(&killer);
            }
            result = async { writer.as_mut().expect("writer branch is enabled").await }, if writer.is_some() => {
                writer = None;
                if let Some(problem) = output_writer_problem(result) {
                    output_problems.push(problem);
                    terminate_error = terminate(&killer);
                }
            }
            _ = watchdog.tick() => {
                // Termination is retried on every tick. The first attempt can
                // lose to a transient OS error (a debugger still attaching, a
                // racing exit); giving up would leave the tree running for the
                // rest of the session while the registry says it is dying.
                if terminate_error.is_some() {
                    terminate_error = terminate(&killer);
                }
                if !output_cap_hit {
                    // The watchdog runs on a runtime worker for the life of the
                    // shell; the stat goes to the blocking pool with it.
                    let size = tokio::fs::metadata(&output_path)
                        .await
                        .map_or(0, |metadata| metadata.len());
                    if size > OUTPUT_FILE_CAP {
                        output_cap_hit = true;
                        failure_reason = Some(format!("output file exceeded {OUTPUT_FILE_CAP} bytes"));
                        terminate_error = terminate(&killer);
                    }
                }
            }
        }
    };
    let cleanup = child.cleanup_after_exit(FOREGROUND_REAP_TIMEOUT).await;
    if let Some(readers) = readers {
        finish_forwarded_readers(readers, &mut output_problems).await;
    }
    // 等已提交的文件写入结束，保证发布终态后文件不会再增长。
    if let Some(writer) = writer
        && let Some(problem) = output_writer_problem(writer.await)
    {
        output_problems.push(problem);
    }
    let observed = if let Some(reason) = failure_reason {
        let reason = match terminate_error {
            Some(error) => format!("{reason}; {error}"),
            None => reason,
        };
        BgStatus::Failed(reason)
    } else if !output_problems.is_empty() {
        if let Some(error) = terminate_error {
            output_problems.push(error);
        }
        let error = output_problems.join("; ");
        // The command may have exited 0, but the promoted output file is not
        // the complete record: never report that as a clean completion.
        match &exit {
            Ok(status) => {
                let code = status.code().map_or_else(
                    || "was killed by signal".to_string(),
                    |code| format!("exited {code}"),
                );
                BgStatus::Failed(format!("{error}; command {code}"))
            }
            Err(wait_error) => BgStatus::Failed(format!("{error}; wait failed: {wait_error}")),
        }
    } else if let Err(error) = cleanup {
        BgStatus::Failed(format!("process-tree cleanup failed: {error}"))
    } else {
        match exit {
            Ok(status) => BgStatus::Exited(status.code()),
            Err(error) => BgStatus::Failed(format!("wait failed: {error}")),
        }
    };
    // The session may have ended while this shell ran; if so Drop already
    // group-killed it and there is no live frontend to notify.
    let live_shells = shells.upgrade();
    if let Some(shells) = live_shells
        && let Some(status) = shells.begin_finish(&registration, observed)
    {
        let (event_status, detail) = match &status {
            BgStatus::Exited(Some(0)) => (BackgroundTaskStatus::Completed, Some("exit 0".into())),
            BgStatus::Exited(Some(code)) => {
                (BackgroundTaskStatus::Failed, Some(format!("exit {code}")))
            }
            BgStatus::Exited(None) => (
                BackgroundTaskStatus::Failed,
                Some("killed by signal".into()),
            ),
            BgStatus::Killed(reason) => (BackgroundTaskStatus::Cancelled, Some(reason.clone())),
            BgStatus::Failed(reason) => (BackgroundTaskStatus::Failed, Some(reason.clone())),
            BgStatus::Running | BgStatus::Stopping | BgStatus::Finishing => {
                unreachable!("monitor produced active status")
            }
        };
        let status_label = match event_status {
            BackgroundTaskStatus::Running => unreachable!("monitor emitted running"),
            BackgroundTaskStatus::Completed => "completed",
            BackgroundTaskStatus::Failed => "failed",
            BackgroundTaskStatus::Cancelled => "cancelled",
        };
        let output_path = output_path.to_string_lossy().to_string();
        let task = BackgroundTask {
            id: id.clone(),
            run_id: None,
            kind: BackgroundTaskKind::Bash,
            description,
            command: Some(command),
            status: event_status,
            output_path: Some(output_path.clone()),
            detail: detail.clone(),
        };
        // Name the job by the model's own label, falling back to the command for
        // a shell it never described: the model already has its call, so
        // re-quoting the command only made a long history line, and the status
        // already rides the `[{id}] {status}` frame above.
        let summary = match detail.as_deref() {
            Some(detail) => format!("{} · {detail}", task.label()),
            None => task.label().to_string(),
        };
        ui.emit(&Event::BackgroundTaskUpdated(task));
        let closing = event_status == BackgroundTaskStatus::Cancelled
            && matches!(
                detail.as_deref(),
                Some("session shutdown" | "session dropped")
            );
        if !closing {
            inbox.push(InboxItem::ShellResult {
                id: id.clone(),
                status: status_label.into(),
                output_path,
                summary,
            });
        }
        // The call itself cannot live inside `debug_assert!`: the macro does
        // not evaluate its argument without `debug_assertions`, so a release
        // build would leave every shell `Finishing` — active forever, and a
        // blocking `bash_output` on it could only ever run out its clock.
        let recorded = shells.complete_finish(&registration, status);
        debug_assert!(recorded);
    }
}

/// Last `OUTPUT_TAIL_BYTES` of the output file; the model reads further back
/// with read_file on the reported path.
async fn read_tail(path: &Path) -> String {
    use tokio::io::AsyncReadExt;
    use tokio::io::AsyncSeekExt;
    let content = async {
        let mut file = tokio::fs::File::open(path).await?;
        let len = file.metadata().await?.len();
        let skip = len.saturating_sub(OUTPUT_TAIL_BYTES);
        file.seek(std::io::SeekFrom::Start(skip)).await?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf).await?;
        // The tail starts at a byte offset that can fall inside a multi-byte
        // character; keeping the leading continuation bytes would open the
        // text with U+FFFD.
        let cut = buf
            .iter()
            .take(3)
            .position(|byte| byte & 0xC0 != 0x80)
            .unwrap_or(buf.len().min(3));
        let omitted = skip.saturating_add(cut as u64);
        let mut text = String::from_utf8_lossy(&buf[cut..]).into_owned();
        if omitted > 0 {
            text = format!("[{omitted} bytes of earlier output omitted]\n{text}");
        }
        Ok::<String, std::io::Error>(text)
    }
    .await;
    match content {
        Ok(text) if text.is_empty() => "(no output yet)".into(),
        Ok(text) => text,
        Err(e) => format!("(cannot read output file: {e})"),
    }
}

/// Test-only gate that makes process creation observably slow, so a test can ask
/// what the registry answers while a spawn is still in flight.
#[cfg(test)]
mod test_hook {
    use std::sync::Arc;
    use std::sync::Condvar;
    use std::sync::Mutex;

    pub(super) struct SpawnGate {
        command: String,
        state: Mutex<GateState>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct GateState {
        entered: bool,
        released: bool,
    }

    impl SpawnGate {
        pub(super) fn install(command: &str) -> Arc<Self> {
            let gate = Arc::new(Self {
                command: command.to_string(),
                state: Mutex::new(GateState::default()),
                changed: Condvar::new(),
            });
            *GATE.lock().unwrap() = Some(Arc::clone(&gate));
            gate
        }

        pub(super) fn wait_until_spawning(&self) {
            let mut state = self.state.lock().unwrap();
            while !state.entered {
                state = self.changed.wait(state).unwrap();
            }
        }

        pub(super) fn release(self: &Arc<Self>) {
            {
                let mut state = self.state.lock().unwrap();
                state.released = true;
                self.changed.notify_all();
            }
            let mut slot = GATE.lock().unwrap();
            if slot.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, self)) {
                *slot = None;
            }
        }
    }

    static GATE: Mutex<Option<Arc<SpawnGate>>> = Mutex::new(None);

    pub(super) fn before_spawn(command: &str) {
        let gate = GATE.lock().unwrap().clone();
        let Some(gate) = gate else {
            return;
        };
        if gate.command != command {
            return;
        }
        let mut state = gate.state.lock().unwrap();
        state.entered = true;
        gate.changed.notify_all();
        while !state.released {
            state = gate.changed.wait(state).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::BLOCK_TIMEOUT_MAX_MS;
    use super::BgStatus;
    use super::status_text;
    use super::stop_report;
    use super::wait_status_line;
    use crate::event::BackgroundTaskStatus;
    use crate::event::Event;
    use crate::execution_provenance::DeliveryRoute;
    use crate::execution_provenance::MailboxRoute;
    use crate::execution_provenance::TerminalOwner;
    use crate::inbox::InboxItem;
    use crate::tools::testutil::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn background_wait_reminder_matches_the_measured_wording() {
        assert_eq!(
            super::BackgroundShells::wait_reminder_for_ids(Vec::new()),
            None
        );
        for (ids, commands, example_id) in [
            (vec!["bg-12".into()], "- bg-12", "bg-12"),
            (
                vec!["bg-10".into(), "bg-11".into(), "bg-12".into()],
                "- bg-10\n- bg-11\n- bg-12",
                "bg-10",
            ),
            (
                vec!["bg-12".into(), "bg-10".into(), "bg-11".into()],
                "- bg-10\n- bg-11\n- bg-12",
                "bg-10",
            ),
            (
                vec!["bg-2".into(), "bg-1".into(), "bg-10".into()],
                "- bg-1\n- bg-10\n- bg-2",
                "bg-1",
            ),
        ] {
            let expected = format!(
                "<system-reminder>\nBackground bash commands are still running:\n{commands}\n\
                 If your next step needs a command's result, wait for its ID with bash_output \
                 {{\"bash_id\":\"{example_id}\",\"block\":true,\"timeout_ms\":{BLOCK_TIMEOUT_MAX_MS}}}. \
                 timeout_ms is only an upper bound; completion returns immediately. Do not use \
                 bash sleep or shell polling to wait for these commands, even if their actual \
                 results are written to a separate log file. After bash_output finishes, read \
                 that log as needed. Independent work can continue without waiting.\n\
                 </system-reminder>"
            );
            assert_eq!(
                super::BackgroundShells::wait_reminder_for_ids(ids),
                Some(expected)
            );
        }
    }

    /// A timed-out wait says so for every active state. `Finishing` is the one
    /// that used to fall through to the terminal shape, which made a wait that
    /// gave up read like a job that finished — hit for real on a 600s wait. It
    /// keeps saying the wait gave up, but names the delivery as what is
    /// outstanding instead of implying the command is still running.
    #[test]
    fn a_timed_out_wait_is_reported_as_waiting_for_every_active_state() {
        for (status, line) in [
            (BgStatus::Running, "bg-1: still running after 30000ms"),
            (BgStatus::Stopping, "bg-1: still stopping after 30000ms"),
            (
                BgStatus::Finishing,
                "bg-1: the command finished; its result is still being delivered after 30000ms",
            ),
            (BgStatus::Exited(Some(0)), "bg-1: completed (exit 0)"),
            (BgStatus::Exited(Some(2)), "bg-1: failed (exit 2)"),
            (BgStatus::Exited(None), "bg-1: failed (killed by signal)"),
            (
                BgStatus::Killed("session shutdown".into()),
                "bg-1: killed (session shutdown)",
            ),
            (
                BgStatus::Failed("wait failed".into()),
                "bg-1: failed (wait failed)",
            ),
        ] {
            assert_eq!(wait_status_line("bg-1", &status, true, 30_000), line);
        }
        // A peek never claims to be waiting; it reports the state itself.
        for status in [BgStatus::Running, BgStatus::Stopping, BgStatus::Finishing] {
            assert_eq!(
                wait_status_line("bg-1", &status, false, 30_000),
                format!("bg-1: {}", status_text(&status))
            );
        }
    }

    #[tokio::test]
    async fn background_spawn_then_blocking_output_sees_completion() {
        let ctx = test_ctx(0, "bg-complete");
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "echo bg-hello; echo bg-err 1>&2", "background": true}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("Command running in background with ID: bg-"));
        assert!(out.contains("Output is being written to:"));
        let id = bg_id(&out);
        let wait_input: serde_json::Value = serde_json::from_str(
            out.split("wait with bash_output ")
                .nth(1)
                .unwrap()
                .split(". It returns")
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            wait_input,
            json!({"bash_id": id, "block": true, "timeout_ms": BLOCK_TIMEOUT_MAX_MS})
        );
        assert!(out.contains("Do not use sleep or shell polling to wait for it."));
        let receipt = {
            let registry = ctx.cfg.background_shells.state.lock().unwrap();
            Arc::clone(&registry.shells.get(&id).unwrap().receipt)
        };
        assert_eq!(
            receipt.execution().kind(),
            crate::execution_provenance::ExecutionKind::Shell
        );
        assert!(matches!(receipt.mailbox(), MailboxRoute::NotMailboxPeer));
        assert_eq!(receipt.terminal().owner(), TerminalOwner::BackgroundShells);
        assert_eq!(
            receipt.terminal().delivery(),
            DeliveryRoute::ShellOutputPointer
        );

        let (out, is_error) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_tool("bash_output", wait_input, &ctx),
        )
        .await
        .expect("bash_output waited for the full timeout instead of returning on completion");
        assert!(!is_error, "{out}");
        assert!(out.contains(&format!("{id}: completed (exit 0)")), "{out}");
        assert!(out.contains("bg-hello"), "stdout captured: {out}");
        assert!(out.contains("bg-err"), "stderr interleaved: {out}");
    }

    #[tokio::test]
    async fn background_shell_emits_one_start_and_one_terminal_update() {
        let (ctx, ui) = recording_ctx("bg-events");
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "printf done", "background": true, "description": "Print done"}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        let id = bg_id(&out);
        let (out, is_error) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
        assert!(!is_error, "{out}");

        let updates = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::BackgroundTaskUpdated(task) if task.id == id => Some(task.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 2, "{updates:?}");
        // The label is the model's description; the command rides its own field
        // so the lifecycle row can show it whole on a line of its own.
        assert_eq!(updates[0].description, "Print done");
        assert_eq!(updates[0].command.as_deref(), Some("printf done"));
        assert_eq!(updates[0].status, BackgroundTaskStatus::Running);
        assert!(updates[0].output_path.is_some());
        assert_eq!(updates[1].description, "Print done");
        assert_eq!(updates[1].command.as_deref(), Some("printf done"));
        assert_eq!(updates[1].status, BackgroundTaskStatus::Completed);
        assert_eq!(updates[1].detail.as_deref(), Some("exit 0"));
        assert_eq!(updates[1].output_path, updates[0].output_path);
        let items = ctx.cfg.inbox.drain();
        assert_eq!(items.len(), 1);
        match &items[0] {
            InboxItem::ShellResult {
                id: notified_id,
                status,
                output_path,
                summary,
            } => {
                assert_eq!(notified_id, &id);
                assert_eq!(status, "completed");
                assert_eq!(Some(output_path), updates[1].output_path.as_ref());
                // The label names the job; the raw command is not re-quoted.
                assert_eq!(summary, "Print done · exit 0");
            }
            other => panic!("expected ShellResult, got {other:?}"),
        }
    }

    /// A shell the model never described still reads as the command it ran.
    #[tokio::test]
    async fn background_shell_without_a_description_falls_back_to_the_command() {
        let (ctx, _ui) = recording_ctx("bg-nodesc");
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "printf done", "background": true}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        let id = bg_id(&out);
        let (out, is_error) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
        assert!(!is_error, "{out}");

        let items = ctx.cfg.inbox.drain();
        assert_eq!(items.len(), 1, "{items:?}");
        match &items[0] {
            InboxItem::ShellResult { summary, .. } => assert_eq!(summary, "printf done · exit 0"),
            other => panic!("expected ShellResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn background_failure_reports_exit_code() {
        let (ctx, ui) = recording_ctx("bg-fail");
        let (out, _) = run_tool(
            "bash",
            json!({"command": "echo pre; exit 7", "background": true}),
            &ctx,
        )
        .await;
        let id = bg_id(&out);
        let (out, is_error) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
        assert!(!is_error, "a failed command is still a successful query");
        assert!(out.contains(&format!("{id}: failed (exit 7)")), "{out}");
        assert!(out.contains("pre"));
        let updates = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::BackgroundTaskUpdated(task) if task.id == id => Some(task.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 2, "{updates:?}");
        assert_eq!(updates[0].status, BackgroundTaskStatus::Running);
        assert_eq!(updates[1].status, BackgroundTaskStatus::Failed);
        assert_eq!(updates[1].detail.as_deref(), Some("exit 7"));
        let items = ctx.cfg.inbox.drain();
        assert!(matches!(
            items.as_slice(),
            [InboxItem::ShellResult { status, summary, .. }]
                if status == "failed" && summary.contains("exit 7")
        ));
    }

    #[tokio::test]
    async fn background_ignores_timeout_and_survives_turn_interrupt() {
        let ctx = test_ctx(0, "bg-survive");
        // timeout_ms would kill a foreground sleep instantly; background
        // ignores it.
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "sleep 30", "background": true, "timeout_ms": 10}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        let id = bg_id(&out);

        // Interrupt the turn; the background shell must not care.
        ctx.cancel.cancel();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let ctx2 = crate::tools::ToolCtx {
            cancel: tokio_util::sync::CancellationToken::new(),
            ..ctx.clone()
        };
        let (out, is_error) =
            run_tool("bash_output", json!({"bash_id": id, "block": false}), &ctx2).await;
        assert!(!is_error, "{out}");
        assert!(out.contains(&format!("{id}: running")), "{out}");

        // Clean up.
        let (out, is_error) = run_tool("stop_bash", json!({"bash_id": id}), &ctx2).await;
        assert!(!is_error, "{out}");
    }

    #[tokio::test]
    async fn stop_bash_stops_a_running_shell() {
        let ctx = test_ctx(0, "bg-kill");
        let (out, _) = run_tool(
            "bash",
            json!({"command": "sleep 30", "background": true}),
            &ctx,
        )
        .await;
        let id = bg_id(&out);
        let started = std::time::Instant::now();

        let (out, is_error) = run_tool("stop_bash", json!({"bash_id": id}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains(&format!("Stopped {id} (sleep 30)")), "{out}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        let (out, _) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
        assert!(out.contains(&format!("{id}: killed (stopped)")), "{out}");
        let items = ctx.cfg.inbox.drain();
        assert!(matches!(
            items.as_slice(),
            [InboxItem::ShellResult { status, summary, .. }]
                if status == "cancelled" && summary.contains("stopped")
        ));

        // A second kill is an error: the shell is no longer running.
        let (out, is_error) = run_tool("stop_bash", json!({"bash_id": id}), &ctx).await;
        assert!(is_error);
        assert!(out.contains("not running"), "{out}");
    }

    /// A registry that is already closed refuses the command, and the output
    /// file created before that check is removed (plan 249). Without the guard
    /// every refused call would leave an empty `bg-*.out` no tool can reach.
    #[tokio::test]
    async fn a_closed_registry_leaves_no_empty_output_file() {
        let ctx = test_ctx(0, "bg-closed-file");
        let offload = ctx.cfg.offload_dir.clone();
        let _ = std::fs::remove_dir_all(&offload);
        assert_eq!(
            ctx.cfg
                .background_shells
                .shutdown(std::time::Duration::from_secs(1))
                .await,
            0
        );

        // A command that would leave a side effect: a closed session must refuse
        // it before the spawn, so the marker can never appear.
        let marker = offload.with_file_name("closed-registry-side-effect");
        let _ = std::fs::remove_file(&marker);
        let (out, is_error) = run_tool(
            "bash",
            json!({
                "command": format!("printf ran > {}", marker.display()),
                "background": true
            }),
            &ctx,
        )
        .await;
        assert!(is_error, "{out}");
        assert!(out.contains("session is closing"), "{out}");
        assert!(
            !marker.exists(),
            "a closed registry started the command before refusing it"
        );
        // Nothing was created either: the offload directory is recreated by the
        // first line of the spawn path, so its absence proves the refusal came
        // before any work.
        assert!(
            !offload.exists(),
            "a closed registry touched the offload directory before refusing"
        );

        let outputs: Vec<_> = std::fs::read_dir(&offload)
            .map(|dir| {
                dir.filter_map(|entry| entry.ok())
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.starts_with("bg-") && name.ends_with(".out"))
                    .collect()
            })
            .unwrap_or_default();
        assert!(outputs.is_empty(), "left behind: {outputs:?}");
        let _ = std::fs::remove_dir_all(&offload);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn session_shutdown_reaps_background_tree_and_closes_registry() {
        let tree = ForegroundTree::new("background-shutdown");
        let (ctx, ui) = recording_ctx("background-shutdown");
        let command = tree.command();
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": command, "background": true}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        let id = bg_id(&out);
        let pids = wait_for_tree_pids(&tree).await;

        assert_eq!(ctx.cfg.shutdown_background_work(&ctx.ui).await, 0);
        assert_processes_dead(pids).await;
        let (out, is_error) =
            run_tool("bash_output", json!({"bash_id": id, "block": false}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("killed (session shutdown)"), "{out}");

        let updates = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::BackgroundTaskUpdated(task) if task.id == id => Some(task.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 2, "{updates:?}");
        assert_eq!(updates[0].status, BackgroundTaskStatus::Running);
        assert_eq!(updates[1].status, BackgroundTaskStatus::Cancelled);
        assert_eq!(updates[1].detail.as_deref(), Some("session shutdown"));
        assert!(
            ctx.cfg.inbox.is_empty(),
            "session teardown must not enqueue a turn that cannot run"
        );

        let (out, is_error) =
            run_tool("bash", json!({"command": "true", "background": true}), &ctx).await;
        assert!(is_error);
        assert!(out.contains("session is closing"), "{out}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_session_shutdown_reaps_background_job_and_closes_registry() {
        let tree = WindowsBackgroundTree::new("session-shutdown");
        let (ctx, ui) = recording_ctx("windows-background-shutdown");
        let command = tree.command();
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": command, "background": true}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        let id = bg_id(&out);
        let pids = wait_for_windows_tree_pids(&tree).await;

        assert_eq!(ctx.cfg.shutdown_background_work(&ctx.ui).await, 0);
        assert_windows_processes_dead(pids).await;
        let (out, is_error) =
            run_tool("bash_output", json!({"bash_id": id, "block": false}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("killed (session shutdown)"), "{out}");

        let updates = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::BackgroundTaskUpdated(task) if task.id == id => Some(task.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 2, "{updates:?}");
        assert_eq!(updates[0].status, BackgroundTaskStatus::Running);
        assert_eq!(updates[1].status, BackgroundTaskStatus::Cancelled);
        assert_eq!(updates[1].detail.as_deref(), Some("session shutdown"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_registry_drop_kills_monitor_owned_background_job() {
        let tree = WindowsBackgroundTree::new("registry-drop");
        let pids = {
            let ctx = test_ctx(0, "windows-registry-drop");
            let command = tree.command();
            let (out, is_error) = run_tool(
                "bash",
                json!({"command": command, "background": true}),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            wait_for_windows_tree_pids(&tree).await
        };
        assert_windows_processes_dead(pids).await;
    }

    #[tokio::test]
    async fn blocking_output_times_out_on_a_long_runner() {
        let ctx = test_ctx(0, "bg-block-timeout");
        let (out, _) = run_tool(
            "bash",
            json!({"command": "sleep 30", "background": true}),
            &ctx,
        )
        .await;
        let id = bg_id(&out);
        let (out, is_error) = run_tool(
            "bash_output",
            json!({"bash_id": id, "timeout_ms": 200}),
            &ctx,
        )
        .await;
        assert!(!is_error);
        assert!(
            out.contains(&format!("{id}: still running after 200ms")),
            "{out}"
        );
        let _ = run_tool("stop_bash", json!({"bash_id": id}), &ctx).await;
    }

    #[tokio::test]
    async fn bash_output_returns_only_the_tail_of_large_output() {
        let ctx = test_ctx(0, "bg-tail");
        let (out, _) = run_tool(
            "bash",
            // ~100KB of x's then a marker; the tail must keep the marker and
            // drop the front.
            json!({"command": "yes x | head -c 100000; echo TAIL-MARKER", "background": true}),
            &ctx,
        )
        .await;
        let id = bg_id(&out);
        let (out, is_error) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("TAIL-MARKER"), "{out}");
        assert!(out.contains("bytes of earlier output omitted"), "{out}");
        assert!(
            out.len() < 40_000,
            "inline output stays bounded: {}",
            out.len()
        );
    }

    /// The tail starts at a byte offset; landing inside a multi-byte character
    /// must not open the inline text with U+FFFD.
    #[tokio::test]
    async fn bash_output_tail_starts_on_a_character_boundary() {
        let ctx = test_ctx(0, "bg-utf8-tail");
        let (out, _) = run_tool(
            "bash",
            // The omitted prefix leaves 30015 bytes: 2 (`xy`) + 60000 of 中
            // plus a 13-byte marker, so the tail offset lands one byte into a
            // 4-byte "中\n" record.
            json!({"command": "printf xy; yes 中 | head -c 60000; echo TAIL-MARKERS", "background": true}),
            &ctx,
        )
        .await;
        let id = bg_id(&out);
        let (out, is_error) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("TAIL-MARKERS"), "{out}");
        assert!(out.contains("bytes of earlier output omitted"), "{out}");
        assert!(!out.contains('\u{FFFD}'), "{out}");
    }

    #[test]
    fn a_stop_that_has_not_finished_reports_the_observed_state() {
        assert_eq!(
            stop_report("bg-1", "sleep 30", &BgStatus::Stopping),
            "stop requested for bg-1 (sleep 30); it is still stopping"
        );
        assert_eq!(
            stop_report("bg-1", "sleep 30", &BgStatus::Killed("stopped".into())),
            "Stopped bg-1 (sleep 30)"
        );
    }

    #[cfg(target_os = "macos")]
    mod seatbelt {
        use super::super::super::testutil::seatbelt::*;
        use super::*;

        /// The bg output file lives outside the writable roots; the child
        /// writes it through the inherited fd, which seatbelt permits (checks
        /// happen at open time). This test is the regression lock on that.
        #[tokio::test]
        async fn background_shell_runs_sandboxed_and_reports_denials() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, _) = sandbox_ctx("bg");
            let (out, is_error) = run_tool(
                "bash",
                json!({"command": "echo bg-sandboxed", "background": true}),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            let id = bg_id(&out);
            let (out, _) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
            assert!(out.contains("completed (exit 0)"), "{out}");
            assert!(out.contains("bg-sandboxed"), "{out}");

            let blocked = outside_dir("bg").join("no.txt");
            let (out, _) = run_tool(
                "bash",
                json!({
                    "command": format!("echo hi > {}", blocked.display()),
                    "background": true
                }),
                &ctx,
            )
            .await;
            let id = bg_id(&out);
            let (out, _) = run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
            assert!(out.contains("failed"), "{out}");
            assert!(
                out.ends_with(crate::sandbox::BACKGROUND_DENIAL_HINT),
                "{out}"
            );
        }
    }

    #[tokio::test]
    async fn stop_bash_rejects_every_execution_id_with_a_directed_hint() {
        let ctx = test_ctx(0, "stop-bash-typed-id");
        for (id, hint) in [
            ("agent-1", "use stop_agent {agent_id: \"agent-1\"}"),
            ("program-1", "use stop_program {program_id: \"program-1\"}"),
            (
                "workflow-1",
                "use stop_workflow {workflow_id: \"workflow-1\"}",
            ),
        ] {
            let (output, is_error) = run_tool("stop_bash", json!({"bash_id": id}), &ctx).await;
            assert!(is_error, "{id}: {output}");
            assert!(output.contains(hint), "{id}: {output}");
        }

        let (unknown, unknown_error) = run_tool(
            "stop_bash",
            json!({"bash_id": "bg-1", "agent_id": "agent-1"}),
            &ctx,
        )
        .await;
        assert!(unknown_error);
        assert!(unknown.contains("unknown field `agent_id`"), "{unknown}");
    }

    #[tokio::test]
    async fn unknown_background_ids_error() {
        let ctx = test_ctx(0, "bg-unknown");
        let (out, is_error) = run_tool("bash_output", json!({"bash_id": "bg-99999"}), &ctx).await;
        assert!(is_error);
        assert!(out.contains("no background command"), "{out}");

        let (out, is_error) = run_tool("stop_bash", json!({"bash_id": "bg-99999"}), &ctx).await;
        assert!(is_error);
        assert!(out.contains("no background command"), "{out}");

        let (out, is_error) = run_tool("bash_output", json!({}), &ctx).await;
        assert!(is_error);
        assert!(
            out.contains("missing required string argument 'bash_id'"),
            "{out}"
        );
    }

    /// Plan 265: process creation happens outside the registry lock. A spawn
    /// parked on the gate (the old code parked it while holding the lock) must
    /// leave `running_count` answerable; the timeout is the assertion.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_spawn_does_not_hold_the_registry_lock() {
        let ctx = test_ctx(0, "bg-slow-spawn");
        let command = "printf slow-spawn";
        let gate = super::test_hook::SpawnGate::install(command);

        let running = tokio::spawn({
            let ctx = ctx.clone();
            async move {
                run_tool(
                    "bash",
                    json!({"command": command, "background": true}),
                    &ctx,
                )
                .await
            }
        });
        gate.wait_until_spawning();

        let shells = Arc::clone(&ctx.cfg.background_shells);
        let count = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            tokio::task::spawn_blocking(move || shells.running_count()),
        )
        .await
        .expect("running_count waited for a spawn that was still in flight")
        .unwrap();
        assert_eq!(count, 0, "the shell is not registered yet");

        gate.release();
        let (output, is_error) = running.await.unwrap();
        assert!(!is_error, "{output}");
        let id = bg_id(&output);
        let _ = run_tool("stop_bash", json!({"bash_id": id}), &ctx).await;
        assert_eq!(ctx.cfg.shutdown_background_work(&ctx.ui).await, 0);
    }

    /// A foreground command that outlives `timeout_ms` is not killed: the same
    /// process tree keeps running under the registry, the captured prefix stays
    /// inline, and `bash_output` sees the bytes printed on both sides of the
    /// hand-off in order.
    #[tokio::test]
    async fn a_foreground_timeout_moves_the_command_to_the_background() {
        let (ctx, ui) = recording_ctx("bg-promoted");
        let (out, is_error) = run_tool(
            "bash",
            json!({
                "command": "printf 'promoted-before\\n'; printf 'err-before\\n' 1>&2; \
                            sleep 1; printf 'promoted-after\\n'; printf 'err-after\\n' 1>&2",
                "timeout_ms": 500
            }),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(!out.contains("[timed out after"), "{out}");
        assert!(out.contains("promoted-before"), "{out}");
        assert!(out.contains("err-before"), "{out}");
        assert!(out.contains("continues in the background"), "{out}");
        let id = bg_id(&out);
        {
            let registry = ctx.cfg.background_shells.state.lock().unwrap();
            let shell = registry
                .shells
                .get(&id)
                .expect("promoted shell is registered");
            assert!(matches!(shell.status, BgStatus::Running));
        }

        let (waited, is_error) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_tool(
                "bash_output",
                json!({"bash_id": id, "block": true, "timeout_ms": 5000}),
                &ctx,
            ),
        )
        .await
        .expect("bash_output did not return when the promoted command finished");
        assert!(!is_error, "{waited}");
        assert!(
            waited.contains(&format!("{id}: completed (exit 0)")),
            "{waited}"
        );
        for needle in [
            "promoted-before",
            "err-before",
            "promoted-after",
            "err-after",
        ] {
            assert!(waited.contains(needle), "missing {needle}: {waited}");
        }
        assert!(
            waited.find("promoted-before").unwrap() < waited.find("promoted-after").unwrap(),
            "output order changed: {waited}"
        );

        let updates: Vec<_> = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::BackgroundTaskUpdated(task) if task.id == id => Some(task.status),
                _ => None,
            })
            .collect();
        assert_eq!(
            updates,
            vec![
                BackgroundTaskStatus::Running,
                BackgroundTaskStatus::Completed
            ],
            "promotion must publish the same lifecycle as a native background call"
        );
    }

    /// Everything the promoted process prints after the hand-off goes through
    /// the bounded forwarding channel into the file; more than one channel's
    /// worth of chunks must all arrive, in order.
    #[tokio::test]
    async fn promoted_output_keeps_forwarding_more_than_the_channel_buffer() {
        let ctx = test_ctx(0, "bg-promoted-large");
        let (out, is_error) = run_tool(
            "bash",
            json!({
                "command": "printf 'large-before\\n'; sleep 1; head -c 262144 /dev/zero | tr '\\0' z",
                "timeout_ms": 500
            }),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        let id = bg_id(&out);
        let path = out
            .split("Output is being written to: ")
            .nth(1)
            .and_then(|rest| rest.split(". You will be").next())
            .expect("promoted receipt names the output file")
            .to_string();
        let (waited, is_error) = run_tool(
            "bash_output",
            json!({"bash_id": id, "block": true, "timeout_ms": 5000}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{waited}");
        assert!(waited.contains("completed (exit 0)"), "{waited}");
        let bytes = std::fs::read(&path).expect("promoted output file");
        assert!(bytes.starts_with(b"large-before\n"), "{}", bytes.len());
        assert_eq!(bytes.len(), b"large-before\n".len() + 262_144);
        assert!(
            bytes[b"large-before\n".len()..]
                .iter()
                .all(|byte| *byte == b'z')
        );
    }

    /// 发送一块后保持通道打开，覆盖输出后保持空闲的常驻命令。第一次终止
    /// 模拟 OS 暂时拒绝，第二次必须由 monitor 重试。
    #[cfg(unix)]
    #[tokio::test]
    async fn a_last_chunk_write_failure_kills_the_tree_even_if_the_first_kill_fails() {
        let ctx = test_ctx(0, "bg-writer-error");
        let shells = &ctx.cfg.background_shells;
        let id = "bg-1";
        let output = tempfile::NamedTempFile::new().unwrap();
        let path = output.path().to_path_buf();
        let file = std::fs::File::open(&path).unwrap();
        let (forward, chunks) = tokio::sync::mpsc::channel(1);
        forward.send(b"more".to_vec()).await.unwrap();
        let mut spec =
            kloop_process_spawn::ProcessSpec::new("/bin/sh", std::env::current_dir().unwrap());
        spec.arg("-c");
        spec.arg("sleep 60");
        spec.stdout = kloop_process_spawn::ProcessStdio::Null;
        spec.stderr = kloop_process_spawn::ProcessStdio::Null;
        let child = kloop_process_spawn::spawn_process_tree(spec).unwrap();
        let killer = child.killer();
        let kill = tokio_util::sync::CancellationToken::new();
        let receipt = super::mint_receipt(id, &ctx, &ctx.cfg.effective_workspace()).unwrap();
        let registration = super::ExecutionRegistration::new(Arc::clone(&receipt));
        shells.state.lock().unwrap().shells.insert(
            id.into(),
            super::BgShell {
                receipt,
                command: "sleep 60".into(),
                output_path: path.clone(),
                status: BgStatus::Running,
                kill: kill.clone(),
                stop_reason: Default::default(),
                killer: Some(killer.clone()),
                sandbox: None,
            },
        );
        let attempts = std::cell::Cell::new(0);
        let monitor = super::monitor(
            super::BackgroundMonitor {
                shells: Arc::downgrade(shells),
                registration,
                command: "sleep 60".into(),
                description: String::new(),
                child,
                killer,
                kill,
                output_path: path,
                ui: ctx.ui.clone(),
                inbox: ctx.cfg.inbox.clone(),
                forwarded: Some(super::ForwardedIo {
                    readers: [
                        tokio::spawn(async { Ok(()) }),
                        tokio::spawn(async { Ok(()) }),
                    ],
                    writer: tokio::spawn(super::write_forwarded(file, chunks)),
                }),
            },
            |killer| {
                let attempt = attempts.get() + 1;
                attempts.set(attempt);
                if attempt == 1 {
                    Some("simulated transient termination failure".into())
                } else {
                    super::kill_tree(killer)
                }
            },
        );
        tokio::time::timeout(super::WATCHDOG_INTERVAL * 2, monitor)
            .await
            .expect(
                "writer failure must trigger termination and a retry while the channel is open",
            );
        assert_eq!(attempts.get(), 2);
        assert!(matches!(
            shells.snapshot(id).unwrap().0,
            BgStatus::Failed(reason) if reason.contains("output writer failed")
        ));
        drop(forward);
    }

    /// If the registry closed between the timeout and the hand-off, the command
    /// is killed as before and the model is told it did not continue.
    #[tokio::test]
    async fn a_closed_registry_keeps_a_timed_out_foreground_command_killed() {
        let ctx = test_ctx(0, "bg-promote-closed");
        assert_eq!(
            ctx.cfg
                .background_shells
                .shutdown(std::time::Duration::from_millis(100))
                .await,
            0
        );
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "printf 'closed-before\\n'; sleep 30", "timeout_ms": 100}),
            &ctx,
        )
        .await;
        assert!(is_error, "{out}");
        assert!(out.contains("closed-before"), "{out}");
        assert!(out.contains("[timed out after 100ms]"), "{out}");
        assert!(
            out.contains("could not continue in the background"),
            "{out}"
        );
    }
}
