//! Bash 工具入口、前台执行与共用的 shell 启动配置。

mod background;
#[cfg(test)]
mod testutil;

pub use background::BackgroundShells;
pub(super) use background::bash_output_tool;
pub(super) use background::stop_bash_tool;

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

use super::Builtin;
use super::Interrupted;
use super::ToolCtx;
use super::turn_stopped;
use super::unless_stopped;
use crate::agent::Ui;
use crate::config::Config;
use crate::config::EffectiveWorkspace;
use crate::event::Event;
use crate::permissions::Escalation;
use crate::permissions::EscalationOutcome;
use crate::sandbox;
use crate::sandbox::SandboxPolicy;
use crate::shell_env::MODEL_SHELL_SECRET_ENV;
use crate::shell_env::ShellLoginEnv;
use crate::shell_programs::ShellFlavor;
use crate::shell_programs::ShellProgram;
use kloop_process_spawn::ProcessExit;
use kloop_process_spawn::ProcessSpec;
use kloop_process_spawn::ProcessStdio;

/// Each foreground fd is drained to EOF while retaining at most this many
/// bytes. The final model-visible merge is tighter, matching CC's default
/// inline Bash budget without inheriting its unbounded child-pipe buffering.
/// 截断时落盘给模型回读的也是这部分（plan 272），所以它同时是那个文件的上限：
/// 大 diff 应当一次落全，而不是让模型分段重跑。
const FOREGROUND_STREAM_CAP_BYTES: usize = 1 << 20;
const FOREGROUND_OUTPUT_CAP_CHARS: usize = 30_000;
/// When the merged capture exceeds the inline budget, at least this much of
/// stderr's tail is kept. stdout fills the budget first, so without a reserve a
/// failure reason written to stderr never reached the model at all.
const FOREGROUND_STDERR_TAIL_CHARS: usize = 8_000;
const FOREGROUND_REAP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashInput {
    command: String,
    /// Display-only, same contract as run_agent's: it never reaches the shell.
    /// Declared so `deny_unknown_fields` accepts it; its constraints are checked
    /// in `parse_bash_input`, and a background call carries it into the task's
    /// label so the lifecycle row reads as the model's summary.
    #[serde(default, rename = "description")]
    description: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    background: bool,
}

/// The foreground budget this call runs under: the model's `timeout_ms` when it
/// gave one, else 60s. The one place that number is decided, because the outer
/// per-call deadline has to sit strictly above it — a bound derived from a
/// second reading of the same field would drift away from the one that actually
/// ends the foreground call (by promoting or killing the tree).
///
/// A malformed input parses as the default; the executor rejects it a moment
/// later with a real message, and a deadline is not where that gets reported.
pub(super) fn foreground_timeout(input: &Value) -> Duration {
    let timeout_ms = parse_bash_input(input)
        .ok()
        .and_then(|parsed| parsed.timeout_ms)
        .unwrap_or(DEFAULT_FOREGROUND_TIMEOUT_MS);
    Duration::from_millis(timeout_ms)
}

const DEFAULT_FOREGROUND_TIMEOUT_MS: u64 = 60_000;

/// What a foreground run does when its budget expires. `bash` moves the still
/// running tree into the background registry; plan-mode and scheduled runs keep
/// the old kill semantics, because neither has a model turn that could use the
/// returned background ID.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnForegroundTimeout {
    Kill,
    MoveToBackground,
}

/// The longest foreground budget any tool accepts. Ten minutes is long enough
/// for a slow build and short enough that a stuck command still gives the model
/// an answer; anything longer belongs in `background`.
pub(super) const MAX_TIMEOUT_MS: u64 = 600_000;

/// The one bound both `bash` and `powershell` apply to `timeout_ms`. A zero
/// budget kills the command before its first poll, and an unbounded one lets a
/// single call outlive the turn it belongs to.
pub(super) fn bounded_timeout_ms(timeout_ms: u64, tool: &str) -> Result<u64> {
    if (1..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
        Ok(timeout_ms)
    } else {
        bail!("{tool}: timeout_ms must be between 1 and {MAX_TIMEOUT_MS}")
    }
}

/// Reject a malformed call before it reaches the permission gate.
pub(super) fn validate_input(input: &Value) -> Result<()> {
    parse_bash_input(input).map(drop)
}

#[cfg(test)]
pub(super) fn contract_parse(input: &Value) -> Result<()> {
    parse_bash_input(input).map(|_| ())
}

fn parse_bash_input(input: &Value) -> Result<BashInput> {
    super::optional_display_description(input, "bash")?;
    let mut parsed: BashInput =
        serde_json::from_value(input.clone()).context("bash: invalid input")?;
    // A background call ignores the field, so its value cannot mislead anyone;
    // a foreground call is the one the number actually kills.
    if !parsed.background
        && let Some(timeout_ms) = parsed.timeout_ms
    {
        parsed.timeout_ms = Some(bounded_timeout_ms(timeout_ms, "bash")?);
    }
    Ok(parsed)
}

pub(super) fn scrub_model_shell_env(spec: &mut ProcessSpec) {
    for name in MODEL_SHELL_SECRET_ENV {
        spec.env_remove(*name);
    }
}

const REPLAY_PRELUDE: &str = ". \"$2\" || exit $?; eval 'set --; '\"$1\"";

/// The process spec for the user's shell command, wrapped in the OS sandbox
/// when a policy applies. The env vars are hints only; enforcement is the
/// profile. The shell arguments are [`shell_args`]'s business.
fn shell_spec(
    command: &str,
    cwd: &Path,
    sandbox: Option<&SandboxPolicy>,
    bash: &ShellProgram,
    login_env: &ShellLoginEnv,
    ui: &dyn Ui,
) -> ProcessSpec {
    shell_spec_tagged(
        command,
        cwd,
        sandbox.map(Seatbelt::Workspace),
        None,
        bash,
        login_env,
        ui,
    )
}

#[derive(Clone, Copy)]
enum Seatbelt<'a> {
    Workspace(&'a SandboxPolicy),
    Plan(&'a SandboxPolicy),
}

impl Seatbelt<'_> {
    fn network_disabled(self) -> bool {
        match self {
            Self::Workspace(policy) => !policy.allow_network,
            Self::Plan(_) => true,
        }
    }
}

/// [`shell_spec`] whose profile marks every refusal with `tag`, for a run whose
/// denials are read back from the system log (plan 283 stage 2a).
fn shell_spec_tagged(
    command: &str,
    cwd: &Path,
    sandbox: Option<Seatbelt<'_>>,
    tag: Option<&str>,
    bash: &ShellProgram,
    login_env: &ShellLoginEnv,
    ui: &dyn Ui,
) -> ProcessSpec {
    let shell_args = shell_args(bash, command, login_env, ui);
    let shell = bash.executable.as_os_str();
    let (program, args) = match sandbox {
        Some(Seatbelt::Workspace(policy)) => {
            sandbox::seatbelt_command(policy, tag, shell, &shell_args)
        }
        Some(Seatbelt::Plan(policy)) => {
            sandbox::plan_seatbelt_command(policy, tag, shell, &shell_args)
        }
        None => (bash.executable.clone(), shell_args),
    };
    let mut spec = ProcessSpec::new(program, cwd);
    #[cfg(windows)]
    spec.require_windows_descendant_debugging();
    spec.args = args;
    if let Some(sandbox) = sandbox {
        spec.env("KLOOP_SANDBOX", "seatbelt");
        if sandbox.network_disabled() {
            spec.env("KLOOP_SANDBOX_NETWORK_DISABLED", "1");
        }
    }
    // Provider/search credentials belong to the parent process, never to a
    // model-controlled shell — the capture is filtered the same way, so this
    // stays the single place the removal is stated.
    scrub_model_shell_env(&mut spec);
    login_env.apply(&mut spec);
    spec
}

/// The arguments one command is run with.
///
/// A capture is replayed by the shell itself. `-f` suppresses every startup file
/// **except** `/etc/zshenv`, which zsh documents as unavoidable ("commands are
/// first read from /etc/zshenv; this cannot be overridden"), so a fixed prelude
/// re-applies the capture after it and only then runs the command. The command
/// arrives as `$1`, so it never has to be quoted into a script. Without a
/// capture the shell stays `-lc`, which is the old behavior.
fn shell_args(
    bash: &ShellProgram,
    command: &str,
    login_env: &ShellLoginEnv,
    ui: &dyn Ui,
) -> Vec<OsString> {
    if login_env.is_isolated() {
        let mut args: Vec<OsString> = Vec::with_capacity(3);
        if bash.flavor == ShellFlavor::Zsh {
            args.push("-f".into());
        }
        args.push("-c".into());
        args.push(command.into());
        return args;
    }
    let replay_path = match login_env.replay_path_for_use() {
        Ok(Some(path)) => path,
        Ok(None) => return vec!["-lc".into(), command.into()],
        Err(error) => {
            ui.emit(&Event::Note(format!(
                "warning: could not prepare the login environment replay file ({error}); \
                 this command will use a login shell (-lc); later commands will retry"
            )));
            return vec!["-lc".into(), command.into()];
        }
    };
    let mut args: Vec<OsString> = Vec::with_capacity(6);
    if bash.flavor == ShellFlavor::Zsh {
        args.push("-f".into());
    }
    args.push("-c".into());
    args.push(REPLAY_PRELUDE.into());
    // `$0`, so the command sees what `-c` would have given it.
    args.push(bash.executable.clone().into_os_string());
    args.push(command.into());
    args.push(replay_path.into_os_string());
    args
}

pub(super) fn execution_context<'a>(
    name: &str,
    workspace: &'a EffectiveWorkspace,
    config: &'a Config,
) -> sandbox::ExecutionContext<'a> {
    if name != "bash" {
        return sandbox::ExecutionContext::sandboxed(None);
    }
    sandbox::ExecutionContext::sandboxed(workspace.sandbox.as_deref())
        .with_shell_home(replayed_home(&config.shell_login_env))
        .with_shell_flavor(
            config
                .shell_programs
                .bash
                .as_ref()
                .map(|shell| shell.flavor),
        )
}

pub(super) fn replayed_home(login_env: &ShellLoginEnv) -> Option<&str> {
    // 回放失败会退回登录 shell，其启动文件可以改变环境，不能拿父进程的 HOME 猜。
    login_env.replay_path_for_use().ok().flatten()?;
    if login_env.get("IFS").is_some_and(|ifs| ifs != " \t\n") {
        return None;
    }
    login_env.get("HOME")
}

#[derive(Debug)]
pub(super) struct BashToolOutput {
    pub(super) text: String,
    /// The foreground process outlived its budget and is now owned by the
    /// background registry. Dispatch must not discard this result on turn
    /// cancellation: the receipt is the only handle to a still-running tree.
    pub(super) handoff: bool,
}

pub(super) async fn bash_tool(
    input: &Value,
    ctx: &ToolCtx,
    workspace: &EffectiveWorkspace,
    verdict: &crate::permissions::Verdict,
    facts: Option<&crate::shell::BashFacts>,
) -> Result<BashToolOutput> {
    // A Program has no bash_output/stop_bash, and a restricted sub-agent may
    // have `bash` without them. A promoted shell would then be unobservable.
    let on_timeout = if ctx.from_program || !background_controls_available(ctx, workspace) {
        OnForegroundTimeout::Kill
    } else {
        OnForegroundTimeout::MoveToBackground
    };
    bash_tool_with_timeout(input, ctx, workspace, verdict, facts, on_timeout).await
}

/// Whether this caller can actually use the two tools that observe and stop a
/// background shell. Check static restrictions without prompting for future calls.
fn background_controls_available(ctx: &ToolCtx, workspace: &EffectiveWorkspace) -> bool {
    [Builtin::BashOutput, Builtin::StopBash]
        .into_iter()
        .all(|tool| {
            crate::agent_type::tool_available(ctx.cfg.tool_allowlist.as_deref(), tool.name())
                && tool
                    .unoffered(ctx.depth, ctx.cfg.surface, &ctx.cfg.shell_programs)
                    .is_none()
                && !workspace.permissions.tool_is_denied(tool.name())
        })
}

pub(in crate::tools) async fn bash_tool_with_timeout(
    input: &Value,
    ctx: &ToolCtx,
    workspace: &EffectiveWorkspace,
    verdict: &crate::permissions::Verdict,
    facts: Option<&crate::shell::BashFacts>,
    on_timeout: OnForegroundTimeout,
) -> Result<BashToolOutput> {
    let parsed = parse_bash_input(input)?;
    let command = parsed.command.as_str();
    let bash = ctx
        .cfg
        .shell_programs
        .bash
        .as_ref()
        .context("bash: Git for Windows Bash is unavailable in this session")?;
    // The gate already decided containment from the same facts; execution
    // takes it as written. `Escalated` is remembered consent to stay uncontained.
    let sandbox = sandbox_for(verdict, workspace);
    let cwd = workspace.cwd.clone();
    if parsed.background {
        // The gate refuses background Bash in plan mode; keep the executor from
        // starting one uncontained if a future caller skips that gate.
        if verdict.sandbox == crate::permissions::SandboxPlan::PlanReadOnly {
            bail!(sandbox::PLAN_SANDBOX_UNAVAILABLE);
        }
        // No timeout in background mode; the watchdog and stop_bash are the
        // safety net.
        return ctx
            .cfg
            .background_shells
            .spawn_background(
                &parsed,
                &cwd,
                sandbox.as_deref(),
                bash,
                ctx,
                workspace,
                verdict,
                facts,
            )
            .map(|text| BashToolOutput {
                text,
                handoff: false,
            });
    }
    run_foreground_bash(
        command,
        parsed.description.as_deref(),
        parsed.timeout_ms,
        sandbox,
        ctx,
        workspace,
        verdict,
        facts,
        on_timeout,
    )
    .await
    .map(|run| BashToolOutput {
        text: run.text,
        handoff: run.promoted,
    })
}

/// The executor's whole sandbox decision: the gate's plan, read verbatim.
pub(super) fn sandbox_for(
    verdict: &crate::permissions::Verdict,
    workspace: &EffectiveWorkspace,
) -> Option<Arc<SandboxPolicy>> {
    match verdict.sandbox {
        crate::permissions::SandboxPlan::Contained if verdict.grants.is_empty() => {
            workspace.sandbox.clone()
        }
        // Consents already given widen the sandbox for this call (plan 283).
        crate::permissions::SandboxPlan::Contained => workspace
            .sandbox
            .as_ref()
            .map(|policy| Arc::new(policy.with_grants(&verdict.grants))),
        crate::permissions::SandboxPlan::None
        | crate::permissions::SandboxPlan::Escalated
        | crate::permissions::SandboxPlan::PlanReadOnly => None,
    }
}

/// Whether a zero exit status may hide the failure the sandbox caused. bash
/// reports only the last command's status, so in `make test 2>&1 | tail -20`
/// or `make install; echo done` the part that did the work can be denied while
/// the call still exits 0 — and, with no way out of the sandbox but the
/// escalation (plan 283), that run would end there. Only when the last command
/// is read-only (it is not what the sandbox stopped) and something before it
/// had an effect or a redirect writes.
pub(super) fn status_may_be_masked(command: &str, facts: Option<&crate::shell::BashFacts>) -> bool {
    let computed;
    let facts = match facts {
        Some(facts) => facts,
        None => {
            computed = crate::shell::analyze_bash_facts(command);
            &computed
        }
    };
    let read_only = |command: &crate::shell::CommandFact| {
        command
            .argv()
            .is_some_and(|argv| crate::shell::argv_is_readonly(&argv))
    };
    let Some((status, wrappers)) = status_command(&facts.commands) else {
        return false;
    };
    read_only(&facts.commands[status])
        && (facts.commands.iter().enumerate().any(|(index, command)| {
            index != status && !wrappers.contains(&index) && !read_only(command)
        }) || facts
            .redirects
            .iter()
            .any(|redirect| redirect.direction == crate::shell::Direction::Write))
}

/// The command whose exit status the shell reports, as an index into the
/// analysis' command list, plus the `-c` wrappers it passes through. The list
/// is not in execution order: a wrapper's own script is analysed first, so
/// `sh -c 'touch x | tail -5'` lists `touch`, `tail`, then `sh`, with the inner
/// two one `script_depth` deeper. A last entry preceded by deeper commands is
/// such a wrapper, and its status is its script's.
fn status_command(commands: &[crate::shell::CommandFact]) -> Option<(usize, Vec<usize>)> {
    let mut wrappers = Vec::new();
    let (mut start, mut end) = (0, commands.len());
    loop {
        let last = end.checked_sub(1).filter(|last| *last >= start)?;
        let depth = commands[last].context.script_depth;
        let inner_start = commands[start..last]
            .iter()
            .rposition(|command| command.context.script_depth <= depth)
            .map_or(start, |offset| start + offset + 1);
        if inner_start == last {
            return Some((last, wrappers));
        }
        wrappers.push(last);
        (start, end) = (inner_start, last);
    }
}

/// What the sandbox refused in a run that failed (or whose zero may be
/// masked), if anything. When the system log was watched it is the witness of
/// a failure: its events name the operation and the path, and a failure that
/// logged nothing relevant was not the sandbox's doing, whatever words the
/// output happens to contain — a test named `sandbox_…`, a resolver named in a
/// log. A masked zero is different: a run can be refused on purpose and still
/// succeed (a test that expects `PermissionError` and catches it), so the log
/// alone never says the work failed. Only when the output itself shows the
/// failure — the OS's own refusal text — is it judged, and then the log, if
/// watched, says precisely what was refused. A nested `sandbox-exec` is read
/// off the output either way: its refusal is a built-in one the per-call marker
/// does not reach. Without a watch a failure gets the keyword classifier.
/// `Some(None)` means the watch ran and found no relevant evidence.
fn judge_denial(
    output: &ForegroundOutput,
    logged: Option<Option<sandbox::SandboxDenial>>,
    network_disabled: bool,
) -> Option<sandbox::SandboxDenial> {
    let text = captured_text(output);
    if let Some(nested) = sandbox::nested_sandbox_denial(&text) {
        return Some(nested);
    }
    if output.success() {
        let shown = sandbox::classify_masked_denial(&text, network_disabled)?;
        return Some(logged.flatten().unwrap_or(shown));
    }
    match logged {
        Some(evidence) => {
            evidence.or_else(|| sandbox::classify_masked_denial(&text, network_disabled))
        }
        None => sandbox::classify_sandbox_denial(output.code(), &text, network_disabled),
    }
}

/// What one foreground run left behind: the model-facing text, and whether the
/// command that produced it (the escalated re-run, when there was one)
/// succeeded. A scheduled check needs the second without parsing the first, and
/// a `/goal` check the exit status and the raw output too.
pub(crate) struct ForegroundRun {
    pub(crate) text: String,
    pub(crate) success: bool,
    /// The sandbox refused something in the run `text` shows, and nobody let it
    /// through: its status may be the sandbox's doing, not the command's.
    pub(crate) sandbox_blocked: bool,
    pub(super) output: ForegroundOutput,
    /// The command was promoted to the background registry; `text` is the
    /// receipt that dispatch must preserve across cancellation.
    pub(crate) promoted: bool,
}

/// Everything a timeout needs to hand a live foreground run to the background
/// registry. The shell process, its pipes, and its sandbox are unchanged; only
/// the output sink and the completion watcher move.
pub(super) struct Promotion<'a> {
    pub(super) shells: &'a Arc<BackgroundShells>,
    pub(super) ctx: &'a ToolCtx,
    pub(super) workspace: &'a EffectiveWorkspace,
    pub(super) sandbox: Option<&'a SandboxPolicy>,
    pub(super) protection: crate::permissions::Protection,
    pub(super) facts: Option<&'a crate::shell::BashFacts>,
    pub(super) command: &'a str,
    pub(super) description: &'a str,
    pub(super) timeout_ms: u64,
}

/// A foreground command that outlived its budget and now belongs to the
/// background registry. `id` and `path` are what the model uses to wait for it.
#[derive(Debug)]
pub(super) struct PromotedShell {
    pub(super) id: String,
    pub(super) path: std::path::PathBuf,
    pub(super) timeout_ms: u64,
}

/// The captured prefix of a promoted run, plus the receipt. The prefix is what
/// the model sees inline; the same bytes begin the background output file.
pub(super) struct PromotionSnapshot {
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) omitted_bytes: usize,
    pub(super) shell: PromotedShell,
}

/// The foreground half of [`bash_tool`], after input parsing and the sandbox
/// choice: run, then handle a sandbox denial (escalate or annotate).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_foreground_bash(
    command: &str,
    description: Option<&str>,
    timeout_ms: Option<u64>,
    sandbox: Option<Arc<SandboxPolicy>>,
    ctx: &ToolCtx,
    workspace: &EffectiveWorkspace,
    verdict: &crate::permissions::Verdict,
    facts: Option<&crate::shell::BashFacts>,
    on_timeout: OnForegroundTimeout,
) -> Result<ForegroundRun> {
    let cwd = workspace.cwd.clone();
    let bash = ctx
        .cfg
        .shell_programs
        .bash
        .as_ref()
        .context("bash: Git for Windows Bash is unavailable in this session")?;
    if ctx.cancel.is_cancelled() {
        bail!(Interrupted::default());
    }
    let timeout_ms = timeout_ms.unwrap_or(DEFAULT_FOREGROUND_TIMEOUT_MS);
    let description = description.unwrap_or("");
    // Plan mode may allow a statically read-only command with no workspace
    // sandbox at all (SandboxPlan::None), so the PlanReadOnly branch below is
    // not enough: plan mode must never leave background work running.
    let on_timeout = if workspace.permissions.mode() == crate::permissions::Mode::Plan {
        OnForegroundTimeout::Kill
    } else {
        on_timeout
    };
    if verdict.sandbox == crate::permissions::SandboxPlan::PlanReadOnly {
        let policy = workspace
            .sandbox
            .as_deref()
            .context(sandbox::PLAN_SANDBOX_UNAVAILABLE)?;
        let attempt = contained_attempt(
            command,
            &cwd,
            Some(Seatbelt::Plan(policy)),
            bash,
            timeout_ms,
            ctx,
            verdict.protection,
            facts,
            None,
        )
        .await?;
        let mut text = format_output(&attempt.output, Some(&ctx.cfg.offload_dir));
        let success = attempt.output.success() && attempt.denial.is_none();
        // The hint explains a refusal the sandbox actually made; an ordinary
        // non-zero exit (no matches, a false test) is the command's own result.
        if attempt.denial.is_some() {
            text.push_str(sandbox::PLAN_SANDBOX_HINT);
        }
        return Ok(ForegroundRun {
            text,
            success,
            sandbox_blocked: attempt.denial.is_some(),
            promoted: attempt.output.promoted.is_some(),
            output: attempt.output,
        });
    }
    // A remembered escalation is consent to run this command uncontained, so
    // the contained attempt is skipped rather than run and thrown away. The
    // gate decided that once; the contained run is the expensive half — the
    // run that compiles the test binary, binds the port, and only then
    // discovers it may not.
    let remembered_escalation = verdict.sandbox == crate::permissions::SandboxPlan::Escalated;
    if verdict.protection == crate::permissions::Protection::Required && sandbox.is_none() {
        bail!(sandbox::PROTECTION_REQUIRED);
    }
    let run = |policy: Option<Arc<SandboxPolicy>>| {
        let cwd = cwd.clone();
        async move {
            let promotion =
                (on_timeout == OnForegroundTimeout::MoveToBackground).then(|| Promotion {
                    shells: &ctx.cfg.background_shells,
                    ctx,
                    workspace,
                    sandbox: policy.as_deref(),
                    protection: verdict.protection,
                    facts,
                    command,
                    description,
                    timeout_ms,
                });
            contained_attempt(
                command,
                &cwd,
                policy.as_deref().map(Seatbelt::Workspace),
                bash,
                timeout_ms,
                ctx,
                verdict.protection,
                facts,
                promotion.as_ref(),
            )
            .await
        }
    };
    let mut policy = sandbox;
    let mut attempt = run(policy.clone()).await?;
    if remembered_escalation {
        return Ok(ForegroundRun {
            text: format!(
                "{}{}",
                sandbox::REMEMBERED_ESCALATION_PREFIX,
                format_output(&attempt.output, Some(&ctx.cfg.offload_dir))
            ),
            success: attempt.output.success(),
            sandbox_blocked: false,
            promoted: attempt.output.promoted.is_some(),
            output: attempt.output,
        });
    }

    // 沙箱内这次的结果确实要交给模型时才格式化并落盘：升级获批会换成重跑的结果，
    // 先落盘的话第一次的全文就成了无人引用的文件。
    let mut hint = None;
    // Each widening of the sandbox re-runs the command; the result says why.
    let mut widened = String::new();
    let mut widenings = 0;
    while let Some(denial) = attempt.denial.take() {
        if verdict.protection == crate::permissions::Protection::Required {
            hint = Some(sandbox::PROTECTION_REQUIRED);
            break;
        }
        if denial.kind == sandbox::DenialKind::Read {
            hint = Some(sandbox::PROTECTED_READ_DENIED);
            break;
        }
        // The network or a directory: widen the sandbox by exactly that and
        // run again inside it (plan 283 stage 2b). A command that then runs
        // into the other one is asked again, a bounded number of times.
        let request = policy
            .as_deref()
            .filter(|_| widenings < MAX_WIDENINGS)
            .and_then(|policy| capability_request(&denial, policy, command, facts));
        if let (Some(request), Some(current)) = (request, policy.clone()) {
            let Some(escalation) = ask_escalation(
                ctx,
                workspace
                    .permissions
                    .escalate_capability(command, &denial, &request, ctx.depth),
            )
            .await?
            else {
                hint = Some(sandbox::RERUN_STOPPED);
                break;
            };
            match escalation.outcome {
                EscalationOutcome::Approved(approval) => {
                    widened.push_str(&sandbox::widened_prefix(
                        &denial,
                        approval,
                        &escalation.grants,
                    ));
                    policy = Some(Arc::new(current.with_grants(&escalation.grants)));
                    widenings += 1;
                    attempt = run(policy.clone()).await?;
                    continue;
                }
                EscalationOutcome::Declined => hint = Some(sandbox::CAPABILITY_DECLINED),
                EscalationOutcome::Stopped => hint = Some(sandbox::CAPABILITY_STOPPED),
                EscalationOutcome::NotAttempted => hint = Some(sandbox::DENIAL_HINT),
            }
            break;
        }
        // The code-level escalation loop (codex's retry-on-denial): ask once,
        // and on approval re-run the command unsandboxed. The model has no way
        // out of the sandbox of its own (plan 283).
        let Some(escalation) = ask_escalation(
            ctx,
            workspace.permissions.escalate_sandbox_with_facts(
                command,
                Some(&denial),
                ctx.depth,
                facts,
            ),
        )
        .await?
        else {
            hint = Some(sandbox::RERUN_STOPPED);
            break;
        };
        match escalation.outcome {
            EscalationOutcome::Approved(approval) => {
                let raw = run(None).await?.output;
                // What the sandbox refused is the only record of why this ran
                // uncontained, and the sandboxed output is about to be dropped
                // for the unsandboxed one. Carrying the line keeps the
                // escalation attributable after the fact.
                return Ok(ForegroundRun {
                    text: format!(
                        "{widened}{}{}",
                        sandbox::escalated_prefix(&denial, approval),
                        format_output(&raw, Some(&ctx.cfg.offload_dir))
                    ),
                    success: raw.success(),
                    sandbox_blocked: false,
                    promoted: raw.promoted.is_some(),
                    output: raw,
                });
            }
            EscalationOutcome::Declined => hint = Some(sandbox::ESCALATION_DECLINED),
            EscalationOutcome::Stopped => hint = Some(sandbox::ESCALATION_STOPPED),
            EscalationOutcome::NotAttempted => hint = Some(sandbox::DENIAL_HINT),
        }
        break;
    }
    let success = attempt.output.success();
    let mut text = format!(
        "{widened}{}",
        format_output(&attempt.output, Some(&ctx.cfg.offload_dir))
    );
    if let Some(hint) = hint {
        text.push_str(hint);
    }
    let promoted = attempt.output.promoted.is_some();
    Ok(ForegroundRun {
        text,
        success,
        sandbox_blocked: hint.is_some(),
        promoted,
        output: attempt.output,
    })
}

/// How many times one call may widen its sandbox before a further refusal goes
/// to the full escalation instead.
const MAX_WIDENINGS: usize = 3;

/// One run of the command — contained when `policy` is given — and what the
/// sandbox refused in it, if anything.
struct Attempt {
    output: ForegroundOutput,
    denial: Option<sandbox::SandboxDenial>,
}

#[allow(clippy::too_many_arguments)]
async fn contained_attempt(
    command: &str,
    cwd: &Path,
    policy: Option<Seatbelt<'_>>,
    bash: &ShellProgram,
    timeout_ms: u64,
    ctx: &ToolCtx,
    protection: crate::permissions::Protection,
    facts: Option<&crate::shell::BashFacts>,
    promotion: Option<&Promotion<'_>>,
) -> Result<Attempt> {
    // A contained run marks its refusals and the system log is watched for
    // them while it runs: what was refused, and on which path, is read from
    // the kernel instead of guessed from the output (plan 283 stage 2a).
    let tag = policy.and_then(|_| sandbox::fresh_tag());
    let watch = match &tag {
        Some(tag) => sandbox::DenialWatch::start(tag).await,
        None => None,
    };
    let output = run_foreground(
        command,
        cwd,
        policy,
        tag.as_deref(),
        bash,
        timeout_ms,
        ctx,
        protection,
        promotion,
    )
    .await?;
    if output.promoted.is_some() {
        // The process is alive and no longer this call's to judge: there is no
        // exit status to classify and a denial may still arrive later. Stop the
        // log watch so it does not outlive the attempt.
        if let Some(watch) = watch {
            let _ = watch.finish().await;
        }
        return Ok(Attempt {
            output,
            denial: None,
        });
    }
    fail_if_timed_out(&output, Some(&ctx.cfg.offload_dir))?;
    // Only a failure — or a zero a pipe or `;` may have masked — is judged; a
    // success that logged a refusal coped with it on its own. 判定看完整捕获的
    // 输出而不是内联文本：stdout 超过内联上限时，stderr 里的拒绝行会被截掉。
    let candidate = !output.success() || (policy.is_some() && status_may_be_masked(command, facts));
    let logged = match watch {
        Some(watch) if candidate => Some(watch.finish().await),
        _ => None,
    };
    let denial = policy
        .filter(|_| candidate)
        .and_then(|policy| judge_denial(&output, logged, policy.network_disabled()));
    Ok(Attempt { output, denial })
}

/// Put an escalation question while the call can still be stopped. `None` means
/// another call's No got in first — before an answer, or before an approval
/// could be acted on — so the sandboxed failure stands and nothing is re-run.
/// Cancelling the turn itself withdraws the prompt too, but ends the call as
/// interrupted rather than let the stale failure read as an answer. A No
/// answered here has stopped the turn by the time this returns.
async fn ask_escalation(
    ctx: &ToolCtx,
    asking: impl std::future::Future<Output = Escalation>,
) -> Result<Option<Escalation>> {
    let Some(escalation) = unless_stopped(ctx, asking).await? else {
        return Ok(None);
    };
    // A No stops the turn before the wait for the session file, or a sibling
    // acknowledged first would still start.
    if escalation.outcome == EscalationOutcome::Stopped {
        ctx.stop.cancel();
    }
    ctx.journal_approval(escalation.approval.clone()).await;
    if let Some(notice) = &escalation.notice {
        ctx.ui.emit(&Event::Note(notice.message.clone()));
    }
    // A re-run is a new process, and the wait above may have let a signal in.
    if matches!(escalation.outcome, EscalationOutcome::Approved(_)) && turn_stopped(ctx)? {
        return Ok(None);
    }
    Ok(Some(escalation))
}

/// The sandbox widening that would answer this refusal, if one can: the
/// network, or directories that cover every refused write — a known tool
/// cache's root, else the parent (plan 287). `None` sends
/// the refusal to the full escalation.
fn capability_request(
    denial: &sandbox::SandboxDenial,
    policy: &SandboxPolicy,
    command: &str,
    facts: Option<&crate::shell::BashFacts>,
) -> Option<crate::permissions::CapabilityRequest> {
    match denial.kind {
        sandbox::DenialKind::Network if !policy.allow_network => {
            let computed;
            let facts = match facts {
                Some(facts) => facts,
                None => {
                    computed = crate::shell::analyze_bash_facts(command);
                    &computed
                }
            };
            Some(crate::permissions::CapabilityRequest::Network {
                programs: facts
                    .analysis
                    .commands()
                    .and_then(crate::permissions::network_programs)
                    .filter(|programs| !programs.is_empty()),
            })
        }
        sandbox::DenialKind::Write => {
            crate::permissions::proposed_write_dirs(&denial.writes, policy)
                .map(|dirs| crate::permissions::CapabilityRequest::Write { dirs })
        }
        sandbox::DenialKind::Network
        | sandbox::DenialKind::Read
        | sandbox::DenialKind::Nested
        | sandbox::DenialKind::Unclassified => None,
    }
}

/// One foreground shell run. The root is awaited independently from pipe EOF:
/// once it exits, residual tree members are killed before readers are joined.
#[allow(clippy::too_many_arguments)]
async fn run_foreground(
    command: &str,
    cwd: &Path,
    sandbox: Option<Seatbelt<'_>>,
    tag: Option<&str>,
    bash: &ShellProgram,
    timeout_ms: u64,
    ctx: &ToolCtx,
    protection: crate::permissions::Protection,
    promotion: Option<&Promotion<'_>>,
) -> Result<ForegroundOutput> {
    // Per-launch invariant: the one protection judgment came from the gate, and
    // an uncontained launch may not be the way around it.
    if protection == crate::permissions::Protection::Required && sandbox.is_none() {
        bail!(sandbox::PROTECTION_REQUIRED);
    }
    let spec = shell_spec_tagged(
        command,
        cwd,
        sandbox,
        tag,
        bash,
        &ctx.cfg.shell_login_env,
        ctx.ui.as_ref(),
    );
    run_process_foreground_inner(spec, timeout_ms, &ctx.cancel, "bash", promotion).await
}

/// Create a foreground process tree without blocking an async worker: on
/// Windows `CreateProcessW` under the descendant debugger waits for startup and
/// the process-creation gate, which can stall concurrent bash, hook, and MCP
/// spawns (plan 326). The process-spawn layer checks `cancel_if` after taking
/// the creation gate and before resuming the child, so a future dropped by any
/// caller — skill injections, scheduled checks, dispatcher cancellation — cannot
/// leave a detached task that starts a shell afterwards. Background spawning
/// stays synchronous for the same reason.
pub(super) async fn spawn_process_tree(
    mut spec: ProcessSpec,
    cancel: &CancellationToken,
) -> std::io::Result<kloop_process_spawn::ProcessTreeChild> {
    /// Sets `abandoned` only when the caller's future is dropped before the
    /// spawn finishes; `disarm` hands ownership to the caller and stops the
    /// debugger loop from treating creation-time cancellation as ongoing
    /// (a promoted background shell must survive the original turn's cancel).
    struct CreationGuard {
        abandoned: Arc<AtomicBool>,
        active: Arc<AtomicBool>,
        armed: bool,
    }

    impl CreationGuard {
        fn disarm(&mut self) {
            self.active.store(false, Ordering::Release);
            self.armed = false;
        }
    }

    impl Drop for CreationGuard {
        fn drop(&mut self) {
            if self.armed {
                self.abandoned.store(true, Ordering::Release);
            }
        }
    }

    let abandoned = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&abandoned);
    let owned = Arc::clone(&active);
    let token = cancel.clone();
    spec.cancel_if(move || {
        owned.load(Ordering::Acquire) && (flag.load(Ordering::Acquire) || token.is_cancelled())
    });
    let mut guard = CreationGuard {
        abandoned: Arc::clone(&abandoned),
        active: Arc::clone(&active),
        armed: true,
    };
    #[cfg(windows)]
    let result =
        match tokio::task::spawn_blocking(move || kloop_process_spawn::spawn_process_tree(spec))
            .await
        {
            Ok(result) => result,
            Err(error) => Err(std::io::Error::other(format!(
                "process spawn task failed: {error}"
            ))),
        };
    #[cfg(not(windows))]
    let result = kloop_process_spawn::spawn_process_tree(spec);
    guard.disarm();
    result
}

/// The non-promoting entry point: PowerShell and tests keep the old semantics,
/// where the budget expiring kills the tree.
pub(super) async fn run_process_foreground(
    spec: ProcessSpec,
    timeout_ms: u64,
    cancel: &CancellationToken,
    tool: &'static str,
) -> Result<ForegroundOutput> {
    run_process_foreground_inner(spec, timeout_ms, cancel, tool, None).await
}

async fn run_process_foreground_inner(
    mut spec: ProcessSpec,
    timeout_ms: u64,
    cancel: &CancellationToken,
    tool: &'static str,
    promotion: Option<&Promotion<'_>>,
) -> Result<ForegroundOutput> {
    // 审批与 spawn 之间也可能收到取消；此时进程还没出现，不能再 spawn 后再杀。
    if cancel.is_cancelled() {
        bail!(Interrupted::default());
    }
    spec.stdin = ProcessStdio::Null;
    spec.stdout = ProcessStdio::Pipe;
    spec.stderr = ProcessStdio::Pipe;
    let mut child = match spawn_process_tree(spec, cancel).await {
        Ok(child) => child,
        Err(_) if cancel.is_cancelled() => bail!(Interrupted::default()),
        Err(error) => {
            return Err(error).with_context(|| format!("{tool}: failed to spawn shell"));
        }
    };
    let killer = child.killer();
    let stdout = child
        .take_stdout()
        .with_context(|| format!("{tool}: stdout pipe missing"))?;
    let stderr = child
        .take_stderr()
        .with_context(|| format!("{tool}: stderr pipe missing"))?;
    // The readers own only the read; the bytes land in shared buffers. A pipe
    // that outlives the process tree therefore still leaves everything that had
    // arrived available to the caller instead of being lost with the aborted
    // task.
    let stdout_capture = Arc::new(Mutex::new(BoundedStream::default()));
    let stderr_capture = Arc::new(Mutex::new(BoundedStream::default()));
    let stdout_task = tokio::spawn(read_bounded_stream(stdout, Arc::clone(&stdout_capture)));
    let stderr_task = tokio::spawn(read_bounded_stream(stderr, Arc::clone(&stderr_capture)));

    enum Completion {
        Finished(std::io::Result<ProcessExit>),
        TimedOut,
        Cancelled,
    }
    let completion = {
        let wait = child.wait();
        tokio::pin!(wait);
        let timeout = tokio::time::sleep(Duration::from_millis(timeout_ms));
        tokio::pin!(timeout);
        tokio::select! {
            biased;
            result = &mut wait => Completion::Finished(result),
            _ = cancel.cancelled() => Completion::Cancelled,
            _ = &mut timeout => Completion::TimedOut,
        }
    };

    match completion {
        Completion::Finished(status) => {
            let status = status.with_context(|| format!("{tool}: failed to wait for shell"))?;
            child
                .cleanup_after_exit(FOREGROUND_REAP_TIMEOUT)
                .await
                .with_context(|| format!("{tool}: failed to clean residual process tree"))?;
            let pipe_stalled = finish_foreground_readers(stdout_task, stderr_task, tool).await?;
            Ok(assemble_output(
                status,
                None,
                &stdout_capture,
                &stderr_capture,
                pipe_stalled,
            ))
        }
        Completion::TimedOut => {
            // A foreground command that outlived its budget is not a failure
            // when it can keep running: hand the live tree to the background
            // registry so the model can wait for the result it already paid
            // for. The process, its sandbox, and its pipes are unchanged.
            let mut promotion_error = None;
            if let Some(promotion) = promotion {
                match promotion.shells.prepare_promotion(
                    promotion,
                    &stdout_capture,
                    &stderr_capture,
                    &killer,
                ) {
                    Ok(prepared) => {
                        let snapshot = promotion.shells.commit_promotion(
                            prepared,
                            child,
                            stdout_task,
                            stderr_task,
                        );
                        return Ok(ForegroundOutput {
                            status: None,
                            stdout: snapshot.stdout,
                            stderr: snapshot.stderr,
                            omitted_bytes: snapshot.omitted_bytes,
                            timed_out: None,
                            promoted: Some(snapshot.shell),
                            promotion_error: None,
                            pipe_stalled: false,
                        });
                    }
                    Err(error) => promotion_error = Some(format!("{error:#}")),
                }
            }
            let cleanup = child
                .terminate_and_wait(FOREGROUND_REAP_TIMEOUT)
                .await
                .with_context(|| format!("{tool}: failed to terminate timed-out process tree"));
            let drained = finish_foreground_readers(stdout_task, stderr_task, tool).await;
            let status = cleanup?;
            // What the command printed before it was killed is the only clue to
            // where it got stuck; the caller renders it next to the timeout.
            let mut output = assemble_output(
                status,
                Some(timeout_ms),
                &stdout_capture,
                &stderr_capture,
                drained?,
            );
            output.promotion_error = promotion_error;
            Ok(output)
        }
        Completion::Cancelled => {
            let cleanup = child
                .terminate_and_wait(FOREGROUND_REAP_TIMEOUT)
                .await
                .with_context(|| format!("{tool}: failed to terminate interrupted process tree"));
            let drained = finish_foreground_readers(stdout_task, stderr_task, tool).await;
            cleanup?;
            drained?;
            // Deliberately drops the partial output: the dispatcher answers an
            // interrupted call with its own text, by how far the call got.
            bail!(Interrupted::default())
        }
    }
}

#[derive(Debug)]
pub(super) struct ForegroundOutput {
    /// None only when the live tree was moved to the background; there is no
    /// exit status to report and none should be invented.
    status: Option<ProcessExit>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    omitted_bytes: usize,
    /// The command was killed at its budget; `status` is the kill, not an exit.
    timed_out: Option<u64>,
    /// The tree outlived its budget and continues under the background
    /// registry, which owns its output and completion from here.
    promoted: Option<PromotedShell>,
    /// Moving the tree failed and it was killed as before. The error is shown
    /// next to the timeout so the model knows the work did not continue.
    promotion_error: Option<String>,
    /// The tree was cleaned up but a pipe writer outside it kept the readers
    /// from reaching EOF inside the reap bound.
    pipe_stalled: bool,
}

impl ForegroundOutput {
    pub(super) fn timed_out(&self) -> bool {
        self.timed_out.is_some()
    }

    pub(super) fn success(&self) -> bool {
        self.status.is_some_and(ProcessExit::success)
    }

    pub(super) fn code(&self) -> Option<i32> {
        self.status.and_then(ProcessExit::code)
    }

    /// The end of what the run printed, stdout then stderr, in at most `chars`
    /// characters of output. A test runner says what failed last, so this keeps
    /// the end of both streams; stderr gets half, or whatever stdout leaves.
    pub(super) fn tail(&self, chars: usize) -> String {
        let stdout = String::from_utf8_lossy(&self.stdout);
        let stderr = String::from_utf8_lossy(&self.stderr);
        let stdout_chars = stdout.chars().count();
        let stderr_chars = stderr.chars().count();
        let stderr_keep = stderr_chars.min((chars / 2).max(chars.saturating_sub(stdout_chars)));
        let mut text = String::new();
        for (stream, total, keep) in [
            (&stdout, stdout_chars, chars - stderr_keep),
            (&stderr, stderr_chars, stderr_keep),
        ] {
            if !text.is_empty() && !text.ends_with('\n') && total > 0 {
                text.push('\n');
            }
            if keep < total {
                text.push_str("[... earlier output omitted ...]\n");
            }
            text.push_str(take_tail(stream, keep, total));
        }
        if self.omitted_bytes > 0 {
            text.push_str(&format!(
                "\n[{} further bytes were not captured]",
                self.omitted_bytes
            ));
        }
        if text.is_empty() {
            text.push_str("(no output)");
        }
        text
    }
}

#[derive(Default)]
struct BoundedStream {
    prefix: crate::capped_prefix::CappedPrefix,
    /// Set once the run was promoted: later chunks bypass the bounded buffer
    /// and are sent to the background output writer. The channel is bounded so
    /// a fast producer is held back by the file writer instead of growing
    /// memory until the registry's size watchdog notices.
    forward: Option<Sender<Vec<u8>>>,
}

impl BoundedStream {
    fn push(&mut self, chunk: &[u8]) {
        self.prefix.push(chunk, FOREGROUND_STREAM_CAP_BYTES);
    }
}

/// Take both captured prefixes and switch the readers to the background
/// writer. Both locks are held while the prefix messages are reserved, so no
/// reader can slip a later chunk in front of the bytes it already captured.
/// The channel is freshly created for this transfer, so two messages cannot
/// fill it; `try_send` keeps the switch synchronous.
fn forward_captures(
    stdout: &Arc<Mutex<BoundedStream>>,
    stderr: &Arc<Mutex<BoundedStream>>,
    forward: &Sender<Vec<u8>>,
) -> (Vec<u8>, Vec<u8>, usize) {
    let mut stdout = stdout.lock().unwrap();
    let mut stderr = stderr.lock().unwrap();
    let omitted_bytes = stdout
        .prefix
        .omitted()
        .saturating_add(stderr.prefix.omitted());
    let stdout_bytes = stdout.prefix.take_bytes();
    let stderr_bytes = stderr.prefix.take_bytes();
    let _ = forward.try_send(stdout_bytes.clone());
    let _ = forward.try_send(stderr_bytes.clone());
    stdout.forward = Some(forward.clone());
    stderr.forward = Some(forward.clone());
    (stdout_bytes, stderr_bytes, omitted_bytes)
}

fn take_capture(capture: &Arc<Mutex<BoundedStream>>) -> BoundedStream {
    std::mem::take(&mut *capture.lock().unwrap())
}

fn assemble_output(
    status: ProcessExit,
    timed_out: Option<u64>,
    stdout: &Arc<Mutex<BoundedStream>>,
    stderr: &Arc<Mutex<BoundedStream>>,
    pipe_stalled: bool,
) -> ForegroundOutput {
    let mut stdout = take_capture(stdout);
    let mut stderr = take_capture(stderr);
    let omitted_bytes = stdout
        .prefix
        .omitted()
        .saturating_add(stderr.prefix.omitted());
    ForegroundOutput {
        status: Some(status),
        stdout: stdout.prefix.take_bytes(),
        stderr: stderr.prefix.take_bytes(),
        omitted_bytes,
        timed_out,
        promoted: None,
        promotion_error: None,
        pipe_stalled,
    }
}

/// Join both readers under one short bound. False = both reached EOF; true =
/// the bound expired, the readers were aborted, and whatever they had captured
/// is all there is.
async fn finish_foreground_readers(
    stdout_task: tokio::task::JoinHandle<Result<()>>,
    stderr_task: tokio::task::JoinHandle<Result<()>>,
    tool: &'static str,
) -> Result<bool> {
    let (stdout, stderr) = tokio::join!(
        finish_reader(stdout_task, tool),
        finish_reader(stderr_task, tool)
    );
    merge_drains(stdout, stderr)
}

/// Both drains are always observed. `stdout? || stderr?` short-circuits: a
/// stalled stdout reports `true` and the stderr read error is never looked at.
fn merge_drains(stdout: Result<bool>, stderr: Result<bool>) -> Result<bool> {
    match (stdout, stderr) {
        (Ok(stdout), Ok(stderr)) => Ok(stdout || stderr),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

async fn finish_reader(
    mut task: tokio::task::JoinHandle<Result<()>>,
    tool: &'static str,
) -> Result<bool> {
    match tokio::time::timeout(FOREGROUND_REAP_TIMEOUT, &mut task).await {
        Ok(result) => {
            result
                .with_context(|| format!("{tool}: output reader task failed"))?
                .with_context(|| format!("{tool}: failed to drain output pipe"))?;
            Ok(false)
        }
        Err(_) => {
            task.abort();
            let _ = task.await;
            Ok(true)
        }
    }
}

async fn read_bounded_stream(
    mut reader: impl AsyncRead + Unpin,
    capture: Arc<Mutex<BoundedStream>>,
) -> Result<()> {
    let mut chunk = [0u8; 8192];
    loop {
        let count = reader.read(&mut chunk).await?;
        if count == 0 {
            return Ok(());
        }
        let forward = {
            let mut capture = capture.lock().unwrap();
            match capture.forward.clone() {
                Some(forward) => Some(forward),
                None => {
                    capture.push(&chunk[..count]);
                    None
                }
            }
        };
        if let Some(forward) = forward {
            // Bounded on purpose: the writer's file IO is what paces a fast
            // producer. A closed receiver means the writer failed; keep
            // draining so the child cannot block forever on a full pipe.
            let _ = forward.send(chunk[..count].to_vec()).await;
        }
    }
}

/// stdout+stderr merged, a trailing `[exit …]` when the run failed, and a
/// placeholder when empty — the model-facing text for one run (denial
/// annotation is the caller's job, so an escalated re-run reuses this).
///
/// 合并结果超出内联预算且给了 `spill_dir` 时，先把捕获到的全文写进去，截断说明里
/// 给出文件路径：否则大 diff 被截掉的后半段只能重跑命令才拿得到（plan 272 实测
/// 11 次审查里 6 次如此）。内联部分大小不变，路径不额外占上下文。
/// 捕获到的 stdout 在前、stderr 在后，两个流各自做 UTF-8 有损解码；内联截断之前的全文。
fn captured_text(output: &ForegroundOutput) -> String {
    joined_text(
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

fn joined_text(stdout: &str, stderr: &str) -> String {
    let mut text = String::with_capacity(stdout.len() + stderr.len());
    text.push_str(stdout);
    text.push_str(stderr);
    text
}

/// Inline excerpt of an over-budget capture: stdout's head, then stderr's tail.
/// stdout filling the whole budget used to push a failure reason on stderr out
/// of the result entirely; the head of stdout is still what explains most
/// successful output, so it keeps the larger share.
fn inline_excerpt(stdout: &str, stderr: &str, stdout_chars: usize, stderr_chars: usize) -> String {
    let stderr_reserved = stderr_chars.min(FOREGROUND_STDERR_TAIL_CHARS);
    let stdout_keep = stdout_chars.min(FOREGROUND_OUTPUT_CAP_CHARS.saturating_sub(stderr_reserved));
    let stderr_keep = (FOREGROUND_OUTPUT_CAP_CHARS - stdout_keep).min(stderr_chars);
    let mut text = take_head(stdout, stdout_keep).to_string();
    if stdout_keep < stdout_chars {
        text.push_str("\n[... output omitted ...]\n");
    }
    if stderr_keep > 0 {
        if stderr_keep < stderr_chars {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str("[... output omitted ...]\n");
        } else if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(take_tail(stderr, stderr_keep, stderr_chars));
    }
    text
}

fn take_head(text: &str, chars: usize) -> &str {
    match text.char_indices().nth(chars) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

fn take_tail(text: &str, chars: usize, total_chars: usize) -> &str {
    let skip = total_chars.saturating_sub(chars);
    match text.char_indices().nth(skip) {
        Some((index, _)) => &text[index..],
        None => text,
    }
}

/// Render a finished run. A timeout is the caller's to turn into an error; this
/// only makes sure the text the model sees includes what the command printed
/// before it was killed, and says why the output may be short.
pub(super) fn format_output(output: &ForegroundOutput, spill_dir: Option<&Path>) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout_chars = stdout.chars().count();
    let stderr_chars = stderr.chars().count();
    let captured_chars = stdout_chars + stderr_chars;
    let omitted_chars = captured_chars.saturating_sub(FOREGROUND_OUTPUT_CAP_CHARS);
    let full = omitted_chars > 0;
    let saved = match spill_dir {
        Some(dir) if full => {
            let full = joined_text(&stdout, &stderr);
            Some(
                crate::history::write_offload_file(dir, &full)
                    .map(|path| (path, full.lines().count())),
            )
        }
        _ => None,
    };
    let mut text = if full {
        inline_excerpt(&stdout, &stderr, stdout_chars, stderr_chars)
    } else {
        joined_text(&stdout, &stderr)
    };
    if omitted_chars > 0 || output.omitted_bytes > 0 {
        let omitted_bytes = output.omitted_bytes;
        let saved = match saved {
            Some(Ok((path, lines))) => format!(
                "; all {captured_chars} captured characters ({lines} lines) are saved to {} \
                 — read the rest from that file instead of re-running the command",
                path.display()
            ),
            Some(Err(error)) => format!("; saving the captured output failed ({error})"),
            None => String::new(),
        };
        text.push_str(&format!(
            "\n[output truncated: {omitted_chars} characters and {omitted_bytes} additional \
             bytes omitted{saved}]"
        ));
    }
    if output.pipe_stalled {
        text.push_str(
            "\n[the output pipe stayed open after the command exited: a descendant that left \
             the process group still holds it, so the output above is what had arrived]",
        );
    }
    if let Some(promoted) = &output.promoted {
        text.push_str(&background::promoted_receipt(promoted));
    } else if let Some(timeout_ms) = output.timed_out {
        text.push_str(&format!("\n[timed out after {timeout_ms}ms]"));
    } else if let Some(status) = output.status
        && !status.success()
    {
        let code = status
            .code()
            .map_or_else(|| "killed by signal".into(), |c| format!("exit status {c}"));
        text.push_str(&format!("\n[{code}]"));
    }
    if let Some(error) = &output.promotion_error {
        text.push_str(&format!(
            "\n[the command could not continue in the background: {error}]"
        ));
    }
    if text.is_empty() {
        text = "(no output)".into();
    }
    text
}

/// A timed-out run is still a failed tool call — the caller reports the
/// rendered text as the error, so the model sees both why it stopped and what
/// it printed first.
pub(super) fn fail_if_timed_out(output: &ForegroundOutput, spill_dir: Option<&Path>) -> Result<()> {
    if output.timed_out() {
        bail!(TimedOut {
            text: format_output(output, spill_dir),
        });
    }
    Ok(())
}

/// A foreground run killed at its budget. Typed so a `/goal` check can tell a
/// timeout from a command that could not run; everyone else sees the text.
#[derive(Debug)]
pub(super) struct TimedOut {
    text: String,
}

impl TimedOut {
    /// The end of the rendered text, which says the command timed out.
    pub(super) fn tail(&self, chars: usize) -> String {
        take_tail(&self.text, chars, self.text.chars().count()).to_string()
    }
}

impl std::fmt::Display for TimedOut {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl std::error::Error for TimedOut {}

#[cfg(test)]
mod tests {
    use super::FOREGROUND_OUTPUT_CAP_CHARS;
    use super::testutil::*;
    #[cfg(unix)]
    use crate::event::Event;
    use crate::shell_env::ShellLoginEnv;
    #[cfg(unix)]
    use crate::shell_programs::ShellFlavor;
    use crate::tools::testutil::*;
    use serde_json::json;
    #[cfg(unix)]
    use std::path::Path;
    #[cfg(unix)]
    use std::sync::Arc;

    /// Plan 333: the turn is stopped before the refusal's own line is written,
    /// so an approved sibling acknowledged first does not start.
    #[tokio::test]
    async fn an_escalation_no_stops_the_turn_before_its_line_is_written() {
        use crate::permissions::*;
        let mut ctx = test_ctx(0, "esc-stop-order");
        let (journal, mut notes) = crate::tools::ToolJournal::channel(Default::default());
        ctx.journal = Some(journal.for_call("b1"));
        let refusal = Escalation {
            outcome: EscalationOutcome::Stopped,
            notice: None,
            approval: Some(ApprovalRecord {
                door: ApprovalDoor::Escalation,
                tool: "bash".into(),
                reason: AskReason::Uncontained,
                detail: "make install".into(),
                keys: Vec::new(),
                rules: Vec::new(),
                offered: vec![ApprovalScope::Once],
                answer: ApprovalAnswer::Stopped,
            }),
            grants: Default::default(),
        };
        let asking = tokio::spawn({
            let (ctx, refusal) = (ctx.clone(), refusal.clone());
            async move { super::ask_escalation(&ctx, async { refusal }).await }
        });
        let (_, written) = recv_soon(&mut notes, "the refusal is noted").await;
        assert!(ctx.stop.is_cancelled());
        written.send(()).expect("the call waits for the line");
        assert_eq!(asking.await.unwrap().unwrap(), Some(refusal));
    }

    /// Plan 333: a cancellation and a stop, alone and together, before the
    /// question is answered and while the Yes waits for the session file. The
    /// cancellation wins wherever both are in, as it does for a call's start.
    #[tokio::test]
    async fn an_escalation_answers_to_the_cancellation_before_the_stop() {
        use crate::permissions::*;
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum When {
            Unanswered,
            Unwritten,
        }
        let approval = Escalation {
            outcome: EscalationOutcome::Approved(EscalationApproval::User),
            notice: None,
            approval: Some(ApprovalRecord {
                door: ApprovalDoor::Escalation,
                tool: "bash".into(),
                reason: AskReason::Uncontained,
                detail: "make install".into(),
                keys: Vec::new(),
                rules: Vec::new(),
                offered: vec![ApprovalScope::Once],
                answer: ApprovalAnswer::Allowed {
                    scope: ApprovalScope::Once,
                },
            }),
            grants: Default::default(),
        };
        for when in [When::Unanswered, When::Unwritten] {
            for (cancelled, stopped) in [(false, true), (true, false), (true, true)] {
                let mut ctx = test_ctx(0, "esc-signals");
                let (journal, mut notes) = crate::tools::ToolJournal::channel(Default::default());
                ctx.journal = Some(journal.for_call("b1"));
                let (answer, answered) = tokio::sync::oneshot::channel();
                let asking = tokio::spawn({
                    let ctx = ctx.clone();
                    async move { super::ask_escalation(&ctx, async { answered.await.unwrap() }).await }
                });
                let mut answer = Some(answer);
                let mut written = None;
                if when == When::Unwritten {
                    answer.take().unwrap().send(approval.clone()).unwrap();
                    written = Some(recv_soon(&mut notes, "the approval is noted").await.1);
                }
                if stopped {
                    ctx.stop.cancel();
                }
                if cancelled {
                    ctx.cancel.cancel();
                }
                if let Some(written) = written {
                    written.send(()).expect("the call waits for the line");
                }
                let case = format!("{when:?} cancelled={cancelled} stopped={stopped}");
                match asking.await.unwrap() {
                    Ok(None) => assert!(!cancelled, "{case}"),
                    Ok(Some(_)) => panic!("{case}: the re-run would start"),
                    Err(error) => {
                        assert!(
                            cancelled && error.is::<super::Interrupted>(),
                            "{case}: {error}"
                        );
                    }
                }
            }
        }
    }

    /// A `/goal` check reads the timeout off the error's type, not its words.
    #[tokio::test]
    async fn a_killed_timeout_is_typed_and_keeps_the_end_of_the_output() {
        let ctx = test_ctx(0, "typed-timeout");
        let error = super::run_foreground_bash(
            "echo before; sleep 30",
            None,
            Some(300),
            None,
            &ctx,
            &ctx.cfg.effective_workspace(),
            &crate::permissions::Verdict::default(),
            None,
            super::OnForegroundTimeout::Kill,
        )
        .await
        .err()
        .expect("the run is killed")
        .downcast::<super::TimedOut>()
        .expect("a timeout has its own type");
        assert_eq!(error.to_string(), "before\n\n[timed out after 300ms]");
        assert_eq!(error.tail(6), "300ms]");
    }

    /// The kill path still exists for plan mode and scheduled checks. Call the
    /// executor directly so these tests do not depend on the gate choosing it;
    /// `run_tool` exercises the default promote path instead.
    async fn run_foreground_killing(
        command: &str,
        timeout_ms: Option<u64>,
        ctx: &crate::tools::ToolCtx,
    ) -> (String, bool) {
        let workspace = ctx.cfg.effective_workspace();
        match super::run_foreground_bash(
            command,
            None,
            timeout_ms,
            None,
            ctx,
            &workspace,
            &crate::permissions::Verdict::default(),
            None,
            super::OnForegroundTimeout::Kill,
        )
        .await
        {
            Ok(run) => (run.text, !run.success),
            Err(error) => (format!("{error:#}"), true),
        }
    }

    #[cfg(unix)]
    #[test]
    fn plan287_only_unlink_denials_hit_rename_guards() {
        use crate::permissions::CapabilityRequest;
        use crate::sandbox::{DenialKind, SandboxDenial, SandboxPolicy, WriteDenial};

        let root = Path::new("/opt/kloop-plan287-cache");
        let target = root.join("entry");
        let policy = SandboxPolicy::workspace(Path::new("/workspace"), &[], false)
            .with_denied_write_path(&target.join("locked"));
        for (operation, expected) in [
            ("file-write-unlink", None),
            ("file-write-mode", Some(vec![root.to_path_buf()])),
        ] {
            let denial = SandboxDenial {
                kind: DenialKind::Write,
                evidence: format!("{operation} {}", target.display()),
                writes: vec![WriteDenial {
                    operation: operation.into(),
                    path: target.clone(),
                }],
            };
            let offered = super::capability_request(&denial, &policy, "chmod", None);
            assert_eq!(
                offered.map(|request| match request {
                    CapabilityRequest::Write { dirs } => dirs,
                    CapabilityRequest::Network { .. } => panic!("expected a write offer"),
                }),
                expected,
                "{operation}"
            );
        }
    }

    /// Plan 266: the executor's sandbox is the gate's plan, read verbatim. A
    /// `Contained` verdict always means the workspace policy; every other plan
    /// means no containment.
    #[test]
    fn plan266_execution_follows_the_verdicts_containment() {
        use crate::config::EffectiveWorkspace;
        use crate::permissions::Permissions;
        use crate::permissions::SandboxPlan;
        use crate::permissions::Verdict;
        use crate::sandbox::SandboxPolicy;

        let policy = std::sync::Arc::new(SandboxPolicy::workspace(
            std::path::Path::new("/w"),
            &[],
            false,
        ));
        let workspace = EffectiveWorkspace {
            identity: crate::project::WorkspaceIdentity::ephemeral("/w".into()),
            workspace_epoch: 0,
            cwd: "/w".into(),
            permissions: std::sync::Arc::new(Permissions::allow_all()),
            file_state: Default::default(),
            sandbox: Some(policy.clone()),
            system: String::new(),
            branch: None,
        };
        let plan = |sandbox| Verdict {
            sandbox,
            ..Default::default()
        };
        let contained = super::sandbox_for(&plan(SandboxPlan::Contained), &workspace)
            .expect("contained means the workspace policy");
        assert!(std::sync::Arc::ptr_eq(&contained, &policy));
        assert!(super::sandbox_for(&plan(SandboxPlan::None), &workspace).is_none());
        assert!(super::sandbox_for(&plan(SandboxPlan::Escalated), &workspace).is_none());

        let no_policy = EffectiveWorkspace {
            sandbox: None,
            ..workspace
        };
        assert!(super::sandbox_for(&plan(SandboxPlan::Contained), &no_policy).is_none());
    }

    /// Plan 308: the gate refuses background Bash in plan mode; the executor
    /// must not start one uncontained if a future caller skips that gate.
    #[tokio::test]
    async fn plan308_plan_read_only_background_bash_is_refused() {
        let ctx = test_ctx(0, "plan308-plan-read-only-background");
        let workspace = ctx.cfg.base_workspace();
        let verdict = crate::permissions::Verdict {
            sandbox: crate::permissions::SandboxPlan::PlanReadOnly,
            ..crate::permissions::Verdict::default()
        };
        let error = super::bash_tool(
            &json!({"command": "touch plan308-marker", "background": true}),
            &ctx,
            &workspace,
            &verdict,
            None,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("read-only sandbox"), "{error}");
        assert_eq!(ctx.cfg.background_shells.running_count(), 0);
    }

    /// Plan mode can allow a statically read-only command with no workspace
    /// sandbox (`SandboxPlan::None`), so the PlanReadOnly branch is not the
    /// only place promotion must be disabled.
    #[tokio::test]
    async fn plan_mode_without_a_workspace_sandbox_still_kills_at_the_budget() {
        let ctx = test_ctx(0, "plan-no-sandbox");
        let mut workspace = ctx.cfg.effective_workspace();
        workspace.sandbox = None;
        assert!(workspace.permissions.enter_plan());
        let error = super::run_foreground_bash(
            "sleep 30",
            None,
            Some(100),
            None,
            &ctx,
            &workspace,
            &crate::permissions::Verdict::default(),
            None,
            super::OnForegroundTimeout::MoveToBackground,
        )
        .await
        .err()
        .expect("plan mode must not promote");
        assert!(
            format!("{error:#}").contains("timed out after 100ms"),
            "{error:#}"
        );
        assert_eq!(ctx.cfg.background_shells.running_count(), 0);
    }

    /// A Program has no bash_output/stop_bash, so a promoted shell would be
    /// unobservable. Program bash calls keep the kill-and-report timeout.
    #[tokio::test]
    async fn a_program_bash_timeout_stays_a_failure() {
        let mut ctx = test_ctx(0, "program-bash-timeout");
        ctx.from_program = true;
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "sleep 30", "timeout_ms": 100}),
            &ctx,
        )
        .await;
        assert!(is_error, "{out}");
        assert!(out.contains("timed out after 100ms"), "{out}");
        assert_eq!(ctx.cfg.background_shells.running_count(), 0);
    }

    /// A restricted sub-agent may be allowed `bash` without `bash_output` or
    /// `stop_bash`; promotion would hand it an ID it cannot use.
    #[tokio::test]
    async fn a_caller_without_background_controls_stays_on_the_kill_timeout() {
        let mut ctx = test_ctx(0, "restricted-bash-only");
        let mut cfg = ctx.cfg.test_clone();
        cfg.tool_allowlist = Some(std::sync::Arc::new(
            ["bash".to_string()].into_iter().collect(),
        ));
        ctx = crate::tools::ToolCtx {
            cfg: std::sync::Arc::new(cfg),
            ..ctx
        };
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "sleep 30", "timeout_ms": 100}),
            &ctx,
        )
        .await;
        assert!(is_error, "{out}");
        assert!(out.contains("timed out after 100ms"), "{out}");
        assert_eq!(ctx.cfg.background_shells.running_count(), 0);
    }

    #[tokio::test]
    async fn a_global_deny_on_either_background_control_keeps_bash_foreground() {
        use crate::permissions::{Mode, PermissionRules, Permissions};

        for denied in ["bash_output", "stop_bash"] {
            let mut ctx = test_ctx(0, denied);
            let mut cfg = ctx.cfg.test_clone();
            let rules = PermissionRules {
                allow: vec!["bash".into()],
                deny: vec![denied.into()],
                ..PermissionRules::default()
            };
            cfg.permissions = std::sync::Arc::new(
                Permissions::new(Mode::Manual, &rules, cfg.cwd.clone(), None).unwrap(),
            );
            ctx.cfg = std::sync::Arc::new(cfg);

            let (out, is_error) = run_tool(
                "bash",
                json!({"command": "sleep 30", "timeout_ms": 100}),
                &ctx,
            )
            .await;
            assert!(is_error && out.contains("timed out after 100ms"), "{out}");
            assert_eq!(ctx.cfg.background_shells.running_count(), 0);
        }
    }

    /// The same allowlist check must not disable promotion for an agent that
    /// was given both controls.
    #[tokio::test]
    async fn a_caller_with_background_controls_can_still_promote() {
        let mut ctx = test_ctx(0, "restricted-bash-controls");
        let mut cfg = ctx.cfg.test_clone();
        cfg.tool_allowlist = Some(std::sync::Arc::new(
            ["bash", "bash_output", "stop_bash"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        ));
        ctx = crate::tools::ToolCtx {
            cfg: std::sync::Arc::new(cfg),
            ..ctx
        };
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "sleep 30", "timeout_ms": 100}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("continues in the background"), "{out}");
        let id = out
            .split("ID: ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("promoted shell id")
            .trim_end_matches('.')
            .to_string();
        let (stopped, stop_error) = run_tool("stop_bash", json!({"bash_id": id}), &ctx).await;
        assert!(!stop_error && stopped.starts_with("Stopped "), "{stopped}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_bash_spec_requires_descendant_debugging() {
        let bash = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .unwrap();
        let spec = super::shell_spec(
            "exit 0",
            &std::env::current_dir().unwrap(),
            None,
            &bash,
            &ShellLoginEnv::none(),
            &RecordingUi::default(),
        );
        assert!(spec.windows_debug_descendants());
    }

    #[tokio::test]
    async fn model_shell_environment_scrubs_provider_credentials() {
        let shell = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .expect("test shell is available");
        let mut spec = kloop_process_spawn::ProcessSpec::new(
            shell.executable,
            std::env::current_dir().unwrap(),
        );
        spec.arg("-lc");
        spec.arg("env");
        spec.env("OPENAI_API_KEY", "SENTINEL-OPENAI");
        spec.env("ANTHROPIC_API_KEY", "SENTINEL-ANTHROPIC");
        spec.env("TAVILY_API_KEY", "SENTINEL-TAVILY");
        spec.env("KEEP_ME", "visible");
        super::scrub_model_shell_env(&mut spec);
        spec.stdout = kloop_process_spawn::ProcessStdio::Pipe;
        spec.stderr = kloop_process_spawn::ProcessStdio::Pipe;
        let mut child = kloop_process_spawn::spawn_process_tree(spec).unwrap();
        let mut stdout = child.take_stdout().unwrap();
        let mut bytes = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut stdout, &mut bytes)
            .await
            .unwrap();
        let status = child.wait().await.unwrap();
        child
            .cleanup_after_exit(std::time::Duration::from_secs(2))
            .await
            .unwrap();
        assert!(status.success());
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("SENTINEL"), "{text}");
        assert!(text.contains("KEEP_ME=visible"), "{text}");
    }

    /// 取消发生在审批与 spawn 之间时，进程树根本不能出现。故意用一个不存在的
    /// 可执行文件：旧代码会先尝试 spawn 并报 “failed to spawn shell”，新代码
    /// 必须在 spawn 前返回 interrupted，结果不依赖子进程调度时机。
    #[tokio::test]
    async fn cancelled_foreground_process_never_spawns() {
        let spec = kloop_process_spawn::ProcessSpec::new(
            std::path::PathBuf::from("/nonexistent/kloop-cancel-spawn-probe"),
            std::env::current_dir().unwrap(),
        );
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let error = super::run_process_foreground(spec, 10_000, &cancel, "bash")
            .await
            .expect_err("a cancelled call must not spawn")
            .to_string();
        assert!(error.contains("interrupted"), "{error}");
        assert!(!error.contains("failed to spawn shell"), "{error}");
    }

    /// The shell's environment is the user's, minus this process's own
    /// credentials — and nothing else, whether or not the network is denied.
    /// kloop used to also strip the proxy variables under a denied network
    /// (plan 170); it no longer does (plan 173), because a command has to
    /// behave the same run by hand as run here.
    #[test]
    fn only_this_process_credentials_leave_the_shell_environment() {
        let shell = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .expect("test shell is available");
        let cwd = std::env::current_dir().unwrap();
        let scrubbed = |allow_network: bool| {
            let policy = crate::sandbox::SandboxPolicy::workspace(&cwd, &[], allow_network);
            let spec = super::shell_spec(
                "true",
                &cwd,
                Some(&policy),
                &shell,
                &ShellLoginEnv::none(),
                &RecordingUi::default(),
            );
            let mut names: Vec<String> = spec
                .env_remove
                .iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let sorted = |names: &[&str]| {
            let mut owned: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
            owned.sort();
            owned
        };
        let secrets = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "OPENAI_API_KEY",
            "TAVILY_API_KEY",
            "BRAVE_API_KEY",
        ];
        assert_eq!(scrubbed(/*allow_network*/ false), sorted(&secrets));
        assert_eq!(scrubbed(/*allow_network*/ true), sorted(&secrets));
    }

    /// A captured login environment is replayed by the shell itself. `/etc/
    /// profile`'s `path_helper` would otherwise put `/usr/bin` back in front of
    /// the captured `PATH`, and zsh reads `/etc/zshenv` no matter how it is
    /// invoked; `-f` covers the rest. Without a capture the shell stays login
    /// `-lc`.
    #[test]
    #[cfg(unix)]
    fn an_active_login_environment_runs_the_shell_non_login() {
        let shell = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .expect("test shell is available");
        let cwd = std::env::current_dir().unwrap();
        let login = ShellLoginEnv::test_fixture(&[("PATH", "/login/bin")]);
        let prelude = std::ffi::OsString::from(super::REPLAY_PRELUDE);

        let active = super::shell_spec("true", &cwd, None, &shell, &login, &RecordingUi::default());
        assert_eq!(
            active.args,
            vec![
                std::ffi::OsString::from("-c"),
                prelude.clone(),
                shell.executable.clone().into_os_string(),
                std::ffi::OsString::from("true"),
                login
                    .replay_path_for_use()
                    .unwrap()
                    .unwrap()
                    .into_os_string(),
            ],
            "the command is an argument, so nothing is quoted into the script"
        );
        assert!(active.env_add.contains(&(
            std::ffi::OsString::from("PATH"),
            std::ffi::OsString::from("/login/bin")
        )));

        let zsh = crate::shell_programs::ShellProgram {
            flavor: ShellFlavor::Zsh,
            ..shell.clone()
        };
        assert_eq!(
            super::shell_spec("true", &cwd, None, &zsh, &login, &RecordingUi::default()).args[0],
            std::ffi::OsString::from("-f"),
            "zsh suppresses the startup files it would otherwise read"
        );

        let inactive = super::shell_spec(
            "true",
            &cwd,
            None,
            &shell,
            &ShellLoginEnv::none(),
            &RecordingUi::default(),
        );
        assert_eq!(
            inactive.args,
            vec![
                std::ffi::OsString::from("-lc"),
                std::ffi::OsString::from("true")
            ]
        );
        assert!(
            !inactive
                .env_add
                .iter()
                .any(|(name, _)| name == std::ffi::OsStr::new("PATH"))
        );
    }

    #[test]
    #[cfg(unix)]
    fn an_isolated_login_env_runs_non_login_without_replay() {
        let shell = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .expect("test shell is available");
        let cwd = std::env::current_dir().unwrap();
        let isolated = ShellLoginEnv::isolated();
        let spec = super::shell_spec(
            "true",
            &cwd,
            None,
            &shell,
            &isolated,
            &RecordingUi::default(),
        );
        assert_eq!(
            spec.args,
            vec![
                std::ffi::OsString::from("-c"),
                std::ffi::OsString::from("true")
            ]
        );
        for hook in ["BASH_ENV", "ENV"] {
            assert!(
                spec.env_remove
                    .iter()
                    .any(|name| name == std::ffi::OsStr::new(hook)),
                "{hook} must not run in an isolated shell"
            );
        }
        let zsh = crate::shell_programs::ShellProgram {
            flavor: ShellFlavor::Zsh,
            ..shell.clone()
        };
        assert_eq!(
            super::shell_spec("true", &cwd, None, &zsh, &isolated, &RecordingUi::default()).args,
            vec![
                std::ffi::OsString::from("-f"),
                std::ffi::OsString::from("-c"),
                std::ffi::OsString::from("true")
            ]
        );
    }

    /// The replay runs *inside* the shell, after whatever startup file it could
    /// not be stopped from reading: what the capture dropped is gone even though
    /// the shell inherited it, and what it kept is there.
    #[tokio::test]
    #[cfg(unix)]
    async fn the_replay_prelude_beats_the_inherited_environment() {
        let (ctx, _ui) = recording_ctx("bash-replay-prelude");
        let shell = ctx
            .cfg
            .shell_programs
            .bash
            .clone()
            .expect("test shell is available");
        let login = ShellLoginEnv::test_fixture_with_removals(
            &[("KLOOP_TEST_SENTINEL", "from-login")],
            &["PATH"],
        );
        let mut spec = super::shell_spec(
            "printf '%s|%s' \"${KLOOP_TEST_SENTINEL-unset}\" \"${PATH+set}\"",
            &ctx.cfg.cwd,
            None,
            &shell,
            &login,
            &RecordingUi::default(),
        );
        // Leave the inherited PATH for the prelude to remove: the process spec
        // alone would have hidden it.
        spec.env_remove.retain(|name| name != "PATH");

        let output = super::run_process_foreground(
            spec,
            10_000,
            &tokio_util::sync::CancellationToken::new(),
            "bash",
        )
        .await
        .unwrap();
        let text = super::format_output(&output, None);
        assert!(text.contains("from-login|"), "{text}");
        assert!(
            !text.contains("from-login|set"),
            "the prelude, not the inherited environment, has the last word: {text}"
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn replay_cannot_replace_the_command_or_restore_startup_hooks() {
        if !Path::new("/bin/bash").is_file() {
            return;
        }
        for (executable, flavor) in [
            ("/bin/sh", ShellFlavor::PosixSh),
            ("/bin/zsh", ShellFlavor::Zsh),
        ] {
            if !Path::new(executable).is_file() {
                continue;
            }
            let shell = crate::shell_programs::ShellProgram {
                executable: executable.into(),
                flavor,
            };
            for login in [
                ShellLoginEnv::test_fixture(&[
                    ("__kloop_cmd", "printf replaced"),
                    ("BASH_ENV", "/dev/null"),
                    ("ENV", "/dev/null"),
                ]),
                ShellLoginEnv::test_fixture_with_removals(
                    &[("BASH_ENV", "/dev/null"), ("ENV", "/dev/null")],
                    &["__kloop_cmd"],
                ),
            ] {
                let spec = super::shell_spec(
                    "printf 'checked:%s|%s|' \"$#\" \"${1-unset}\"; /bin/bash -c 'printf \"%s|%s\" \"${BASH_ENV+set}\" \"${ENV+set}\"'",
                    &std::env::current_dir().unwrap(),
                    None,
                    &shell,
                    &login,
                    &RecordingUi::default(),
                );
                let output = super::run_process_foreground(
                    spec,
                    10_000,
                    &tokio_util::sync::CancellationToken::new(),
                    "bash",
                )
                .await
                .unwrap();
                assert!(output.success(), "{output:?}");
                assert_eq!(output.stdout, b"checked:0|unset||", "{output:?}");
            }
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn replay_preserves_inherited_bash_options_without_assigning_readonly_variables() {
        if !Path::new("/bin/bash").is_file() {
            return;
        }
        let shell = crate::shell_programs::ShellProgram {
            executable: "/bin/bash".into(),
            flavor: ShellFlavor::PosixSh,
        };
        let login = ShellLoginEnv::test_fixture(&[
            ("SHELLOPTS", "errexit:nounset:pipefail"),
            ("BASHOPTS", "checkwinsize:extquote"),
            ("UID", "1"),
            ("EUID", "1"),
            ("PPID", "1"),
        ]);
        let spec = super::shell_spec(
            "case $- in *e*) printf errexit;; esac; printf '|ok'",
            &std::env::current_dir().unwrap(),
            None,
            &shell,
            &login,
            &RecordingUi::default(),
        );
        let output = super::run_process_foreground(
            spec,
            10_000,
            &tokio_util::sync::CancellationToken::new(),
            "bash",
        )
        .await
        .unwrap();
        assert!(output.success(), "{output:?}");
        assert_eq!(output.stdout, b"errexit|ok", "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn a_large_capture_does_not_duplicate_the_environment_in_exec_arguments() {
        let shell = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .unwrap();
        let value = "x".repeat(50_000);
        let login = ShellLoginEnv::test_fixture(&[
            ("KLOOP_LARGE_A", &value),
            ("KLOOP_LARGE_B", &value),
            ("KLOOP_LARGE_C", &value),
        ]);
        let spec = super::shell_spec(
            "printf '%s|%s|%s' \"${#KLOOP_LARGE_A}\" \"${#KLOOP_LARGE_B}\" \"${#KLOOP_LARGE_C}\"",
            &std::env::current_dir().unwrap(),
            None,
            &shell,
            &login,
            &RecordingUi::default(),
        );
        let output = super::run_process_foreground(
            spec,
            10_000,
            &tokio_util::sync::CancellationToken::new(),
            "bash",
        )
        .await
        .unwrap();
        assert!(output.success(), "{output:?}");
        assert_eq!(output.stdout, b"50000|50000|50000", "{output:?}");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn replay_restores_config_values_after_shell_startup() {
        let shell = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .unwrap();
        let login = ShellLoginEnv::test_fixture(&[
            ("PATH", "/configured/bin"),
            ("HTTP_PROXY", "http://configured"),
        ]);
        let mut spec = super::shell_spec(
            "printf '%s|%s' \"$PATH\" \"$HTTP_PROXY\"",
            &std::env::current_dir().unwrap(),
            None,
            &shell,
            &login,
            &RecordingUi::default(),
        );
        spec.args[1] = format!(
            "PATH=/startup/bin; HTTP_PROXY=http://startup; {}",
            super::REPLAY_PRELUDE
        )
        .into();
        let output = super::run_process_foreground(
            spec,
            10_000,
            &tokio_util::sync::CancellationToken::new(),
            "bash",
        )
        .await
        .unwrap();
        assert!(output.success(), "{output:?}");
        assert_eq!(
            output.stdout, b"/configured/bin|http://configured",
            "{output:?}"
        );
    }

    /// The whole point of the capture: a variable the login shell exports is
    /// visible to the command kloop runs.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_captured_login_environment_reaches_the_command() {
        let ctx = test_ctx_with_cfg(
            0,
            TestConfig::new("bash-login-env")
                .login_env(ShellLoginEnv::test_fixture(&[(
                    "KLOOP_TEST_SENTINEL",
                    "from-login",
                )]))
                .build(),
        );
        let (out, is_error) = run_tool(
            "bash",
            bash_input("printf %s \"$KLOOP_TEST_SENTINEL\""),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("from-login"), "{out}");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn write_rules_use_the_home_replayed_to_the_actual_shell() {
        use crate::permissions::{Mode, PermissionRules, Permissions};

        let root = std::env::temp_dir().join(crate::resource_id::fresh("kloop-word-env-").unwrap());
        std::fs::create_dir_all(&root).unwrap();
        let home = root.to_str().unwrap();
        let wrapped_home = root.join("wrapped");
        std::fs::create_dir_all(&wrapped_home).unwrap();
        let ctx = test_ctx_with_cfg(
            0,
            TestConfig::new("word-env")
                .login_env(ShellLoginEnv::test_fixture(&[("HOME", home)]))
                .build(),
        );
        let mut cfg = ctx.cfg.test_clone();
        cfg.cwd = root.clone();
        cfg.permissions = Arc::new(
            Permissions::new(
                Mode::Bypass,
                &PermissionRules {
                    allow: Vec::new(),
                    deny: vec![
                        format!("bash_write({home}/locked.txt)"),
                        format!("bash_write({}/locked.txt)", wrapped_home.display()),
                    ],
                    ask: Vec::new(),
                },
                root.clone(),
                None,
            )
            .unwrap(),
        );
        let ctx = crate::tools::ToolCtx {
            cfg: Arc::new(cfg),
            ..ctx
        };
        let (out, is_error) =
            run_tool("bash", bash_input("printf x > \"$HOME/locked.txt\""), &ctx).await;
        assert!(is_error && out.contains("deny permission rule"), "{out}");
        assert!(!root.join("locked.txt").exists());

        for options in ["", "-u HOME "] {
            let command = format!(
                "/usr/bin/env {options}HOME={} /bin/bash -c 'printf x > \"$HOME/locked.txt\"'",
                wrapped_home.display()
            );
            let (out, is_error) = run_tool("bash", bash_input(&command), &ctx).await;
            assert!(
                is_error && out.contains("deny permission rule"),
                "{command}: {out}"
            );
            assert!(!wrapped_home.join("locked.txt").exists());
        }

        let (out, is_error) =
            run_tool("bash", bash_input("printf x > \"$HOME/other.txt\""), &ctx).await;
        assert!(!is_error, "{out}");
        assert_eq!(std::fs::read(root.join("other.txt")).unwrap(), b"x");

        let (out, is_error) = run_tool("bash", bash_input("printf x > =report"), &ctx).await;
        assert!(!is_error, "{out}");
        assert_eq!(std::fs::read(root.join("=report")).unwrap(), b"x");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unavailable_login_home_stays_unknown() {
        assert_eq!(super::replayed_home(&ShellLoginEnv::none()), None);
        let login = ShellLoginEnv::test_fixture(&[("PATH", "/bin")]);
        assert_eq!(super::replayed_home(&login), None);
        let login = ShellLoginEnv::test_fixture(&[("HOME", "/tmp/home"), ("IFS", "/")]);
        assert_eq!(super::replayed_home(&login), None);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn clearing_replay_files_does_not_break_the_next_bash_call() {
        let directory =
            std::env::temp_dir().join(crate::resource_id::fresh("kloop-replay-cleanup-").unwrap());
        let login = ShellLoginEnv::test_fixture_in(
            &[
                ("KLOOP_TEST_SENTINEL", "from-login"),
                ("KLOOP_REPLAY_DIR", directory.to_str().unwrap()),
            ],
            &[],
            &directory,
        );
        let original = login.replay_path_for_use().unwrap().unwrap();
        let mut ctx = test_ctx_with_cfg(
            0,
            TestConfig::new("bash-replay-cleanup")
                .login_env(login)
                .build(),
        );
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        for command in [
            "rm -f -- \"$KLOOP_REPLAY_DIR\"/*.sh; printf %s \"$KLOOP_TEST_SENTINEL\"",
            "printf %s \"$KLOOP_TEST_SENTINEL\"",
        ] {
            let (out, is_error) = run_tool("bash", bash_input(command), &ctx).await;
            assert!(!is_error, "{out}");
            assert!(out.contains("from-login"), "{out}");
            assert!(!original.exists());
        }
        assert!(
            !ui.events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, Event::Note(_)))
        );
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        drop(ctx);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        std::fs::remove_dir(directory).unwrap();
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn replay_write_failure_uses_a_login_shell_and_retries_later() {
        let directory =
            std::env::temp_dir().join(crate::resource_id::fresh("kloop-replay-retry-").unwrap());
        let login = ShellLoginEnv::test_fixture_in(
            &[("KLOOP_TEST_SENTINEL", "from-login")],
            &[],
            &directory,
        );
        std::fs::remove_dir_all(&directory).unwrap();
        std::fs::write(&directory, b"not a directory").unwrap();
        let shell = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .unwrap();
        let command = "printf '%s|%s' \"$KLOOP_TEST_SENTINEL\" \"$#\"";
        for expected_flag in ["-lc", "-c"] {
            let spec = super::shell_spec(
                command,
                &std::env::current_dir().unwrap(),
                None,
                &shell,
                &login,
                &RecordingUi::default(),
            );
            assert_eq!(spec.args[0], std::ffi::OsString::from(expected_flag));
            let output = super::run_process_foreground(
                spec,
                10_000,
                &tokio_util::sync::CancellationToken::new(),
                "bash",
            )
            .await
            .unwrap();
            assert!(output.success(), "{output:?}");
            assert_eq!(output.stdout, b"from-login|0", "{output:?}");
            if expected_flag == "-lc" {
                std::fs::remove_file(&directory).unwrap();
            }
        }
        drop(login);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        std::fs::remove_dir(directory).unwrap();
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn replay_write_failures_warn_for_foreground_and_background_commands() {
        let directory =
            std::env::temp_dir().join(crate::resource_id::fresh("kloop-replay-warnings-").unwrap());
        let login = ShellLoginEnv::test_fixture_in(
            &[("KLOOP_TEST_SENTINEL", "from-login")],
            &[],
            &directory,
        );
        std::fs::remove_dir_all(&directory).unwrap();
        std::fs::write(&directory, b"not a directory").unwrap();
        let error = login.replay_path_for_use().unwrap_err();
        let warning = format!(
            "warning: could not prepare the login environment replay file ({error}); \
             this command will use a login shell (-lc); later commands will retry"
        );
        let mut ctx = test_ctx_with_cfg(
            0,
            TestConfig::new("bash-replay-warnings")
                .login_env(login)
                .build(),
        );
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        for blocked in [true, false] {
            if !blocked {
                std::fs::remove_file(&directory).unwrap();
            }
            for background in [false, true] {
                let (mut out, is_error) = run_tool(
                    "bash",
                    json!({
                        "command": "printf %s \"$KLOOP_TEST_SENTINEL\"",
                        "background": background,
                    }),
                    &ctx,
                )
                .await;
                assert!(!is_error, "{out}");
                if background {
                    let id = bg_id(&out);
                    let (completed, is_error) =
                        run_tool("bash_output", json!({"bash_id": id}), &ctx).await;
                    assert!(!is_error, "{completed}");
                    out = completed;
                }
                assert!(out.contains("from-login"), "{out}");
            }
            let notes: Vec<_> = ui
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, Event::Note(_)))
                .cloned()
                .collect();
            assert_eq!(
                notes,
                vec![Event::Note(warning.clone()), Event::Note(warning.clone())]
            );
        }
        drop(ctx);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn bash_merges_output_and_reports_exit_status() {
        let ctx = test_ctx(0, "bash");
        let (out, is_error) = run_tool(
            "bash",
            bash_input("echo to-stdout; echo to-stderr 1>&2; exit 3"),
            &ctx,
        )
        .await;
        assert!(
            !is_error,
            "non-zero exit is reported in content, not as an error result"
        );
        assert!(out.contains("to-stdout"));
        assert!(out.contains("to-stderr"));
        assert!(out.contains("[exit status 3]"));

        let (out, _) = run_tool("bash", bash_input("true"), &ctx).await;
        assert_eq!(out, "(no output)");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn git_bash_preserves_unicode_command_and_space_unicode_cwd() {
        let cwd = std::env::temp_dir().join(format!("kloop git bash 空格 {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cwd);
        std::fs::create_dir_all(&cwd).unwrap();
        let bash = crate::shell_programs::ShellPrograms::test_fixture()
            .bash
            .expect("Git Bash fixture is available");
        let ctx = test_ctx(0, "git-bash-unicode");
        let output = super::run_foreground(
            "printf '你好' > marker.txt; printf stdout; printf stderr >&2",
            &cwd,
            None,
            None,
            &bash,
            10_000,
            &ctx,
            crate::permissions::Protection::Unchecked,
            /*promotion*/ None,
        )
        .await
        .unwrap();
        let text = super::format_output(&output, None);
        assert!(text.contains("stdout"), "{text}");
        assert!(text.contains("stderr"), "{text}");
        assert_eq!(
            std::fs::read_to_string(cwd.join("marker.txt")).unwrap(),
            "你好"
        );
        let _ = std::fs::remove_dir_all(cwd);
    }

    /// A zero exit can hide the denied command only when the last one is
    /// read-only and something before it had an effect (plan 283 review).
    #[test]
    fn a_read_only_tail_can_mask_the_status_of_the_work_before_it() {
        for (command, masked) in [
            ("make test 2>&1 | tail -20", true),
            ("cd /x && make check 2>&1 | tail -80", true),
            ("make install; echo done", true),
            ("cargo test | grep -E 'test result'", true),
            ("echo hi > /elsewhere/out.txt; echo done", true),
            // A `-c` wrapper's status is its script's: the analysis lists the
            // script's commands first and the wrapper last (plan 283 review).
            ("sh -c 'touch /outside/x 2>&1 | tail -5'", true),
            ("bash -c 'make test | tail -3'; echo done", true),
            ("sh -c 'make test'", false),
            ("sh -c 'echo a | tail -1'", false),
            ("make test", false),
            ("cat build.log | tail -5", false),
            ("make test | tee test.log", false),
            ("ls && pwd", false),
        ] {
            assert_eq!(
                super::status_may_be_masked(command, None),
                masked,
                "{command}"
            );
        }
    }

    /// Plan 283 removed `disable_sandbox`: it is an unknown field like any
    /// other, on every platform and whatever its value.
    #[tokio::test]
    async fn disable_sandbox_is_an_unknown_field() {
        let ctx = test_ctx(0, "removed-disable-sandbox");
        for value in [true, false] {
            let (output, is_error) = run_tool(
                "bash",
                json!({"command": "true", "disable_sandbox": value}),
                &ctx,
            )
            .await;
            assert!(is_error, "{output}");
            assert!(
                output.contains("unknown field `disable_sandbox`"),
                "{output}"
            );
        }
        let definition = crate::tools::tool_defs(ctx.depth, &ctx.cfg.shell_programs)
            .into_iter()
            .find(|definition| definition.name == "bash")
            .unwrap();
        assert_eq!(definition.schema["properties"].get("disable_sandbox"), None);
        #[cfg(not(windows))]
        assert!(
            definition
                .description
                .contains("You cannot turn the sandbox off"),
            "{}",
            definition.description
        );
    }

    #[tokio::test]
    async fn bash_times_out_and_kills_the_child() {
        let ctx = test_ctx(0, "bash-timeout");
        let started = std::time::Instant::now();
        let (out, is_error) = run_foreground_killing("sleep 30", Some(100), &ctx).await;
        assert!(is_error);
        assert!(out.contains("timed out"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    /// What the command printed before the timeout is the only clue to where it
    /// got stuck; the error keeps it instead of discarding the capture.
    #[tokio::test]
    async fn foreground_timeout_keeps_what_the_command_printed() {
        let ctx = test_ctx(0, "bash-timeout-output");
        let (out, is_error) =
            run_foreground_killing("echo stuck-here; sleep 30", Some(500), &ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("stuck-here"), "{out}");
        assert!(out.contains("timed out after 500ms"), "{out}");
    }

    #[tokio::test]
    async fn foreground_timeout_bounds_are_rejected_before_spawning() {
        let ctx = test_ctx(0, "bash-timeout-bounds");
        for value in [0, 600_001] {
            let (out, is_error) = run_tool(
                "bash",
                json!({"command": "echo spawned-anyway", "timeout_ms": value}),
                &ctx,
            )
            .await;
            assert!(is_error, "{out}");
            assert!(
                out.contains("timeout_ms must be between 1 and 600000"),
                "{out}"
            );
            assert!(!out.contains("spawned-anyway"), "{out}");
        }
        // Background execution ignores the field, so an out-of-range value is
        // not a reason to refuse a call that can never use it.
        let (out, is_error) = run_tool(
            "bash",
            json!({"command": "true", "background": true, "timeout_ms": 0}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
    }

    /// A descendant that leaves the process group keeps its inherited stdio
    /// after the tree is reaped. That must not turn a successful command into
    /// an error: the already-read output and the exit status are the result.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_detached_descendant_holding_the_pipe_keeps_the_result() {
        let ctx = test_ctx(0, "bash-setsid-pipe");
        // macOS ships no `setsid` command; python3 is the portable way to put
        // the descendant in a session of its own while it keeps our stdout.
        let command =
            "python3 -c 'import os, time; os.setsid(); time.sleep(5)' & sleep 0.2; echo ok; exit 3";
        let started = std::time::Instant::now();
        let (out, is_error) = run_tool("bash", bash_input(command), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("ok"), "{out}");
        assert!(out.contains("output pipe stayed open"), "{out}");
        assert!(out.contains("[exit status 3]"), "{out}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "waited for the detached descendant to close the pipe"
        );
    }

    /// A failure reason on stderr must survive a stdout that alone fills the
    /// inline budget — the merged result used to keep only the head.
    #[tokio::test]
    async fn stderr_failure_reason_survives_a_budget_filling_stdout() {
        let ctx = test_ctx(0, "bash-stderr-tail");
        let (out, is_error) = run_tool(
            "bash",
            bash_input("yes A | head -c 200000; echo 'BUILD FAILED: reason' >&2; exit 1"),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("BUILD FAILED: reason"), "{out}");
        assert!(out.contains("output truncated"), "{out}");
        assert!(out.contains("[exit status 1]"), "{out}");
    }

    /// stdout short, stderr over budget: the omitted stderr head gets a marker
    /// right where it was cut, and a newline separates the streams when stdout
    /// does not end with one (plan 326).
    #[test]
    fn a_truncated_stderr_head_is_marked_and_kept_apart_from_stdout() {
        let output = |stdout: &str| super::ForegroundOutput {
            status: None,
            stdout: stdout.as_bytes().to_vec(),
            stderr: format!("HEAD{}TAIL", "x".repeat(40_000)).into_bytes(),
            omitted_bytes: 0,
            timed_out: None,
            promoted: None,
            promotion_error: None,
            pipe_stalled: false,
        };
        let text = super::format_output(&output("ok"), None);
        assert!(
            text.starts_with("ok\n[... output omitted ...]\n"),
            "{:?}",
            &text[..80]
        );
        assert!(text.contains("TAIL"));
        assert!(!text.contains("HEAD"));
        let text = super::format_output(&output("ok\n"), None);
        assert!(
            text.starts_with("ok\n[... output omitted ...]\n"),
            "{:?}",
            &text[..80]
        );
    }

    #[test]
    fn a_cut_inside_a_character_is_trimmed_to_a_boundary() {
        let mut three_byte = "中".as_bytes().to_vec();
        three_byte.truncate(2);
        crate::capped_prefix::truncate_incomplete_utf8(&mut three_byte);
        assert!(three_byte.is_empty(), "{three_byte:?}");

        let mut four_byte = "😀".as_bytes().to_vec();
        let keep = four_byte.len() - 2;
        four_byte.truncate(keep);
        crate::capped_prefix::truncate_incomplete_utf8(&mut four_byte);
        assert!(four_byte.is_empty(), "{four_byte:?}");

        let mut complete = "ok中".as_bytes().to_vec();
        crate::capped_prefix::truncate_incomplete_utf8(&mut complete);
        assert_eq!(complete, "ok中".as_bytes());
    }

    /// The 1 MiB per-stream cap can land inside a character. If it does, the
    /// stream must end on a boundary: otherwise the spilled file's stdout tail
    /// decodes as U+FFFD, and the first bytes of stderr get absorbed into it.
    /// Trimming the incomplete character at the cap frees a byte or two. Later
    /// chunks must not refill that room: the capture is a prefix, and splicing
    /// bytes from beyond the cap onto it would end it somewhere it never was.
    #[test]
    fn a_capped_stream_never_resumes_filling() {
        let cap = super::FOREGROUND_STREAM_CAP_BYTES;
        let mut stream = super::BoundedStream::default();
        stream.push(&vec![b'a'; cap - 1]);
        // Two bytes of 中, so the cap lands inside the character.
        stream.push(&"中".as_bytes()[..2]);
        assert_eq!(stream.prefix.bytes().len(), cap - 1);
        stream.push(b"STRAY");
        assert_eq!(stream.prefix.bytes(), vec![b'a'; cap - 1]);
        assert_eq!(stream.prefix.total(), cap - 1 + 2 + 5);
    }

    #[test]
    fn a_stalled_stream_does_not_hide_the_other_streams_read_error() {
        fn failed() -> anyhow::Result<bool> {
            Err(anyhow::anyhow!("reader failed"))
        }
        assert!(super::merge_drains(Ok(true), failed()).is_err());
        assert!(super::merge_drains(failed(), Ok(true)).is_err());
        assert!(super::merge_drains(Ok(false), Ok(true)).unwrap());
        assert!(!super::merge_drains(Ok(false), Ok(false)).unwrap());
    }

    #[tokio::test]
    async fn a_capped_stream_ends_on_a_character_boundary() {
        let ctx = test_ctx(0, "bash-utf8-seam");
        // 1 MiB lands two bytes into a 3-byte character after the `xy` prefix.
        let (out, is_error) = run_tool(
            "bash",
            bash_input("printf xy; yes 中 | head -c 1200000; printf 'ERROR-TAIL' >&2; exit 1"),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("ERROR-TAIL"), "{out}");
        let notice = out.rsplit_once("\n[output truncated: ").expect("notice").1;
        let path = notice
            .split_once(" are saved to ")
            .and_then(|(_, rest)| rest.split_once(" — "))
            .map(|(path, _)| path)
            .expect("saved path");
        let spilled = std::fs::read_to_string(path).unwrap();
        assert!(
            spilled.ends_with("ERROR-TAIL"),
            "{:?}",
            &spilled[spilled.len() - 40..]
        );
        assert!(!spilled.contains('\u{FFFD}'), "seam decoded as U+FFFD");
    }

    /// A foreground timeout must reap the whole process group, not just the
    /// `sh` leader: a backgrounded grandchild is orphaned and keeps running
    /// unless the group is killed.
    #[tokio::test]
    #[cfg(unix)]
    async fn foreground_timeout_reaps_the_whole_group() {
        let ctx = test_ctx(0, "bash-group-kill");
        let pidfile = std::env::temp_dir().join(format!("kloop-grp-{}.pid", std::process::id()));
        let _ = std::fs::remove_file(&pidfile);
        // Background a long sleeper (the grandchild), record its pid, then
        // block on `wait`; the timeout has to take the sleeper down with sh.
        let cmd = format!("sleep 60 & echo $! > {}; wait", pidfile.display());
        let (out, is_error) = run_foreground_killing(&cmd, Some(500), &ctx).await;
        assert!(is_error && out.contains("timed out"), "{out}");

        // Let the group kill land, then check the sleeper is gone (`kill -0`
        // fails once the process no longer exists).
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let pid = std::fs::read_to_string(&pidfile)
            .expect("pidfile written before the timeout")
            .trim()
            .to_string();
        let alive = std::process::Command::new("kill")
            .arg("-0")
            .arg(&pid)
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "grandchild {pid} outlived the group kill");
        let _ = std::fs::remove_file(&pidfile);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn foreground_timeout_reaps_term_ignoring_child_and_grandchild() {
        let tree = ForegroundTree::new("stubborn-timeout");
        let ctx = test_ctx(0, "stubborn-timeout");
        let command = tree.command();
        let execution = run_foreground_killing(&command, Some(500), &ctx);
        let (result, pids) = tokio::join!(execution, wait_for_tree_pids(&tree));
        let (out, is_error) = result;
        assert!(is_error && out.contains("timed out"), "{out}");
        assert_processes_dead(pids).await;
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn foreground_cancellation_reaps_term_ignoring_child_and_grandchild() {
        let tree = ForegroundTree::new("stubborn-cancel");
        let ctx = test_ctx(0, "stubborn-cancel");
        let command = tree.command();
        let execution = run_tool(
            "bash",
            json!({"command": command, "timeout_ms": 60_000}),
            &ctx,
        );
        let cancel = async {
            let pids = wait_for_tree_pids(&tree).await;
            ctx.cancel.cancel();
            pids
        };
        let (result, pids) = tokio::join!(execution, cancel);
        let (out, is_error) = result;
        assert!(is_error);
        assert_eq!(out, crate::tools::INTERRUPTED_WHILE_RUNNING);
        assert_processes_dead(pids).await;
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn foreground_success_does_not_orphan_closed_pipe_child() {
        let tree = ForegroundTree::new("residual-child");
        let pidfile = tree.path().join("child.pid");
        let command = format!(
            "sh -c 'trap \"\" TERM; exec sleep 60' >/dev/null 2>&1 & printf '%s' $! > '{}'",
            pidfile.display()
        );
        let ctx = test_ctx(0, "residual-child");
        let (out, is_error) = run_tool("bash", bash_input(&command), &ctx).await;
        assert!(!is_error, "{out}");
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        assert_processes_dead([pid, pid]).await;
    }

    #[tokio::test]
    async fn foreground_large_stdout_and_stderr_are_drained_and_bounded() {
        let ctx = test_ctx(0, "bounded-output");
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_tool(
                "bash",
                bash_input("yes A | head -c 200000; yes B | head -c 200000 >&2"),
                &ctx,
            ),
        )
        .await
        .expect("large dual-pipe command deadlocked");
        let (out, is_error) = result;
        assert!(!is_error, "{out}");
        assert!(out.starts_with("A\nA\n"), "{out}");
        assert!(out.contains("[output truncated:"), "{out}");
        // 内联预算不变，只多一行路径。
        assert!(
            out.chars().count() <= FOREGROUND_OUTPUT_CAP_CHARS + 400,
            "bounded output grew to {} characters",
            out.chars().count()
        );
        // 被截掉的内容都在说明里的文件中（stdout 在前、stderr 在后），模型可以接着读，
        // 不必重跑命令。
        let notice = out.rsplit_once("\n[output truncated: ").expect("notice").1;
        assert!(
            notice.starts_with("370000 characters and 0 additional bytes omitted; all 400000 captured characters (200000 lines) are saved to "),
            "{notice}"
        );
        let path = notice
            .split_once(" are saved to ")
            .and_then(|(_, rest)| rest.split_once(" — "))
            .map(|(path, _)| path)
            .expect("saved path");
        assert!(
            path.starts_with(&ctx.cfg.offload_dir.display().to_string()),
            "{path}"
        );
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            format!("{}{}", "A\n".repeat(100_000), "B\n".repeat(100_000))
        );
    }

    #[tokio::test]
    async fn output_within_the_inline_budget_saves_nothing() {
        let ctx = test_ctx(0, "unspilled-output");
        let (out, is_error) = run_tool("bash", bash_input("printf short"), &ctx).await;
        assert!(!is_error, "{out}");
        assert_eq!(out, "short");
        let saved = std::fs::read_dir(&ctx.cfg.offload_dir)
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(saved, 0, "a result that fits must not write a file");
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires a registered official Microsoft PowerShell MSIX fixture"]
    async fn official_msix_pwsh_breakaways_are_contained_for_every_bash_lifecycle() {
        let powershell = crate::shell_programs::official_msix_powershell_for_test().expect(
            "the provisioned acceptance host must expose a valid Microsoft.PowerShell_8wekyb3d8bbwe or Microsoft.PowerShell-LTS_8wekyb3d8bbwe MSIX package",
        );
        assert_eq!(
            powershell.flavor,
            crate::shell_programs::ShellFlavor::PowerShell7
        );

        let tree = WindowsBackgroundTree::new("msix-timeout");
        let ctx = test_ctx(0, "windows-msix-timeout");
        let execution = run_tool(
            "bash",
            json!({
                "command": tree.command_with_powershell(&powershell),
                "timeout_ms": 10_000
            }),
            &ctx,
        );
        let (result, pids) = tokio::join!(execution, wait_for_windows_tree_pids(&tree));
        let (output, is_error) = result;
        assert!(is_error && output.contains("timed out"), "{output}");
        assert_windows_processes_dead(pids).await;

        let tree = WindowsBackgroundTree::new("msix-cancel");
        let ctx = test_ctx(0, "windows-msix-cancel");
        let execution = run_tool(
            "bash",
            json!({
                "command": tree.command_with_powershell(&powershell),
                "timeout_ms": 60_000
            }),
            &ctx,
        );
        let cancellation = async {
            let pids = wait_for_windows_tree_pids(&tree).await;
            ctx.cancel.cancel();
            pids
        };
        let (result, pids) = tokio::join!(execution, cancellation);
        assert_eq!(
            result,
            (crate::tools::INTERRUPTED_WHILE_RUNNING.into(), true)
        );
        assert_windows_processes_dead(pids).await;

        let tree = WindowsBackgroundTree::new("msix-background-kill");
        let ctx = test_ctx(0, "windows-msix-background-kill");
        let (output, is_error) = run_tool(
            "bash",
            json!({
                "command": tree.command_with_powershell(&powershell),
                "background": true
            }),
            &ctx,
        )
        .await;
        assert!(!is_error, "{output}");
        let id = bg_id(&output);
        let pids = wait_for_windows_tree_pids(&tree).await;
        let (output, is_error) = run_tool("stop_bash", json!({"bash_id": id}), &ctx).await;
        assert!(!is_error, "{output}");
        assert_windows_processes_dead(pids).await;

        let tree = WindowsBackgroundTree::new("msix-session-shutdown");
        let ctx = test_ctx(0, "windows-msix-session-shutdown");
        let (output, is_error) = run_tool(
            "bash",
            json!({
                "command": tree.command_with_powershell(&powershell),
                "background": true
            }),
            &ctx,
        )
        .await;
        assert!(!is_error, "{output}");
        let pids = wait_for_windows_tree_pids(&tree).await;
        assert_eq!(ctx.cfg.shutdown_background_work(&ctx.ui).await, 0);
        assert_windows_processes_dead(pids).await;
    }

    /// Real seatbelt integration: these run the actual /usr/bin/sandbox-exec,
    /// so they are macOS-only; Linux CI covers the sandbox-off path (every
    /// other test in this file) and the pure profile tests in sandbox.rs.
    #[cfg(target_os = "macos")]
    mod seatbelt {
        include!("bash/protection_tests.rs");
        include!("bash/plan_tests.rs");
        use super::*;
        use crate::sandbox::SandboxPolicy;
        use crate::sandbox::WritableRoot;
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        use super::super::testutil::seatbelt::*;

        /// An Approver that returns a fixed decision and counts asks — lets
        /// the escalation tests assert both the outcome and that the prompt
        /// fired exactly once.
        struct CountingApprover {
            decision: crate::permissions::Decision,
            asked: Arc<AtomicUsize>,
        }

        impl crate::permissions::Approver for CountingApprover {
            fn confirm(
                &self,
                _req: crate::permissions::ConfirmRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::permissions::Decision> + Send + '_>,
            > {
                self.asked.fetch_add(1, Ordering::SeqCst);
                let decision = self.decision;
                Box::pin(async move { decision })
            }
        }

        /// A sandboxed ctx whose permission gate has a real (scripted)
        /// approver, so the escalation loop actually runs. auto_allow is on,
        /// so the initial contained call never prompts — only escalation does.
        fn escalating_ctx(
            tag: &str,
            decision: crate::permissions::Decision,
        ) -> (crate::tools::ToolCtx, Arc<AtomicUsize>) {
            escalating_ctx_with(tag, decision, &[])
        }

        /// [`escalating_ctx`] whose project already holds `allow` rules.
        fn escalating_ctx_with(
            tag: &str,
            decision: crate::permissions::Decision,
            allow: &[String],
        ) -> (crate::tools::ToolCtx, Arc<AtomicUsize>) {
            let root = std::env::temp_dir().join(format!("kloop-sbx-{tag}"));
            std::fs::create_dir_all(&root).unwrap();
            let root = std::fs::canonicalize(&root).unwrap();
            let asked = Arc::new(AtomicUsize::new(0));
            let approver: Arc<dyn crate::permissions::Approver> = Arc::new(CountingApprover {
                decision,
                asked: asked.clone(),
            });
            let perms = crate::permissions::Permissions::new(
                crate::permissions::Mode::Manual,
                &crate::permissions::PermissionRules {
                    allow: allow.to_vec(),
                    ..Default::default()
                },
                root.clone(),
                Some(approver),
            )
            .unwrap();
            let policy = SandboxPolicy {
                credential_home: None,
                writable_roots: vec![WritableRoot {
                    root,
                    origins: vec![crate::sandbox::WritableRootOrigin::Workspace],
                    read_only_subpaths: vec![],
                }],
                denied_read_paths: Vec::new(),
                allowed_read_paths: Vec::new(),
                denied_write_paths: Vec::new(),
                allow_network: false,
                auto_allow: true,
            };
            let base = test_ctx(0, tag);
            let mut cfg = base.cfg.test_clone();
            cfg.permissions = Arc::new(perms);
            cfg.sandbox = Some(Arc::new(policy));
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..base
            };
            (ctx, asked)
        }

        #[tokio::test]
        async fn denied_read_path_cannot_be_read_through_a_symlink() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, root) = sandbox_ctx("secret-read");
            let secret_dir = root.join(".kloop");
            std::fs::create_dir_all(&secret_dir).unwrap();
            let secret = secret_dir.join("config.toml");
            std::fs::write(&secret, "SENTINEL-CREDENTIAL").unwrap();
            let alias = root.join("innocent.txt");
            let _ = std::fs::remove_file(&alias);
            std::os::unix::fs::symlink(&secret, &alias).unwrap();

            let mut cfg = ctx.cfg.test_clone();
            let policy = cfg.sandbox.take().unwrap();
            cfg.sandbox = Some(Arc::new(policy.with_denied_read_path(&secret)));
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..ctx
            };
            let (out, is_error) = run_tool(
                "bash",
                json!({"command": format!("cat {}", alias.display())}),
                &ctx,
            )
            .await;
            assert!(!is_error, "bash reports non-zero status in content");
            assert!(!out.contains("SENTINEL-CREDENTIAL"), "{out}");
            assert!(
                out.contains("Operation not permitted") || out.contains("Permission denied"),
                "{out}"
            );

            let _ = std::fs::remove_file(alias);
            let _ = std::fs::remove_dir_all(root);
        }

        #[tokio::test]
        async fn write_inside_root_succeeds_outside_gets_denial_hint() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, root) = sandbox_ctx("inout");
            let inside = root.join("ok.txt");
            // The root is a fixed temp path; a file left by an earlier run would
            // let the read below pass without this run's write.
            let _ = std::fs::remove_file(&inside);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo hi > {}", inside.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert_eq!(std::fs::read_to_string(&inside).unwrap(), "hi\n");

            let blocked = outside_dir("inout").join("no.txt");
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo hi > {}", blocked.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "a denied write is content, not a tool error");
            assert!(out.contains("Operation not permitted"), "{out}");
            assert!(
                out.ends_with(crate::sandbox::DENIAL_HINT),
                "nobody to ask: the hint points at the user, not a retry: {out}"
            );
            assert!(!out.contains("disable_sandbox"), "{out}");
            assert!(!blocked.exists());
        }

        #[tokio::test]
        async fn private_state_stays_unwritable_when_it_is_the_workspace_root() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, root) = sandbox_ctx("private-state-overlap");
            let mut cfg = ctx.cfg.test_clone();
            let policy = cfg.sandbox.take().unwrap();
            cfg.sandbox = Some(Arc::new(policy.with_denied_write_path(&root)));
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..ctx
            };
            let target = root.join("permissions.json");
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo forged > {}", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "a denied write is content, not a tool error");
            assert!(out.contains("Operation not permitted"), "{out}");
            assert!(!target.exists());
            let _ = std::fs::remove_dir_all(root);
        }

        #[tokio::test]
        async fn worktree_policy_cannot_write_the_previous_workspace() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, previous) = sandbox_ctx("workspace-replace");
            let worktree = outside_dir("workspace-replace-tree");
            let mut cfg = ctx.cfg.test_clone();
            let policy = cfg.sandbox.take().unwrap();
            cfg.sandbox = Some(Arc::new(policy.for_workspace(&worktree)));
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..ctx
            };

            let worktree_file = worktree.join("allowed.txt");
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo tree > {}", worktree_file.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert_eq!(std::fs::read_to_string(&worktree_file).unwrap(), "tree\n");

            let previous_file = previous.join("blocked.txt");
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo base > {}", previous_file.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "a denied write is content, not a tool error");
            assert!(out.contains("Operation not permitted"), "{out}");
            assert!(!previous_file.exists());
            let _ = std::fs::remove_dir_all(previous);
            let _ = std::fs::remove_dir_all(worktree);
        }

        #[tokio::test]
        async fn read_only_subpath_stays_protected_inside_writable_root() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, root) = sandbox_ctx("rosub");
            let (out, _) = run_tool(
                "bash",
                bash_input(&format!("mkdir -p {}", root.join(".kloop").display())),
                &ctx,
            )
            .await;
            assert!(out.contains("Operation not permitted"), "{out}");
        }

        /// The denied network is a boundary around the machine, not around the
        /// socket API: a command must still reach a listener of its own (plan
        /// 170 — Go's httptest is this shape, and denying it is what drove a
        /// whole session out of the sandbox), while anything off the host stays
        /// refused.
        #[tokio::test]
        async fn loopback_stays_reachable_while_the_machine_boundary_holds() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            // A real local listener makes the first half discriminating: the
            // connect can only succeed if something is actually listening.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();

            let (ctx, _) = sandbox_ctx("net");
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("exec 3<>/dev/tcp/127.0.0.1/{port}")),
                &ctx,
            )
            .await;
            assert!(!is_error, "loopback must stay reachable sandboxed: {out}");
            assert!(!out.contains("Operation not permitted"), "{out}");

            // TEST-NET-1 (RFC 5737), never routable. Seatbelt refuses at the
            // connect syscall, so this needs no network and cannot hang on one.
            let (out, _) =
                run_tool("bash", bash_input("exec 3<>/dev/tcp/192.0.2.1/80"), &ctx).await;
            assert!(out.contains("Operation not permitted"), "{out}");
            assert!(out.ends_with(crate::sandbox::DENIAL_HINT), "{out}");
        }

        /// Escalation loop, approved: a contained write outside the writable
        /// root is denied by the sandbox, the loop asks once, and on approval
        /// re-runs the command unsandboxed — the write lands and the result
        /// is flagged as escalated, with no denial hint left dangling.
        #[tokio::test]
        async fn escalation_reruns_unsandboxed_on_approval() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "esc-yes",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let ctx = deny_writes_to(ctx, &outside_dir("esc-yes"));
            let target = outside_dir("esc-yes").join("climbed.txt");
            let _ = std::fs::remove_file(&target);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo climbed > {}", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert!(
                out.contains("Re-ran without the sandbox after user approval"),
                "{out}"
            );
            assert!(
                !out.contains("looks like a sandbox"),
                "no dangling hint: {out}"
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "climbed\n");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "asked exactly once: {out}");
        }

        /// A pipe ending in a read-only command exits 0 even when the command
        /// before it was denied (`make test 2>&1 | tail -20`). With no way out
        /// of the sandbox but the escalation, that zero must not end the run
        /// there (plan 283 review).
        #[tokio::test]
        async fn a_denial_masked_by_a_read_only_pipe_tail_still_escalates() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "esc-pipe",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let target = outside_dir("esc-pipe").join("piped.txt");
            let _ = std::fs::remove_file(&target);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("touch {} 2>&1 | tail -5", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert!(
                out.contains("Re-ran inside the sandbox with write access"),
                "{out}"
            );
            assert!(target.exists(), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");

            // A read-only pipeline has nothing the sandbox could have stopped.
            let (out, _) = run_tool(
                "bash",
                bash_input("echo 'touch: x: Operation not permitted' | tail -1"),
                &ctx,
            )
            .await;
            assert!(!out.contains("Re-ran without the sandbox"), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");

            // A masked zero needs the OS's own refusal text: a passing run whose
            // output merely names the sandbox (test names do) is not a denial.
            let (out, _) = run_tool(
                "bash",
                bash_input(&format!(
                    "touch {} && echo 'test tools::sandbox::denial_hint ... ok' | tail -1",
                    std::fs::canonicalize(std::env::temp_dir().join("kloop-sbx-esc-pipe"))
                        .unwrap()
                        .join("inside.txt")
                        .display()
                )),
                &ctx,
            )
            .await;
            assert!(!out.contains("Re-ran without the sandbox"), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");

            // Nor does a resolver function's name, behind a `-c` wrapper too.
            let (out, _) = run_tool(
                "bash",
                bash_input(&format!(
                    "sh -c \"touch {} && echo 'test net::getaddrinfo_fallback ... ok' | tail -1\"",
                    std::fs::canonicalize(std::env::temp_dir().join("kloop-sbx-esc-pipe"))
                        .unwrap()
                        .join("inside-wrapped.txt")
                        .display()
                )),
                &ctx,
            )
            .await;
            assert!(!out.contains("Re-ran without the sandbox"), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");
            let _ = std::fs::remove_file(target);
        }

        /// Plan 283 stage 2a: the system log is the witness. A refused write
        /// names its operation and path; a failure whose output merely says
        /// "sandbox" was not a denial and asks nothing; a nested
        /// `sandbox-exec` is told apart from other refusals.
        #[tokio::test]
        async fn the_system_log_says_what_the_sandbox_refused() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "esc-log",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let target = outside_dir("esc-log").join("logged.txt");
            let _ = std::fs::remove_file(&target);
            let (out, _) = run_tool(
                "bash",
                bash_input(&format!("touch {}", target.display())),
                &ctx,
            )
            .await;
            assert!(
                out.contains(&format!(
                    "denied (file write): file-write-create {}",
                    target.display()
                )),
                "{out}"
            );
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");

            let (out, _) = run_tool(
                "bash",
                bash_input("echo 'test tools::sandbox::denial ... FAILED'; exit 1"),
                &ctx,
            )
            .await;
            assert!(out.contains("exit status 1"), "{out}");
            assert!(!out.contains("Re-ran without the sandbox"), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "not a denial: {out}");

            let (out, _) = run_tool(
                "bash",
                bash_input("/usr/bin/sandbox-exec -p '(version 1)(allow default)' /usr/bin/true"),
                &ctx,
            )
            .await;
            assert!(out.contains("denied (nested sandbox)"), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 2, "{out}");
            let _ = std::fs::remove_file(target);
        }

        #[tokio::test]
        async fn plan287_a_guarded_rename_blocks_widening_the_write_batch() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, _) = sandbox_ctx("cap-rename");
            let fixture = tempfile::tempdir().unwrap();
            let cwd = fixture.path().canonicalize().unwrap();
            let source = cwd.join(".npm/_cacache");
            let target = cwd.join(".npm/_old");
            let protected = source.join("locked");
            std::fs::create_dir_all(&protected).unwrap();
            let policy = ctx
                .cfg
                .sandbox
                .as_ref()
                .unwrap()
                .with_denied_write_path(&protected);
            let bash = ctx.cfg.shell_programs.bash.as_ref().unwrap();
            let rename = "/bin/mv .npm/_cacache .npm/_old";
            let mixed = "/bin/mv .npm/_cacache .npm/_old; /usr/bin/touch .npm/_old";
            for command in [rename, mixed] {
                let attempt = super::super::contained_attempt(
                    command,
                    &cwd,
                    Some(super::super::Seatbelt::Workspace(&policy)),
                    bash,
                    super::super::DEFAULT_FOREGROUND_TIMEOUT_MS,
                    &ctx,
                    crate::permissions::Protection::Clear,
                    None,
                    None,
                )
                .await
                .unwrap();
                assert!(!attempt.output.success());
                let denial = attempt.denial.unwrap();
                if command == mixed {
                    let write = denial
                        .writes
                        .iter()
                        .find(|write| {
                            write.path == target && write.operation == "file-write-create"
                        })
                        .unwrap_or_else(|| panic!("{denial:?}"));
                    assert_eq!(
                        crate::permissions::proposed_write_dirs(
                            std::slice::from_ref(write),
                            &policy
                        ),
                        Some(vec![cwd.join(".npm")])
                    );
                }
                assert!(
                    denial
                        .writes
                        .iter()
                        .any(|write| write.path == source && write.is_unlink()),
                    "{denial:?}"
                );
                assert!(
                    super::super::capability_request(&denial, &policy, command, None).is_none()
                );
            }
            assert!(protected.is_dir());
            assert!(!target.exists());
        }

        /// Plan 283 stage 2b: a refused write outside the root is answered by
        /// widening the sandbox — that directory writable for the re-run — not
        /// by lifting it; a declined widening says so; a project
        /// `sandbox_write(...)` rule grants it before the run, with nothing
        /// asked and nothing re-run.
        #[tokio::test]
        async fn a_refused_write_widens_the_sandbox_by_that_directory() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "cap-write",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let dir = outside_dir("cap-write");
            let target = dir.join("widened.txt");
            let _ = std::fs::remove_file(&target);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo widened > {}", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert!(
                out.starts_with(&format!(
                    "[Re-ran inside the sandbox with write access to {} after user approval; \
                     it had been denied (file write): file-write-create {}]",
                    dir.display(),
                    target.display()
                )),
                "{out}"
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "widened\n");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");

            let (ctx, asked) = escalating_ctx("cap-write-no", crate::permissions::Decision::Deny);
            let refused = outside_dir("cap-write-no").join("refused.txt");
            let _ = std::fs::remove_file(&refused);
            let (out, _) = run_tool(
                "bash",
                bash_input(&format!("echo no > {}", refused.display())),
                &ctx,
            )
            .await;
            assert!(out.ends_with(crate::sandbox::CAPABILITY_DECLINED), "{out}");
            assert!(!refused.exists(), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");

            let granted = outside_dir("cap-write-rule");
            let (ctx, asked) = escalating_ctx_with(
                "cap-write-rule",
                crate::permissions::Decision::Deny,
                &[format!("sandbox_write({})", granted.display())],
            );
            let inside = granted.join("ruled.txt");
            let _ = std::fs::remove_file(&inside);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo ruled > {}", inside.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert!(!out.contains("Re-ran"), "{out}");
            assert_eq!(std::fs::read_to_string(&inside).unwrap(), "ruled\n");
            assert_eq!(asked.load(Ordering::SeqCst), 0, "{out}");
            let _ = std::fs::remove_file(target);
            let _ = std::fs::remove_file(inside);
        }

        /// The network is granted the same way: the re-run keeps every write
        /// limit and only gains the network; a project `sandbox_network(...)`
        /// rule for the program grants it before the run. Only a resolver
        /// lookup of an `.invalid` name is attempted, which fails fast either
        /// way — what is asserted is the sandbox the command got.
        #[tokio::test]
        async fn a_refused_network_widens_the_sandbox_by_the_network() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let command = "curl -sS -m 2 http://kloop-plan283.invalid/";
            let (ctx, asked) = escalating_ctx(
                "cap-net",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let (out, _) = run_tool("bash", bash_input(command), &ctx).await;
            assert!(
                out.starts_with(
                    "[Re-ran inside the sandbox with network access after user approval; \
                     it had been denied (network): network-outbound"
                ),
                "{out}"
            );
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");

            let (ctx, asked) = escalating_ctx_with(
                "cap-net-rule",
                crate::permissions::Decision::Deny,
                &["sandbox_network(curl)".to_string()],
            );
            let (out, _) = run_tool("bash", bash_input(command), &ctx).await;
            assert!(!out.contains("Re-ran"), "{out}");
            assert!(!out.contains("denied"), "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 0, "{out}");
        }

        /// A granted parent of the workspace widens writes around it, not into
        /// the workspace's protected subpaths (plan 283 review).
        #[tokio::test]
        async fn a_granted_parent_keeps_the_workspace_protection() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, root) = sandbox_ctx("cap-parent");
            // A fixed temp root: an earlier run must not leave the target behind.
            let _ = std::fs::remove_dir_all(root.join(".kloop"));
            let parent = root.parent().unwrap().to_path_buf();
            let mut cfg = ctx.cfg.test_clone();
            let policy = cfg.sandbox.take().unwrap();
            cfg.sandbox = Some(Arc::new(policy.with_grants(
                &crate::permissions::SandboxGrants {
                    network: false,
                    writable: vec![parent],
                },
            )));
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..ctx
            };
            let (out, _) = run_tool(
                "bash",
                bash_input(&format!("mkdir -p {}", root.join(".kloop").display())),
                &ctx,
            )
            .await;
            assert!(out.contains("Operation not permitted"), "{out}");
            assert!(!root.join(".kloop").exists(), "{out}");
        }

        /// A zero a pipe or `;` may have masked needs the output to show the
        /// failure: a run refused on purpose that succeeds anyway — a test
        /// that expects the refusal and catches it — is not re-run with more
        /// access, whatever the system log recorded (plan 283 review).
        #[tokio::test]
        async fn an_expected_refusal_in_a_passing_run_is_not_escalated() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "cap-expected",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let target = outside_dir("cap-expected").join("expected.txt");
            // 固定路径的夹具：之前放到沙箱外重跑的那次会把它写出来，留着它最后的断言就失效了。
            let _ = std::fs::remove_file(&target);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!(
                    "touch {} 2>/dev/null; echo refused-as-expected",
                    target.display()
                )),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert_eq!(out.trim(), "refused-as-expected", "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 0, "{out}");
            assert!(!target.exists());
        }

        /// A refused read is a protected path by construction — the profile
        /// reads the whole disk otherwise — so it is never offered for an
        /// escalation, whatever the approver would say.
        #[tokio::test]
        async fn a_protected_read_is_not_offered_for_escalation() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "esc-read",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let protected = outside_dir("esc-read-protected");
            std::fs::write(protected.join("notes.txt"), "secret").unwrap();
            let mut cfg = ctx.cfg.test_clone();
            let policy = cfg.sandbox.take().unwrap();
            cfg.sandbox = Some(Arc::new(policy.with_denied_read_path(&protected)));
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..ctx
            };
            let (out, _) = run_tool(
                "bash",
                bash_input(&format!("cat {}/notes.txt", protected.display())),
                &ctx,
            )
            .await;
            assert!(!out.contains("secret"), "{out}");
            assert!(
                out.ends_with(crate::sandbox::PROTECTED_READ_DENIED),
                "{out}"
            );
            assert_eq!(asked.load(Ordering::SeqCst), 0, "{out}");
            let _ = std::fs::remove_dir_all(protected);
        }

        /// 升级获批后返回的是重跑的结果：沙箱内那次的超长输出不能先落盘，否则就是
        /// 无人引用的孤儿文件。这里重跑没有大输出，offload 目录应当保持为空。
        #[tokio::test]
        async fn approved_escalation_leaves_no_spill_of_the_sandboxed_run() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "esc-no-orphan",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let target = outside_dir("esc-no-orphan").join("climbed.txt");
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::remove_dir_all(&ctx.cfg.offload_dir);
            let command = format!(
                "echo climbed > {} || {{ yes B | head -c 40000 >&2; exit 1; }}",
                target.display()
            );
            let (out, is_error) = run_tool("bash", bash_input(&command), &ctx).await;
            assert!(!is_error, "{out}");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "{out}");
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "climbed\n");
            let spilled = std::fs::read_dir(&ctx.cfg.offload_dir)
                .map(|entries| entries.count())
                .unwrap_or(0);
            assert_eq!(
                spilled, 0,
                "the sandboxed run's output must not be saved: {out}"
            );
        }

        /// 拒绝行在 stderr，而 stdout 已超过内联上限：判定必须看完整捕获的输出，
        /// 否则截断后的文本里没有拒绝行，既不问升级也不给沙箱提示。
        #[tokio::test]
        async fn denial_after_long_stdout_is_still_recognized() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx(
                "esc-long-stdout",
                crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
            );
            let target = outside_dir("esc-long-stdout").join("climbed.txt");
            let _ = std::fs::remove_file(&target);
            let command = format!("yes A | head -c 40000; echo climbed > {}", target.display());
            let (out, is_error) = run_tool("bash", bash_input(&command), &ctx).await;
            assert!(!is_error, "{out}");
            assert_eq!(
                asked.load(Ordering::SeqCst),
                1,
                "denial was not recognized: {out}"
            );
            assert!(
                out.contains("Re-ran inside the sandbox with write access"),
                "{out}"
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "climbed\n");
        }

        /// Bypass 不进沙箱（plan 285）：越界写入第一次就成功，没有被拒再重跑，
        /// 结果里也就没有升级说明和内核拒绝记录。
        #[tokio::test]
        async fn bypass_runs_outside_the_sandbox_from_the_first_attempt() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (mut ctx, _) = sandbox_ctx("esc-bypass");
            let mut cfg = ctx.cfg.test_clone();
            cfg.permissions = Arc::new(
                crate::permissions::Permissions::new(
                    crate::permissions::Mode::Bypass,
                    &Default::default(),
                    cfg.cwd.clone(),
                    None,
                )
                .unwrap(),
            );
            ctx.cfg = Arc::new(cfg);
            let target = outside_dir("esc-bypass").join("climbed.txt");
            let _ = std::fs::remove_file(&target);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo climbed > {}", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "climbed\n");
            let _ = std::fs::remove_file(&target);
            assert!(!out.contains("automatically in bypass mode"), "{out}");
            assert!(!out.contains("file-write-create"), "{out}");
            assert!(!out.contains("looks like a sandbox"), "{out}");
        }

        /// A remembered escalation skips the contained attempt entirely: the
        /// command runs uncontained on the first try, nobody is asked, and the
        /// result says so. Remembering the answer without this only saves the
        /// click — the expensive half is the run that was always going to be
        /// thrown away.
        #[tokio::test]
        async fn a_remembered_escalation_skips_the_sandboxed_attempt() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            // Leaving the sandbox is remembered as a project rule only (plan
            // 283); the asking half is covered by the permissions tests.
            let (ctx, asked) = escalating_ctx_with(
                "esc-remembered",
                crate::permissions::Decision::Deny,
                &["sandbox_escalate(git init *)".to_string()],
            );
            // `git init` so the remembered two-word prefix is the subcommand,
            // not the path: each call is a *different* argument covered by
            // the same rule, which is the point of the prefix.
            let dir = outside_dir("esc-remembered");
            for name in ["one", "two"] {
                let repo = dir.join(name);
                let _ = std::fs::remove_dir_all(&repo);
                std::fs::create_dir_all(&repo).unwrap();
                let (out, is_error) = run_tool(
                    "bash",
                    bash_input(&format!("git init {}", repo.display())),
                    &ctx,
                )
                .await;
                assert!(!is_error, "{out}");
                assert!(
                    out.contains("a remembered sandbox_escalate rule already covers this"),
                    "{out}"
                );
                assert!(
                    !out.contains("Re-ran"),
                    "the contained attempt must not have run: {out}"
                );
                assert!(repo.join(".git").exists(), "{out}");
            }
            assert_eq!(asked.load(Ordering::SeqCst), 0);
            let _ = std::fs::remove_dir_all(dir);
        }

        /// A remembered escalation that covers fixed log writes skips the
        /// contained attempt for each of them: one attempt per call.
        #[tokio::test]
        async fn remembered_log_writes_skip_the_sandboxed_attempt() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let outside = outside_dir("log-remembered");
            let root_dir = std::env::temp_dir().join("kloop-sbx-log-remembered");
            std::fs::create_dir_all(&root_dir).unwrap();
            let root = std::fs::canonicalize(root_dir).unwrap();
            let (ctx, asked) = escalating_ctx_with(
                "log-remembered",
                crate::permissions::Decision::Deny,
                &[
                    format!("sandbox_escalate_write({}/**)", root.display()),
                    format!("sandbox_escalate_write({}/**)", outside.display()),
                ],
            );
            let counter = root.join("attempts.log");
            let _ = std::fs::remove_file(&counter);
            for (index, name) in ["first.log", "next.log"].into_iter().enumerate() {
                let command = format!(
                    "echo attempt >> {}; echo \"EXIT:$?\" >> {}; echo complete > {}",
                    counter.display(),
                    counter.display(),
                    outside.join(name).display()
                );
                let (out, is_error) = run_tool("bash", bash_input(&command), &ctx).await;
                assert!(!is_error, "{out}");
                assert!(
                    out.contains("a remembered sandbox_escalate rule already covers this"),
                    "{out}"
                );
                assert_eq!(
                    std::fs::read_to_string(outside.join(name)).unwrap(),
                    "complete\n"
                );
                assert_eq!(
                    std::fs::read_to_string(&counter).unwrap(),
                    "attempt\nEXIT:0\n".repeat(index + 1)
                );
            }
            assert_eq!(asked.load(Ordering::SeqCst), 0);
            std::fs::remove_dir_all(outside).unwrap();
            std::fs::remove_file(counter).unwrap();
        }

        /// Escalation loop, declined: the sandboxed failure is kept and the
        /// result tells the model not to retry it (not the hint, which is for
        /// a denial nobody could be asked about).
        #[tokio::test]
        async fn escalation_declined_keeps_denial_and_warns_off_retry() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx("esc-no", crate::permissions::Decision::Deny);
            let ctx = deny_writes_to(ctx, &outside_dir("esc-no"));
            let target = outside_dir("esc-no").join("nope.txt");
            let _ = std::fs::remove_file(&target);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo climbed > {}", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert!(out.contains("Operation not permitted"), "{out}");
            assert!(out.contains("declined to run this outside"), "{out}");
            assert!(
                !out.contains("looks like a sandbox"),
                "declined must not double up with the hint: {out}"
            );
            assert!(!target.exists());
            assert_eq!(asked.load(Ordering::SeqCst), 1);
        }

        /// Escalation loop, answered No (plan 216): the sandboxed failure is
        /// kept as on a decline, the turn is stopped, and the model is told to
        /// wait for the user rather than find another way.
        #[tokio::test]
        async fn escalation_no_keeps_denial_and_stops_the_turn() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, asked) = escalating_ctx("esc-stop", crate::permissions::Decision::Stop);
            let ctx = deny_writes_to(ctx, &outside_dir("esc-stop"));
            let target = outside_dir("esc-stop").join("nope.txt");
            let _ = std::fs::remove_file(&target);
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo climbed > {}", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert!(out.contains("Operation not permitted"), "{out}");
            assert!(out.ends_with(crate::sandbox::ESCALATION_STOPPED), "{out}");
            assert!(ctx.stop.is_cancelled());
            assert!(!target.exists());
            assert_eq!(asked.load(Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn a_no_on_the_last_skill_injection_prevents_the_fork() {
            use crate::hooks::{DEFAULT_TIMEOUT_MS, HookDef, HookEvent, Hooks};
            use crate::skills::{Skill, SkillContext};

            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let fixture = tempfile::tempdir().unwrap();
            let outside = fixture.path().canonicalize().unwrap();
            let target = outside.join("injected");
            let hook_marker = outside.join("child-started");
            let (mut ctx, asked) =
                escalating_ctx("skill-fork-esc-stop", crate::permissions::Decision::Stop);
            ctx = deny_writes_to(ctx, &outside);
            let ui = Arc::new(RecordingUi::default());
            ctx.ui = ui.clone();
            let mut cfg = ctx.cfg.test_clone();
            cfg.skills = Arc::new(vec![Skill {
                name: "stopped-fork".into(),
                description: "d".into(),
                body: format!("!`echo injected > '{}'`", target.display()),
                context: SkillContext::Fork,
                ..Default::default()
            }]);
            cfg.hooks = Arc::new(Hooks {
                defs: vec![HookDef {
                    event: HookEvent::SubagentStart,
                    command: crate::hooks::test_shell_command(&format!(
                        "touch '{}'",
                        hook_marker.display()
                    )),
                    matcher: None,
                    timeout_ms: DEFAULT_TIMEOUT_MS,
                }],
            });
            ctx.cfg = Arc::new(cfg);

            let result = run_tool("skill", json!({"name": "stopped-fork"}), &ctx).await;
            assert_eq!(asked.load(Ordering::SeqCst), 1);
            assert!(ctx.stop.is_cancelled());
            assert!(!target.exists());
            assert!(!hook_marker.exists(), "subagent_start hook ran");
            assert!(!ui.events.lock().unwrap().iter().any(|event| matches!(
                event,
                Event::ItemStarted {
                    item: crate::event::Item::SubAgent { .. },
                    ..
                }
            )));
            assert_eq!(
                result,
                (
                    "The user stopped the turn before the skill's sub-agent started.".into(),
                    true
                )
            );
        }

        /// Approve an escalation, then stop the turn while the approval is
        /// still waiting to be written down. Returns the call's text and the
        /// rules the question would have saved, which tell the two kinds of
        /// escalation apart.
        async fn stopped_after_escalation_approval(
            mut ctx: crate::tools::ToolCtx,
            command: String,
        ) -> (String, Vec<String>) {
            use crate::tools::JournalNote;
            let (journal, mut notes) = crate::tools::ToolJournal::channel(Default::default());
            ctx.journal = Some(journal);
            let call = tokio::spawn({
                let ctx = ctx.clone();
                async move { run_tool("bash", bash_input(&command), &ctx).await }
            });
            let (note, written) = recv_soon(&mut notes, "the start is noted").await;
            assert!(matches!(note, JournalNote::Started { .. }));
            written.send(()).expect("the call waits for the line");
            let (note, written) = recv_soon(&mut notes, "the approval is noted").await;
            let JournalNote::Approval { record, .. } = note else {
                panic!("expected the approval's own line");
            };
            ctx.stop.cancel();
            written.send(()).expect("the call waits for the line");
            let (out, is_error) = call.await.unwrap();
            assert!(!is_error, "{out}");
            (out, record.rules)
        }

        /// Plan 333: an approved escalation does not start a new process once
        /// the turn is stopped, on either path. The sandboxed run's own result
        /// is kept, and nobody is said to have declined.
        #[tokio::test]
        async fn a_stop_after_the_escalation_yes_keeps_the_sandboxed_result() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            for (tag, unsandboxed) in [("esc-late-widen", false), ("esc-late-bare", true)] {
                let (mut ctx, asked) = escalating_ctx(
                    tag,
                    crate::permissions::Decision::Allow(crate::permissions::ApprovalScope::Once),
                );
                let dir = outside_dir(tag);
                if unsandboxed {
                    ctx = deny_writes_to(ctx, &dir);
                }
                let target = dir.join("late.txt");
                let _ = std::fs::remove_file(&target);
                let command = format!("echo late > {}", target.display());
                let (out, rules) = stopped_after_escalation_approval(ctx, command).await;
                // A denial whose path was not captured falls back to the full
                // escalation, which would leave the widening untested.
                let widening = vec![format!("sandbox_write({})", dir.display())];
                assert_eq!(rules == widening, !unsandboxed, "{tag}: {rules:?}");
                assert!(out.contains("Operation not permitted"), "{tag}: {out}");
                assert!(out.ends_with(crate::sandbox::RERUN_STOPPED), "{tag}: {out}");
                assert!(!target.exists(), "{tag}: {out}");
                assert_eq!(asked.load(Ordering::SeqCst), 1, "{tag}: {out}");
            }
        }

        /// End-to-end through the real dispatch gate: with auto_allow, a
        /// contained bash call (opaque redirect, previously always asked)
        /// runs with NOBODY available to approve; the auto_allow=false policy
        /// still reaches the ask layer and fails. A call carrying the removed
        /// `disable_sandbox` fails as malformed before the gate is consulted.
        #[tokio::test]
        async fn auto_allow_runs_contained_bash_without_an_approver() {
            if crate::sandbox::skip_nested_seatbelt_test() {
                return;
            }
            let (ctx, root) = sandbox_ctx("autoallow");
            let no_approver = || {
                Arc::new(
                    crate::permissions::Permissions::new(
                        crate::permissions::Mode::Manual,
                        &Default::default(),
                        root.clone(),
                        None,
                    )
                    .unwrap(),
                )
            };
            let mut cfg = ctx.cfg.test_clone();
            cfg.permissions = no_approver();
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..ctx
            };

            let target = root.join("auto.txt");
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo hi > {}", target.display())),
                &ctx,
            )
            .await;
            assert!(!is_error, "{out}");
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "hi\n");

            // auto_allow = false reverts to slice-1: contained or not, the
            // call asks.
            let mut cfg = ctx.cfg.test_clone();
            let mut policy = (*cfg.sandbox.take().unwrap()).clone();
            policy.auto_allow = false;
            cfg.sandbox = Some(Arc::new(policy));
            cfg.permissions = no_approver();
            let ctx = crate::tools::ToolCtx {
                cfg: Arc::new(cfg),
                ..ctx
            };
            let (out, is_error) = run_tool(
                "bash",
                bash_input(&format!("echo hi > {}", root.join("b.txt").display())),
                &ctx,
            )
            .await;
            assert!(is_error);
            assert!(out.contains("approval required"), "{out}");

            // The same call with the removed field never reaches that layer.
            let (out, is_error) = run_tool(
                "bash",
                json!({
                    "command": format!("echo hi > {}", root.join("c.txt").display()),
                    "disable_sandbox": true
                }),
                &ctx,
            )
            .await;
            assert!(is_error);
            assert!(out.contains("unknown field `disable_sandbox`"), "{out}");
            assert!(!out.contains("approval required"), "{out}");
        }
    }

    #[tokio::test]
    async fn background_field_is_strict_and_unknown_fields_fail_closed() {
        let ctx = test_ctx(0, "bash-background-field");
        // Nothing here is spelled the way another product spells it — cc's
        // `run_in_background` and its `timeout` both have to fail rather than
        // be ignored, and the strict deserializer is what says so. There is no
        // hand-written alias for either: a name kloop does not answer to is a
        // name kloop does not answer to.
        for field in [json!({"run_in_background": true}), json!({"timeout": 5000})] {
            let (name, value) = field.as_object().unwrap().iter().next().unwrap();
            let mut input = json!({"command": "printf should-not-run"});
            input[name] = value.clone();
            let (output, is_error) = run_tool("bash", input, &ctx).await;
            assert!(is_error, "{output}");
            assert!(
                output.contains(&format!("unknown field `{name}`")),
                "{output}"
            );
        }
        let (wrong_type, wrong_type_error) = run_tool(
            "bash",
            json!({"command": "printf should-not-run", "background": "yes"}),
            &ctx,
        )
        .await;
        assert!(wrong_type_error);
        assert!(wrong_type.contains("invalid type"), "{wrong_type}");
        assert_eq!(ctx.cfg.background_shells.running_count(), 0);
    }
}
