//! Standalone, always-background Workflow orchestration.

use std::sync::Arc;

use anyhow::Context as _;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::ToolCtx;
use super::agent_gate::AgentCallGate;
use super::background_executions::ExecutionStatus;
use super::codemode::journal::Journal;
use super::run_store::RunDir;
use super::run_store::RunId;
use super::run_store::RunLease;
use super::run_store::RunNamespace;
use super::run_store::RunStore;
use crate::config::EffectiveWorkspace;
use crate::event::BackgroundTaskKind;
use crate::event::Event;
use crate::execution_provenance::AdmissionAuthority;
use crate::execution_provenance::AdmissionOrigin;
use crate::execution_provenance::DeliveryRoute;
use crate::execution_provenance::DurableExecutionId;
use crate::execution_provenance::ExecutionKind;
use crate::execution_provenance::ExecutionProvenanceReceipt;
use crate::execution_provenance::MailboxRoute;
use crate::execution_provenance::ResolvedExecutionAdmission;
use crate::execution_provenance::TerminalOwner;
use crate::execution_provenance::TerminalRoute;
use crate::execution_provenance::TransientExecutionId;
use crate::execution_provenance::WorkflowExecutionId;
use crate::execution_provenance::WorkflowRunId;
use crate::execution_provenance::WorkspaceProvenance;
use crate::inbox::InboxItem;
use kloop_codemode::BoxFuture;
use kloop_codemode::HostBridge;
use kloop_codemode::PreparedWorkflow;
use kloop_protocol::ToolDef;

const MAX_REINJECT_CHARS: usize = 8_000;
const STOPPED_NOTE: &str = "[workflow stopped by the user] The user declined an approval in one of its agents and stopped it to say what to do instead; wait for their next message rather than re-running it.";

/// Workflow run metadata. Version 2 starts after meta strings were decoded with
/// JavaScript escape semantics; older journals keyed prompts by the old lossy
/// decode, so resuming them could re-run an agent whose input no longer matches.
const WORKFLOW_MANIFEST_VERSION: u8 = 2;

#[derive(Deserialize)]
struct WorkflowManifest {
    version: u8,
    run_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowInput {
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    args: Option<Value>,
    #[serde(default)]
    script_path: Option<String>,
    #[serde(default)]
    resume_from_run_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

#[cfg(test)]
pub(super) fn contract_parse(input: &Value) -> Result<()> {
    serde_json::from_value::<WorkflowInput>(input.clone())
        .map(|_| ())
        .map_err(Into::into)
}

pub(super) fn workflow_def() -> ToolDef {
    ToolDef {
        name: "workflow".into(),
        description: "Run an explicitly user-authorized multi-agent JavaScript Workflow in the background. Use Workflow only when the user asked for multi-agent orchestration; use run_agent for one open-ended delegate and bash for fixed tool/code batching. The script must begin with `export const meta = { name, description, phases }`; its body can use immutable args/meta plus agent(), log(), phase(), parallel(), and pipeline(). In concurrent callbacks call `scope.agent(...)`; pipeline provides scope as its fourth stage argument, and nested helpers use scope.parallel/scope.pipeline. Unscoped agent/helper calls inside concurrent callbacks fail closed so journal-v4 resume keeps stable topology IDs. Pipeline items advance independently without a stage barrier. Live agents are bounded and excess calls queue; total calls and helper input sizes have separate hard caps. Workflow scripts have no tools object, filesystem, network, process, imports, Date, or randomness. phase() only labels live progress; it is not a checkpoint, transaction, idempotency, or exactly-once boundary. Agent text remains model-generated. The tool returns a transient workflow-* stop ID plus a durable wf_* resume ID immediately; result.json is persisted and a bounded summary is delivered automatically later. Call wait_for_activity once only when you truly need to block for any activity, never as an output/status polling loop. Stop only workflow-* with stop_workflow. Resume may edit the managed script; journal v4 replays only calls whose stable ID and complete input still match, while v1, v2, v3, and future-version entries are safe cache misses. Structured agent schemas use the internal structured_output protocol. Agent options preserve string model overrides, but runtime accepts only non-blank models allowlisted by the inherited frozen provider route.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "script": {"type": "string", "maxLength": 524288},
                "args": {},
                "script_path": {"type": ["string", "null"], "minLength": 1, "description": "Managed script path returned by a previous workflow launch; use with resume_from_run_id."},
                "resume_from_run_id": {"type": ["string", "null"], "pattern": "^wf_[A-Za-z0-9_-]+$"},
                "name": {"type": ["string", "null"], "description": "Rejected: the named workflow registry is not implemented; pass script instead."},
                "description": {"type": "string", "description": "Ignored; set meta.description in the script."},
                "title": {"type": "string", "description": "Ignored; set meta.name in the script."}
            },
            "additionalProperties": false
        }),
    }
}

pub(super) fn stop_workflow_def() -> ToolDef {
    ToolDef {
        name: "stop_workflow".into(),
        description: "Stop a running Workflow by its workflow-* execution id. It ends without reporting a result. Use stop_agent for agent-*, stop_program for program-*, or stop_bash for bg-*. Do not pass the durable wf_* run id used for resume.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "workflow_id": {"type": "string", "description": "The workflow-* id returned when the Workflow launched"}
            },
            "required": ["workflow_id"],
            "additionalProperties": false
        }),
    }
}

#[cfg(test)]
async fn workflow_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    let workspace = ctx.cfg.effective_workspace();
    workflow_tool_in_workspace(input, ctx, &workspace).await
}

pub(super) async fn workflow_tool_in_workspace(
    input: &Value,
    ctx: &ToolCtx,
    workspace: &EffectiveWorkspace,
) -> Result<String> {
    // Dispatch refuses both of these first
    // ([`crate::tools::builtin::Builtin::unoffered`]); this stays as the tool's
    // own precondition, and is what the direct callers in tests see.
    if ctx.depth != 0 || !ctx.cfg.surface.workflow {
        bail!("workflow: only an enabled top-level session can launch workflows");
    }
    let parsed: WorkflowInput =
        serde_json::from_value(input.clone()).context("workflow: invalid input")?;
    if parsed.name.is_some() {
        bail!("workflow: named workflow registry is not implemented; pass script instead");
    }
    let _ignored_display_fields = (&parsed.description, &parsed.title);
    if parsed.script.is_some() && parsed.script_path.is_some() {
        bail!("workflow: pass only one of script or script_path");
    }
    if parsed.script_path.is_some() && parsed.resume_from_run_id.is_none() {
        bail!("workflow: script_path is accepted only with resume_from_run_id");
    }

    let store = RunStore::new(&ctx.cfg.offload_dir, RunNamespace::Workflow)
        .context("workflow: cannot open run store")?;
    let (run_id, run_dir, source, args, prepared) =
        if let Some(raw) = parsed.resume_from_run_id.as_deref() {
            if !raw.starts_with("wf_") || raw.len() == 3 {
                bail!("workflow: resume_from_run_id must start with wf_");
            }
            let run_id = RunId::parse(raw).context("workflow: invalid resume_from_run_id")?;
            let run_dir = store
                .open(&run_id)
                .with_context(|| format!("workflow: cannot resume {raw}"))?;
            verify_manifest(&run_dir, &run_id)?;
            let source = match (parsed.script, parsed.script_path) {
                (Some(script), None) => script,
                (None, Some(path)) => read_managed_script(&run_dir, &path)?,
                (None, None) => String::from_utf8(run_dir.read("script.js")?)
                    .context("workflow: stored script is not UTF-8")?,
                (Some(_), Some(_)) => unreachable!("checked above"),
            };
            let args = match parsed.args {
                Some(args) => args,
                None => serde_json::from_slice(&run_dir.read("args.json")?)
                    .context("workflow: stored args are invalid")?,
            };
            kloop_codemode::prepare_workflow_args(&args)?;
            let prepared = kloop_codemode::prepare_workflow(&source)?;
            (run_id, run_dir, source, args, prepared)
        } else {
            let source = parsed
                .script
                .ok_or_else(|| anyhow!("workflow: a new run requires script"))?;
            let args = parsed.args.unwrap_or(Value::Null);
            // Validate before creating any task or durable run state.
            let prepared = kloop_codemode::prepare_workflow(&source)?;
            kloop_codemode::prepare_workflow_args(&args)?;
            let run_dir = store
                .create_fresh("wf_")
                .context("workflow: cannot create run")?;
            (run_dir.id().clone(), run_dir, source, args, prepared)
        };
    let run_id_text = run_id.as_str().to_string();
    let lease = run_dir
        .acquire()
        .context("workflow: run is already active")?;
    let execution_id =
        super::provenance_store::fresh_attempt_id(&run_dir, ExecutionKind::Workflow, "workflow-")?;
    let receipt = ExecutionProvenanceReceipt::mint(ResolvedExecutionAdmission {
        session_id: &ctx.cfg.session_id,
        parent: ctx.enclosing_execution.clone(),
        execution: TransientExecutionId::Workflow(WorkflowExecutionId::parse(&execution_id)?),
        durable: Some(DurableExecutionId::Workflow(WorkflowRunId::parse(
            &run_id_text,
        )?)),
        mailbox: MailboxRoute::NotMailboxPeer,
        authority: AdmissionAuthority::new(
            ctx.cfg.local_agent.context_id(),
            ctx.cfg.agent_id().clone(),
            ctx.depth,
        ),
        parent_rollout_id: ctx.parent_rollout_id.as_deref(),
        workspace: WorkspaceProvenance::capture_current(workspace),
        origin: AdmissionOrigin::Workflow,
        terminal: TerminalRoute::new(
            TerminalOwner::BackgroundExecutions,
            DeliveryRoute::ParentInboxBody,
        ),
    })?;
    persist_inputs(&run_dir, &prepared, &source, &args)?;
    launch_workflow(ctx, run_dir, lease, prepared, args, execution_id, receipt)
}

fn read_managed_script(run_dir: &RunDir, supplied: &str) -> Result<String> {
    let expected = run_dir.file_path("script.js")?;
    let supplied = std::fs::canonicalize(supplied)
        .with_context(|| format!("workflow: cannot resolve script_path {supplied}"))?;
    let expected =
        std::fs::canonicalize(&expected).context("workflow: cannot resolve managed script path")?;
    if supplied != expected {
        bail!("workflow: script_path must be the managed script for resume_from_run_id");
    }
    String::from_utf8(run_dir.read("script.js")?).context("workflow: script is not UTF-8")
}

fn verify_manifest(run_dir: &RunDir, run_id: &RunId) -> Result<()> {
    let manifest: WorkflowManifest = serde_json::from_slice(&run_dir.read("manifest.json")?)
        .context("workflow: stored manifest is invalid")?;
    if manifest.version != WORKFLOW_MANIFEST_VERSION {
        bail!(
            "workflow: run {} was created with manifest version {}; this build requires \
             version {WORKFLOW_MANIFEST_VERSION} and will not replay its journal. Launch a new run",
            run_id.as_str(),
            manifest.version
        );
    }
    if manifest.run_id != run_id.as_str() {
        bail!("workflow: stored manifest belongs to a different run");
    }
    Ok(())
}

fn persist_inputs(
    run_dir: &RunDir,
    prepared: &PreparedWorkflow,
    source: &str,
    args: &Value,
) -> Result<()> {
    run_dir.write_atomic("script.js", source.as_bytes())?;
    run_dir.write_atomic("args.json", &serde_json::to_vec_pretty(args)?)?;
    run_dir.write_atomic(
        "manifest.json",
        &serde_json::to_vec_pretty(&json!({
            "version": WORKFLOW_MANIFEST_VERSION,
            "run_id": run_dir.id().as_str(),
            "meta": prepared.meta,
        }))?,
    )?;
    Ok(())
}

fn launch_workflow(
    ctx: &ToolCtx,
    run_dir: RunDir,
    lease: RunLease,
    prepared: PreparedWorkflow,
    args: Value,
    execution_id: String,
    receipt: Arc<ExecutionProvenanceReceipt>,
) -> Result<String> {
    let output_script = run_dir.file_path("script.js")?;
    let run_id_text = run_dir.id().as_str().to_string();
    let cancel = CancellationToken::new();
    let registration = ctx
        .cfg
        .background_executions
        .register_receipt(
            Arc::clone(&receipt),
            &prepared.meta.description,
            cancel.clone(),
        )
        .map_err(|error| anyhow!("workflow: {error}"))?;
    super::provenance_store::record_attempt(&run_dir, &receipt);
    let journal = Arc::new(Journal::open_run(run_dir.clone()));
    let ui = ctx.ui.clone();
    let background_executions = ctx.cfg.background_executions.clone();
    let parent_inbox = ctx.cfg.inbox.clone();
    let limits = ctx.cfg.program_limits;
    let mut workflow_ctx = ctx.clone();
    workflow_ctx.cancel = cancel.clone();
    // A workflow is its own background execution: a No inside its children
    // stops this workflow's remaining work, never the turn that launched it.
    let stop = CancellationToken::new();
    workflow_ctx.stop = stop.clone();
    workflow_ctx.enclosing_execution = Some(receipt.as_execution_ref());
    let description = prepared.meta.description.clone();
    let bridge = Arc::new(WorkflowBridge::new(
        workflow_ctx,
        limits,
        journal,
        execution_id.clone(),
        run_id_text.clone(),
        description.clone(),
    ));
    super::background_registry::emit(
        &ui,
        &execution_id,
        Some(&run_id_text),
        BackgroundTaskKind::Workflow,
        &description,
        ExecutionStatus::Running,
        None,
        None,
    );

    let worker_cancel = cancel.clone();
    let worker_stop = stop.clone();
    let worker = tokio::spawn(async move {
        kloop_codemode::run_workflow_with_stop(
            &prepared,
            &args,
            bridge,
            worker_cancel,
            worker_stop,
            limits,
        )
        .await
    });
    background_executions.attach_abort_registration(&registration, worker.abort_handle());
    let execution_id_for_supervisor = registration.id().to_string();
    let supervisor_run_id = run_id_text.clone();
    let supervisor_description = description.clone();
    tokio::spawn(async move {
        // The run lease must cover the terminal file publication and delivery,
        // not just the worker: a resume must not race the supervisor's writes.
        let _lease = lease;
        enum WorkflowOutcome {
            Completed(Value),
            StoppedByUser,
            Cancelled,
            Failed(String),
        }
        let outcome = match worker.await {
            Ok(Ok(_)) if cancel.is_cancelled() => WorkflowOutcome::Cancelled,
            Ok(Ok(_)) if stop.is_cancelled() => WorkflowOutcome::StoppedByUser,
            Ok(Ok(value)) => WorkflowOutcome::Completed(value),
            Ok(Err(_)) if cancel.is_cancelled() => WorkflowOutcome::Cancelled,
            Ok(Err(_)) if stop.is_cancelled() => WorkflowOutcome::StoppedByUser,
            Ok(Err(error)) => WorkflowOutcome::Failed(format!("{error:#}")),
            Err(error) if error.is_cancelled() => WorkflowOutcome::Cancelled,
            Err(error) => WorkflowOutcome::Failed(format!("workflow task panicked: {error}")),
        };
        let observed = match &outcome {
            WorkflowOutcome::Completed(_) => ExecutionStatus::Completed,
            WorkflowOutcome::StoppedByUser | WorkflowOutcome::Cancelled => ExecutionStatus::Aborted,
            WorkflowOutcome::Failed(_) => ExecutionStatus::Failed,
        };
        background_executions.finish_and_deliver(
            &registration,
            observed,
            &ui,
            &execution_id_for_supervisor,
            Some(&supervisor_run_id),
            BackgroundTaskKind::Workflow,
            &supervisor_description,
            super::background_registry::status_detail,
            |actual, deliver| {
                let finish = |terminal: ExecutionStatus,
                              summary: String,
                              path: &std::path::Path,
                              deliver: bool| {
                    let output = path.to_string_lossy().to_string();
                    let item = if deliver && !summary.is_empty() {
                        Some(InboxItem::WorkflowResult {
                            task_id: execution_id_for_supervisor.clone(),
                            run_id: supervisor_run_id.clone(),
                            summary,
                            output_path: output.clone(),
                        })
                    } else {
                        None
                    };
                    (terminal, Some(output), item)
                };
                if actual == ExecutionStatus::Aborted {
                    if !deliver {
                        return (
                            ExecutionStatus::Aborted,
                            Some(run_dir.path().to_string_lossy().to_string()),
                            None,
                        );
                    }
                    let (terminal, summary, path) = persist_stopped(&run_dir, STOPPED_NOTE);
                    return finish(terminal, summary, &path, deliver);
                }
                match outcome {
                    WorkflowOutcome::Failed(error) => {
                        let (terminal, summary, path) = persist_error(&run_dir, error);
                        finish(terminal, summary, &path, deliver)
                    }
                    WorkflowOutcome::Completed(value) if actual == ExecutionStatus::Completed => {
                        match run_dir.write_atomic(
                            "result.json",
                            &serde_json::to_vec_pretty(&value).unwrap_or_default(),
                        ) {
                            Ok(path) => finish(
                                ExecutionStatus::Completed,
                                truncate(&value.to_string(), MAX_REINJECT_CHARS),
                                &path,
                                deliver,
                            ),
                            Err(error) => {
                                let (terminal, summary, path) = persist_error(
                                    &run_dir,
                                    format!("cannot persist result: {error:#}"),
                                );
                                finish(terminal, summary, &path, deliver)
                            }
                        }
                    }
                    _ => {
                        let (terminal, summary, path) = persist_error(
                            &run_dir,
                            "workflow ended without a matching outcome".into(),
                        );
                        finish(terminal, summary, &path, deliver)
                    }
                }
            },
            &parent_inbox,
        );
    });

    Ok(format!(
        "Workflow launched in background. Workflow ID: {execution_id}\nSummary: {}\nScript file: {}\nRun ID: {}\nTo resume after editing the managed script, call workflow with script_path and resume_from_run_id.\n\nIts bounded result will be delivered automatically when it completes. Call wait_for_activity once only if you need to block for any activity, or stop it with stop_workflow {{\"workflow_id\": \"{execution_id}\"}}.",
        description,
        output_script.display(),
        run_id_text,
    ))
}

fn persist_error(run_dir: &RunDir, error: String) -> (ExecutionStatus, String, std::path::PathBuf) {
    let summary = truncate(&error, MAX_REINJECT_CHARS);
    match run_dir.write_atomic("error.txt", error.as_bytes()) {
        Ok(path) => (ExecutionStatus::Failed, summary, path),
        Err(_) => (
            ExecutionStatus::Failed,
            summary,
            run_dir.path().to_path_buf(),
        ),
    }
}

fn persist_stopped(
    run_dir: &RunDir,
    reason: &str,
) -> (ExecutionStatus, String, std::path::PathBuf) {
    let summary = truncate(reason, MAX_REINJECT_CHARS);
    match run_dir.write_atomic("error.txt", reason.as_bytes()) {
        Ok(path) => (ExecutionStatus::Aborted, summary, path),
        Err(_) => (
            ExecutionStatus::Aborted,
            summary,
            run_dir.path().to_path_buf(),
        ),
    }
}

fn truncate(text: &str, max: usize) -> String {
    kloop_protocol::clip_chars(text, max, "… (truncated; see output file)").into_owned()
}

struct WorkflowBridge {
    ctx: ToolCtx,
    agent_gate: Arc<AgentCallGate>,
    workflow_id: String,
    run_id: String,
    description: String,
}

impl WorkflowBridge {
    fn new(
        ctx: ToolCtx,
        limits: kloop_codemode::Limits,
        journal: Arc<Journal>,
        workflow_id: String,
        run_id: String,
        description: String,
    ) -> Self {
        Self {
            ctx,
            agent_gate: Arc::new(AgentCallGate::new(
                Some(journal),
                limits.max_agents,
                limits.max_concurrency,
            )),
            workflow_id,
            run_id,
            description,
        }
    }
}

impl HostBridge for WorkflowBridge {
    fn call_tool(&self, _name: String, _args: Value) -> BoxFuture<Result<Value, String>> {
        Box::pin(async { Err("Workflow scripts cannot call tools directly".into()) })
    }

    fn call_agent(
        &self,
        call_id: String,
        prompt: String,
        opts: Value,
    ) -> BoxFuture<Result<Value, String>> {
        let ctx = self.ctx.clone();
        let gate = self.agent_gate.clone();
        Box::pin(async move {
            let call_ctx = ctx.clone();
            gate.invoke(
                &ctx,
                call_id,
                prompt,
                opts,
                "workflow interrupted",
                "workflow stopped by the user",
                |max| format!("workflow exceeds the agent cap of {max}"),
                |prompt, opts| async move {
                    let schema = opts.get("schema").cloned();
                    // A plain workflow agent has the same fixed round cap as run_agent, so
                    // it does not take one; a structured agent does, and may only tighten it.
                    if schema.is_none() && opts.get("max_rounds").is_some() {
                        return Err(
                            "workflow agent: max_rounds is only accepted together with a schema"
                                .to_string(),
                        );
                    }
                    let mut input = json!({"prompt": prompt});
                    copy_option(&opts, &mut input, "agent_type", "agent_type");
                    copy_option(&opts, &mut input, "isolation", "isolation");
                    copy_option(&opts, &mut input, "model", "model");
                    if schema.is_some() {
                        copy_option(&opts, &mut input, "max_rounds", "max_rounds");
                    }
                    let workspace = call_ctx.cfg.effective_workspace();
                    match schema {
                        Some(schema) => {
                            super::subagent::structured_agent_admitted(&input, schema, &call_ctx)
                                .await
                                .map_err(|error| format!("{error:#}"))
                        }
                        None => super::subagent::run_agent_admitted(&input, &call_ctx, &workspace)
                            .await
                            .map(|admitted| super::subagent::Admitted {
                                value: Value::String(admitted.value),
                                receipt: admitted.receipt,
                                memoizable: admitted.memoizable,
                            })
                            .map_err(|error| format!("{error:#}")),
                    }
                },
            )
            .await
        })
    }

    fn log(&self, message: String) {
        self.ctx.ui.emit(&Event::Note(message));
    }

    fn phase(&self, title: String) {
        super::background_registry::emit(
            &self.ctx.ui,
            &self.workflow_id,
            Some(&self.run_id),
            BackgroundTaskKind::Workflow,
            &self.description,
            ExecutionStatus::Running,
            None,
            Some(title),
        );
    }
}

fn copy_option(opts: &Value, output: &mut Value, source: &str, target: &str) {
    if let Some(value) = opts.get(source) {
        output[target] = value.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::BackgroundTask;
    use crate::event::BackgroundTaskStatus;
    use crate::tools::testutil::*;

    fn enabled_ctx(tag: &str) -> ToolCtx {
        let mut ctx = test_ctx(0, tag);
        let mut cfg = ctx.cfg.test_clone();
        cfg.surface.workflow = true;
        let root =
            std::env::temp_dir().join(format!("kloop-workflow-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        cfg.offload_dir = root.join("offload");
        ctx.cfg = Arc::new(cfg);
        ctx
    }

    #[derive(Default)]
    struct RecordingUi {
        events: std::sync::Mutex<Vec<Event>>,
    }

    impl crate::agent::Ui for RecordingUi {
        fn emit(&self, event: &Event) {
            self.events.lock().unwrap().push(event.clone());
        }
    }

    impl RecordingUi {
        fn background(&self) -> Vec<BackgroundTask> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    Event::BackgroundTaskUpdated(task) => Some(task.clone()),
                    _ => None,
                })
                .collect()
        }
    }

    async fn wait_idle(ctx: &ToolCtx) {
        for _ in 0..400 {
            if ctx.cfg.background_executions.running_count() == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("Workflow did not reach a terminal state");
    }

    fn launch_value<'a>(launched: &'a str, prefix: &str) -> &'a str {
        launched
            .lines()
            .find_map(|line| line.split_once(prefix).map(|(_, value)| value))
            .unwrap_or_else(|| panic!("missing {prefix:?} in launch result: {launched}"))
    }

    /// Without a schema there is no round limit to set: a plain workflow agent
    /// has the same fixed cap as `run_agent` (plan 257).
    #[tokio::test]
    async fn a_plain_workflow_agent_rejects_a_round_limit() {
        let ctx = enabled_ctx("workflow-round-limit");
        let journal = Arc::new(Journal::open(std::env::temp_dir().join(format!(
            "kloop-workflow-journal-{}-rounds.jsonl",
            std::process::id()
        ))));
        let bridge = WorkflowBridge::new(
            ctx,
            kloop_codemode::Limits::default(),
            journal,
            "workflow-1".into(),
            "wf_1".into(),
            "round limit".into(),
        );
        let error = bridge
            .call_agent(
                "root/agent/0".into(),
                "inspect".into(),
                json!({"max_rounds": 5}),
            )
            .await
            .unwrap_err();
        assert!(
            error.contains("only accepted together with a schema"),
            "{error}"
        );
    }

    #[test]
    fn definition_is_standalone_and_strict() {
        let def = workflow_def();
        assert_eq!(def.name, "workflow");
        assert_eq!(def.schema["additionalProperties"], false);
        assert_eq!(def.schema["properties"]["script_path"]["minLength"], 1);
        assert_eq!(
            def.schema["properties"]["script_path"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            def.schema["properties"]["resume_from_run_id"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            def.schema["properties"]["name"]["description"],
            "Rejected: the named workflow registry is not implemented; pass script instead."
        );
        assert!(!def.description.contains("tools."));
        assert!(def.description.contains("journal-v4"));
        assert!(
            def.description
                .contains("v1, v2, v3, and future-version entries are safe cache misses")
        );
    }

    #[test]
    fn registration_is_surface_and_depth_gated() {
        let enabled = crate::config::SurfaceCapabilities {
            workflow: true,
            ..Default::default()
        };
        let enabled_names = |depth| {
            super::super::all_tool_defs(
                depth,
                &[],
                30,
                enabled,
                &crate::shell_programs::ShellPrograms::native_posix(),
            )
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>()
        };
        let depth_zero = enabled_names(0);
        assert!(depth_zero.iter().any(|name| name == "workflow"));
        assert!(depth_zero.iter().any(|name| name == "stop_workflow"));
        let depth_one = enabled_names(1);
        assert!(!depth_one.iter().any(|name| name == "workflow"));
        assert!(!depth_one.iter().any(|name| name == "stop_workflow"));

        let disabled = super::super::all_tool_defs(
            0,
            &[],
            30,
            Default::default(),
            &crate::shell_programs::ShellPrograms::native_posix(),
        );
        assert!(!disabled.iter().any(|definition| {
            matches!(definition.name.as_str(), "workflow" | "stop_workflow")
        }));
    }

    #[tokio::test]
    async fn invalid_script_fails_before_registering_a_task() {
        let ctx = enabled_ctx("workflow-invalid");
        let error = workflow_tool(&json!({"script": "return 1"}), &ctx)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("meta"), "{error:#}");
        assert_eq!(ctx.cfg.background_executions.running_count(), 0);
    }

    #[tokio::test]
    async fn invalid_inputs_and_oversized_args_never_register_tasks() {
        let mut ctx = enabled_ctx("workflow-invalid-inputs");
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        let valid = "export const meta = { name: 'valid', description: 'valid' }; return null;";
        let cases = vec![
            json!({"script": valid, "script_path": "/tmp/script.js"}),
            json!({"script_path": "/tmp/script.js"}),
            json!({}),
            json!({"name": "saved"}),
            json!({"script": valid, "unexpected": true}),
            json!({"resume_from_run_id": "program_1"}),
            json!({"resume_from_run_id": "../wf_1"}),
            json!({"resume_from_run_id": "wf_missing"}),
        ];
        for input in cases {
            assert!(
                workflow_tool(&input, &ctx).await.is_err(),
                "accepted {input}"
            );
            assert_eq!(ctx.cfg.background_executions.running_count(), 0);
            assert!(ctx.cfg.inbox.is_empty());
        }

        let error = workflow_tool(
            &json!({
                "script": valid,
                "args": {"blob": "x".repeat(512 * 1024)}
            }),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("args exceeds"), "{error:#}");
        assert_eq!(ctx.cfg.background_executions.running_count(), 0);
        assert!(ui.background().is_empty());
    }

    #[tokio::test]
    async fn workflow_launches_immediately_persists_and_reinjects() {
        let mut ctx = enabled_ctx("workflow-launch");
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'minimal', description: 'return marker', phases: [{ title: 'Run' }] }; phase('Run'); return { marker: 'ok', args };",
                "args": {"value": 53},
                "description": "ignored top-level description",
                "title": "ignored top-level title"
            }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(launched.contains("Workflow launched in background"));
        assert!(launched.contains("Summary: return marker"), "{launched}");
        assert!(!launched.contains("ignored top-level"), "{launched}");
        let launched_task_id = launch_value(&launched, "Workflow ID: ").to_string();
        let launched_run_id = launch_value(&launched, "Run ID: ").to_string();
        assert!(launched_run_id.starts_with("wf_"));
        assert_eq!(ctx.cfg.background_executions.running_count(), 1);

        wait_idle(&ctx).await;
        let items = ctx.cfg.inbox.drain();
        let [
            InboxItem::WorkflowResult {
                task_id,
                run_id,
                summary,
                output_path,
            },
        ] = items.as_slice()
        else {
            panic!("expected one Workflow result: {items:?}");
        };
        assert_eq!(task_id, &launched_task_id);
        assert_eq!(run_id, &launched_run_id);
        assert!(summary.contains("\"marker\":\"ok\""));
        let persisted: Value =
            serde_json::from_slice(&std::fs::read(output_path).unwrap()).unwrap();
        assert_eq!(persisted, json!({"marker": "ok", "args": {"value": 53}}));
        let run_dir = std::path::Path::new(output_path).parent().unwrap();
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(run_dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["version"], 2);
        assert_eq!(manifest["run_id"], launched_run_id);
        assert_eq!(manifest["meta"]["name"], "minimal");
        assert_eq!(manifest["meta"]["description"], "return marker");
        assert!(!manifest.to_string().contains("ignored top-level"));
        let provenance: Value =
            serde_json::from_slice(&std::fs::read(run_dir.join("provenance.json")).unwrap())
                .unwrap();
        assert_eq!(provenance["version"], 1);
        assert_eq!(
            provenance["durable"],
            json!({"kind": "workflow", "id": launched_run_id})
        );
        let attempts = provenance["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["execution"]["kind"], "workflow");
        assert_eq!(attempts[0]["execution"]["id"], launched_task_id);
        assert_eq!(attempts[0]["mailbox"]["kind"], "not_mailbox_peer");

        let events = ui.background();
        assert!(events.len() >= 3, "{events:?}");
        assert!(events.iter().all(|event| event.id == launched_task_id));
        assert!(
            events
                .iter()
                .all(|event| event.run_id.as_deref() == Some(launched_run_id.as_str()))
        );
        assert!(
            events
                .iter()
                .all(|event| event.description == "return marker")
        );
        assert_eq!(
            events.first().unwrap().status,
            BackgroundTaskStatus::Running
        );
        assert!(events.iter().any(|event| {
            event.status == BackgroundTaskStatus::Running && event.detail.as_deref() == Some("Run")
        }));
        assert_eq!(
            events.last().unwrap().status,
            BackgroundTaskStatus::Completed
        );
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test]
    async fn workflow_children_ignore_the_launching_turn_stop() {
        struct StopOnPhase {
            stop: CancellationToken,
            events: std::sync::Mutex<Vec<Event>>,
        }
        impl crate::agent::Ui for StopOnPhase {
            fn emit(&self, event: &Event) {
                if let Event::BackgroundTaskUpdated(task) = event
                    && task.detail.as_deref() == Some("ready")
                {
                    self.stop.cancel();
                }
                self.events.lock().unwrap().push(event.clone());
            }
        }

        let mut ctx = enabled_ctx("workflow-own-stop");
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![kloop_protocol::AssistantBlock::Text {
                text: "workflow ran".into(),
            }]),
        ]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        ctx.cfg = Arc::new(cfg);
        let ui = Arc::new(StopOnPhase {
            stop: ctx.stop.clone(),
            events: std::sync::Mutex::new(Vec::new()),
        });
        ctx.ui = ui;
        workflow_tool(
            &json!({
                "script": "export const meta = { name: 'own-stop', description: 'own stop' }; phase('ready'); return await agent('work');"
            }),
            &ctx,
        )
        .await
        .unwrap();
        wait_idle(&ctx).await;
        assert!(
            ctx.stop.is_cancelled(),
            "phase hook did not cancel the launching turn's stop"
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a workflow child must not inherit the launching turn's stop"
        );
        let items = ctx.cfg.inbox.drain();
        let [
            InboxItem::WorkflowResult {
                summary,
                output_path,
                ..
            },
        ] = items.as_slice()
        else {
            panic!("expected one Workflow result: {items:?}");
        };
        assert!(summary.contains("workflow ran"), "{summary}");
        let run_dir = std::path::Path::new(output_path).parent().unwrap();
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test]
    async fn rejected_workflow_does_not_record_an_attempt() {
        let ctx = enabled_ctx("rejected-workflow");
        let script = "export const meta = { name: 'admission', description: 'admission fence' }; return 'done';";
        let launched = workflow_tool(&json!({"script": script}), &ctx)
            .await
            .unwrap();
        let run_id = launch_value(&launched, "Run ID: ").to_string();
        let script_path = launch_value(&launched, "Script file: ").to_string();
        wait_idle(&ctx).await;
        ctx.cfg.inbox.drain();
        let run_dir = std::path::Path::new(&script_path).parent().unwrap();
        let provenance_path = run_dir.join("provenance.json");
        let before = std::fs::read(&provenance_path).unwrap();
        assert_eq!(
            ctx.cfg
                .background_executions
                .shutdown(std::time::Duration::ZERO)
                .await,
            0
        );

        let error = workflow_tool(
            &json!({"script": script, "resume_from_run_id": run_id}),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("session is closing"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(&provenance_path).unwrap(), before);
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test]
    async fn workflow_failure_persists_error_and_emits_one_terminal_event() {
        let mut ctx = enabled_ctx("workflow-failure");
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'failure', description: 'expected failure' }; phase('Failing'); throw new Error('boom-53');"
            }),
            &ctx,
        )
        .await
        .unwrap();
        let task_id = launch_value(&launched, "Workflow ID: ").to_string();
        let run_id = launch_value(&launched, "Run ID: ").to_string();
        wait_idle(&ctx).await;

        let items = ctx.cfg.inbox.drain();
        let [
            InboxItem::WorkflowResult {
                task_id: inbox_task,
                run_id: inbox_run,
                summary,
                output_path,
            },
        ] = items.as_slice()
        else {
            panic!("expected failed Workflow result: {items:?}");
        };
        assert_eq!(inbox_task, &task_id);
        assert_eq!(inbox_run, &run_id);
        assert!(summary.contains("boom-53"), "{summary}");
        assert!(output_path.ends_with("error.txt"), "{output_path}");
        assert!(
            std::fs::read_to_string(output_path)
                .unwrap()
                .contains("boom-53")
        );

        let events = ui.background();
        assert!(events.iter().all(|event| event.id == task_id));
        assert!(
            events
                .iter()
                .all(|event| event.run_id.as_deref() == Some(run_id.as_str()))
        );
        assert!(
            events
                .iter()
                .all(|event| event.description == "expected failure")
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.status != BackgroundTaskStatus::Running)
                .count(),
            1
        );
        assert_eq!(events.last().unwrap().status, BackgroundTaskStatus::Failed);
        let run_dir = std::path::Path::new(output_path).parent().unwrap();
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test]
    async fn workflow_agent_concurrency_limit_queues_excess_calls() {
        let (first_started_tx, first_started_rx) = tokio::sync::oneshot::channel();
        let (first_release_tx, first_release_rx) = tokio::sync::oneshot::channel();
        let (second_started_tx, mut second_started_rx) = tokio::sync::oneshot::channel();
        let (second_release_tx, second_release_rx) = tokio::sync::oneshot::channel();
        let mut ctx = enabled_ctx("workflow-concurrency-limit");
        let mut cfg = ctx.cfg.test_clone();
        cfg.program_limits.max_concurrency = 1;
        cfg.set_test_provider(kloop_provider::Provider::mock_scripted(vec![
            kloop_provider::MockTurn::Gate {
                started: first_started_tx,
                release: first_release_rx,
                blocks: vec![kloop_protocol::AssistantBlock::Text {
                    text: "first".into(),
                }],
            },
            kloop_provider::MockTurn::Gate {
                started: second_started_tx,
                release: second_release_rx,
                blocks: vec![kloop_protocol::AssistantBlock::Text {
                    text: "second".into(),
                }],
            },
        ]));
        ctx.cfg = Arc::new(cfg);
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'paced', description: 'paced fanout' }; return await parallel([(scope) => scope.agent('one'), (scope) => scope.agent('two')]);"
            }),
            &ctx,
        )
        .await
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), first_started_rx)
            .await
            .expect("first child did not start")
            .expect("first child start dropped");
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                &mut second_started_rx
            )
            .await
            .is_err(),
            "second child started before the only live slot was released"
        );
        first_release_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), second_started_rx)
            .await
            .expect("second child did not start after release")
            .expect("second child start dropped");
        second_release_tx.send(()).unwrap();
        wait_idle(&ctx).await;
        assert_eq!(ctx.cfg.inbox.drain().len(), 1);

        if let Some(path) = launched
            .lines()
            .find_map(|line| line.strip_prefix("Script file: "))
            .and_then(|path| std::path::Path::new(path).parent())
        {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn workflow_cancellation_releases_queued_agent_waiters() {
        let (first_started_tx, first_started_rx) = tokio::sync::oneshot::channel();
        let (first_release_tx, first_release_rx) = tokio::sync::oneshot::channel();
        let (second_started_tx, mut second_started_rx) = tokio::sync::oneshot::channel();
        let (_second_release_tx, second_release_rx) = tokio::sync::oneshot::channel();
        let mut ctx = enabled_ctx("workflow-concurrency-cancel");
        let mut cfg = ctx.cfg.test_clone();
        cfg.program_limits.max_concurrency = 1;
        cfg.set_test_provider(kloop_provider::Provider::mock_scripted(vec![
            kloop_provider::MockTurn::Gate {
                started: first_started_tx,
                release: first_release_rx,
                blocks: vec![kloop_protocol::AssistantBlock::Text {
                    text: "first".into(),
                }],
            },
            kloop_provider::MockTurn::Gate {
                started: second_started_tx,
                release: second_release_rx,
                blocks: vec![kloop_protocol::AssistantBlock::Text {
                    text: "must not start".into(),
                }],
            },
        ]));
        ctx.cfg = Arc::new(cfg);
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'cancel-paced', description: 'cancel queued fanout' }; return await parallel([(scope) => scope.agent('one'), (scope) => scope.agent('two')]);"
            }),
            &ctx,
        )
        .await
        .unwrap();
        let task_id = launch_value(&launched, "Workflow ID: ").to_string();
        tokio::time::timeout(std::time::Duration::from_secs(2), first_started_rx)
            .await
            .expect("first child did not start")
            .expect("first child start dropped");
        crate::tools::background_executions::stop_workflow_tool(
            &json!({"workflow_id": task_id}),
            &ctx,
        )
        .await
        .unwrap();
        first_release_tx.send(()).unwrap();
        wait_idle(&ctx).await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                &mut second_started_rx
            )
            .await
            .is_err(),
            "queued child sampled after Workflow cancellation"
        );
        assert!(ctx.cfg.inbox.is_empty());

        if let Some(path) = launched
            .lines()
            .find_map(|line| line.strip_prefix("Script file: "))
            .and_then(|path| std::path::Path::new(path).parent())
        {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    /// A No inside one workflow child cancels the workflow's own stop; a
    /// sibling already queued for a concurrency slot must not start afterwards.
    #[tokio::test]
    async fn stopped_workflow_does_not_start_a_queued_agent() {
        struct AnswersNo;
        impl crate::permissions::Approver for AnswersNo {
            fn confirm(
                &self,
                _: crate::permissions::ConfirmRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::permissions::Decision> + Send + '_>,
            > {
                Box::pin(async { crate::permissions::Decision::Stop })
            }
        }

        let mut ctx = enabled_ctx("workflow-child-stop");
        let (provider, seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![kloop_protocol::AssistantBlock::ToolUse {
                id: "b1".into(),
                name: "bash".into(),
                input: json!({"command": "printf x > one.txt"}),
            }]),
            kloop_provider::MockTurn::Blocks(vec![kloop_protocol::AssistantBlock::Text {
                text: "second must not run".into(),
            }]),
        ]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.program_limits.max_concurrency = 1;
        cfg.set_test_provider(provider);
        cfg.permissions = std::sync::Arc::new(
            crate::permissions::Permissions::new(
                crate::permissions::Mode::Manual,
                &Default::default(),
                cfg.cwd.clone(),
                Some(std::sync::Arc::new(AnswersNo)),
            )
            .unwrap(),
        );
        ctx.cfg = std::sync::Arc::new(cfg);
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        workflow_tool(
            &json!({
                "script": "export const meta = { name: 'stop-paced', description: 'stop queued fanout' }; return await parallel([(scope) => scope.agent('one'), (scope) => scope.agent('two')]);"
            }),
            &ctx,
        )
        .await
        .unwrap();
        wait_idle(&ctx).await;
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a queued workflow child sampled after the workflow was stopped"
        );
        let subagent_starts = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    Event::ItemStarted {
                        item: crate::event::Item::SubAgent { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            subagent_starts, 1,
            "a queued workflow child was registered after the workflow was stopped"
        );
        let items = ctx.cfg.inbox.drain();
        assert!(
            items
                .iter()
                .all(|item| !format!("{item:?}").contains("second must not run")),
            "{items:?}"
        );
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!(
            "kloop-workflow-test-{}-workflow-child-stop",
            std::process::id()
        )));
    }

    /// An unawaited child can receive a No after the script returns. Delivery
    /// must wait for that verdict and give the parent the stop reason.
    #[tokio::test]
    async fn workflow_stopped_by_child_no_is_cancelled_and_keeps_reason() {
        struct AnswersNo;
        impl crate::permissions::Approver for AnswersNo {
            fn confirm(
                &self,
                _: crate::permissions::ConfirmRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::permissions::Decision> + Send + '_>,
            > {
                Box::pin(async { crate::permissions::Decision::Stop })
            }
        }

        let mut ctx = enabled_ctx("workflow-child-no-terminal");
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        let (started, sampling_started) = tokio::sync::oneshot::channel();
        let (release, release_sampling) = tokio::sync::oneshot::channel();
        let provider =
            kloop_provider::Provider::mock_scripted(vec![kloop_provider::MockTurn::Gate {
                started,
                release: release_sampling,
                blocks: vec![kloop_protocol::AssistantBlock::ToolUse {
                    id: "b1".into(),
                    name: "bash".into(),
                    input: json!({"command": "printf x > one.txt"}),
                }],
            }]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        cfg.permissions = std::sync::Arc::new(
            crate::permissions::Permissions::new(
                crate::permissions::Mode::Manual,
                &Default::default(),
                cfg.cwd.clone(),
                Some(std::sync::Arc::new(AnswersNo)),
            )
            .unwrap(),
        );
        ctx.cfg = std::sync::Arc::new(cfg);
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'stop-terminal', description: 'stop terminal' }; agent('one'); phase('returning'); return 'done';"
            }),
            &ctx,
        )
        .await
        .unwrap();
        let script_path = launch_value(&launched, "Script file: ").to_string();
        let run_dir = std::path::Path::new(&script_path)
            .parent()
            .unwrap()
            .to_path_buf();
        tokio::time::timeout(std::time::Duration::from_secs(2), sampling_started)
            .await
            .expect("the child did not start")
            .unwrap();
        assert!(
            ui.background()
                .iter()
                .any(|event| { event.detail.as_deref() == Some("returning") })
        );
        assert_eq!(ctx.cfg.background_executions.running_count(), 1);
        assert!(!run_dir.join("result.json").exists());
        release.send(()).unwrap();
        wait_idle(&ctx).await;
        let events = ui.background();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.status == BackgroundTaskStatus::Cancelled)
                .count(),
            1,
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| event.status == BackgroundTaskStatus::Completed),
            "{events:?}"
        );
        assert!(!run_dir.join("result.json").exists());
        let error = std::fs::read_to_string(run_dir.join("error.txt")).unwrap();
        assert!(error.contains("workflow stopped by the user"), "{error}");
        let items = ctx.cfg.inbox.drain();
        let [
            InboxItem::WorkflowResult {
                summary,
                output_path,
                ..
            },
        ] = items.as_slice()
        else {
            panic!("expected one stopped Workflow result: {items:?}");
        };
        assert!(
            summary.contains("workflow stopped by the user"),
            "{summary}"
        );
        assert!(output_path.ends_with("error.txt"), "{output_path}");
        let _ = std::fs::remove_dir_all(run_dir);
    }

    /// A workflow script that suspends on a never-settling promise after its
    /// child was stopped by a No must still end, keep its reason and release
    /// the run lease.
    #[tokio::test]
    async fn workflow_stops_suspended_script_after_child_no() {
        struct AnswersNo;
        impl crate::permissions::Approver for AnswersNo {
            fn confirm(
                &self,
                _: crate::permissions::ConfirmRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::permissions::Decision> + Send + '_>,
            > {
                Box::pin(async { crate::permissions::Decision::Stop })
            }
        }

        let mut ctx = enabled_ctx("workflow-child-no-suspended");
        let ui = Arc::new(RecordingUi::default());
        ctx.ui = ui.clone();
        let (provider, _seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![kloop_protocol::AssistantBlock::ToolUse {
                id: "b1".into(),
                name: "bash".into(),
                input: json!({"command": "printf x > one.txt"}),
            }]),
        ]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        cfg.permissions = std::sync::Arc::new(
            crate::permissions::Permissions::new(
                crate::permissions::Mode::Manual,
                &Default::default(),
                cfg.cwd.clone(),
                Some(std::sync::Arc::new(AnswersNo)),
            )
            .unwrap(),
        );
        ctx.cfg = std::sync::Arc::new(cfg);
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'stop-suspended', description: 'stop suspended' }; await agent('one'); await new Promise(() => {}); return 'never';"
            }),
            &ctx,
        )
        .await
        .unwrap();
        let run_id = launch_value(&launched, "Run ID: ").to_string();
        let script_path = launch_value(&launched, "Script file: ").to_string();
        let run_dir = std::path::Path::new(&script_path)
            .parent()
            .unwrap()
            .to_path_buf();
        wait_idle(&ctx).await;
        let events = ui.background();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.status == BackgroundTaskStatus::Cancelled)
                .count(),
            1,
            "{events:?}"
        );
        assert!(!run_dir.join("result.json").exists());
        let error = std::fs::read_to_string(run_dir.join("error.txt")).unwrap();
        assert!(error.contains("workflow stopped by the user"), "{error}");
        let store = RunStore::new(&ctx.cfg.offload_dir, RunNamespace::Workflow).unwrap();
        let run = store.open(&RunId::parse(&run_id).unwrap()).unwrap();
        drop(
            run.acquire()
                .expect("run lease must be released after stop"),
        );
        let items = ctx.cfg.inbox.drain();
        let [InboxItem::WorkflowResult { summary, .. }] = items.as_slice() else {
            panic!("expected one stopped Workflow result: {items:?}");
        };
        assert!(
            summary.contains("workflow stopped by the user"),
            "{summary}"
        );
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test]
    async fn stopped_workflow_has_one_cancelled_terminal_and_no_inbox_result() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let mut ctx = enabled_ctx("workflow-stop");
        let ui = Arc::new(RecordingUi::default());
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(kloop_provider::Provider::mock_scripted(vec![
            kloop_provider::MockTurn::Gate {
                started: started_tx,
                release: release_rx,
                blocks: vec![kloop_protocol::AssistantBlock::Text {
                    text: "too late".into(),
                }],
            },
        ]));
        ctx.cfg = Arc::new(cfg);
        ctx.ui = ui.clone();
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'stop', description: 'blocked child' }; return await agent('wait');"
            }),
            &ctx,
        )
        .await
        .unwrap();
        let task_id = launch_value(&launched, "Workflow ID: ").to_string();
        tokio::time::timeout(std::time::Duration::from_secs(2), started_rx)
            .await
            .expect("child sampling did not start")
            .expect("child sampling gate dropped");
        crate::tools::background_executions::stop_workflow_tool(
            &json!({"workflow_id": task_id}),
            &ctx,
        )
        .await
        .unwrap();
        let _ = release_tx.send(());
        wait_idle(&ctx).await;

        assert!(ctx.cfg.inbox.is_empty());
        let events = ui.background();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.status == BackgroundTaskStatus::Cancelled)
                .count(),
            1
        );
        assert!(
            !events
                .iter()
                .any(|event| event.status == BackgroundTaskStatus::Completed)
        );
        if let Some(path) = launched
            .lines()
            .find_map(|line| line.strip_prefix("Script file: "))
            .and_then(|path| std::path::Path::new(path).parent())
        {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn shutdown_cancels_workflow_without_late_delivery() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let mut ctx = enabled_ctx("workflow-shutdown");
        let ui = Arc::new(RecordingUi::default());
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(kloop_provider::Provider::mock_scripted(vec![
            kloop_provider::MockTurn::Gate {
                started: started_tx,
                release: release_rx,
                blocks: vec![kloop_protocol::AssistantBlock::Text {
                    text: "too late".into(),
                }],
            },
        ]));
        ctx.cfg = Arc::new(cfg);
        ctx.ui = ui.clone();
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'shutdown', description: 'shutdown child' }; return await agent('wait');"
            }),
            &ctx,
        )
        .await
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), started_rx)
            .await
            .expect("child sampling did not start")
            .expect("child sampling gate dropped");
        assert_eq!(
            ctx.cfg
                .background_executions
                .shutdown(std::time::Duration::from_secs(1))
                .await,
            0
        );
        let _ = release_tx.send(());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(ctx.cfg.inbox.is_empty());
        let events = ui.background();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.status == BackgroundTaskStatus::Cancelled)
                .count(),
            1
        );
        assert!(
            !events
                .iter()
                .any(|event| event.status == BackgroundTaskStatus::Completed)
        );
        let script_path = launch_value(&launched, "Script file: ");
        if let Some(path) = std::path::Path::new(script_path).parent() {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn resume_refuses_a_run_from_the_previous_manifest_format() {
        let ctx = enabled_ctx("workflow-old-manifest");
        let launched = workflow_tool(
            &json!({
                "script": "export const meta = { name: 'old', description: 'old format' }; return 1;"
            }),
            &ctx,
        )
        .await
        .unwrap();
        let run_id = launch_value(&launched, "Run ID: ").to_string();
        let script_path = launch_value(&launched, "Script file: ").to_string();
        wait_idle(&ctx).await;
        ctx.cfg.inbox.drain();
        let run_dir = std::path::Path::new(&script_path).parent().unwrap();
        let manifest_path = run_dir.join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["version"] = json!(1);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

        let error = workflow_tool(
            &json!({
                "script_path": script_path,
                "resume_from_run_id": run_id
            }),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("manifest version 1"),
            "{error:#}"
        );
        assert!(error.to_string().contains("Launch a new run"), "{error:#}");
        assert_eq!(ctx.cfg.background_executions.running_count(), 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&std::fs::read(&manifest_path).unwrap()).unwrap()["version"],
            json!(1),
            "a refused resume must not rewrite the old manifest"
        );
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test]
    async fn resume_replays_json_objects_and_misses_after_script_edit() {
        let script = "export const meta = { name: 'resume', description: 'resume object' }; const value = await agent('return count', { schema: { type: 'object', properties: { count: { type: 'integer' } }, required: ['count'], additionalProperties: false } }); return { got: value.count };";
        let changed_script = "export const meta = { name: 'resume', description: 'resume object' }; const value = await agent('return changed count', { schema: { type: 'object', properties: { count: { type: 'integer' } }, required: ['count'], additionalProperties: false } }); return { got: value.count };";
        let mut ctx = enabled_ctx("workflow-resume");
        let (provider, first_seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![kloop_protocol::AssistantBlock::ToolUse {
                id: "structured-first".into(),
                name: "structured_output".into(),
                input: json!({"count": 7}),
            }]),
        ]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        ctx.cfg = Arc::new(cfg);
        let launched = workflow_tool(&json!({"script": script}), &ctx)
            .await
            .unwrap();
        let run_id = launch_value(&launched, "Run ID: ").to_string();
        let script_path = launch_value(&launched, "Script file: ").to_string();
        wait_idle(&ctx).await;
        assert_eq!(first_seen.lock().unwrap().len(), 1);
        let first = ctx.cfg.inbox.drain();
        assert!(matches!(
            first.as_slice(),
            [InboxItem::WorkflowResult { summary, .. }] if summary.contains("\"got\":7")
        ));
        let run_dir = std::path::Path::new(&script_path).parent().unwrap();
        let first_sidecar: Value =
            serde_json::from_slice(&std::fs::read(run_dir.join("provenance.json")).unwrap())
                .unwrap();
        let first_workflow_id = first_sidecar["attempts"][0]["execution"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let journal_line =
            std::fs::read_to_string(run_dir.join(crate::tools::codemode::journal::JOURNAL_FILE))
                .unwrap();
        let journal_entry: Value = serde_json::from_str(journal_line.trim()).unwrap();
        assert_eq!(journal_entry["provenance"]["execution"]["kind"], "agent");
        assert_eq!(
            journal_entry["provenance"]["parent"]["execution"]["id"],
            first_workflow_id
        );
        assert_eq!(journal_entry["provenance"]["mailbox"]["kind"], "agent");

        let (provider, hit_seen) = kloop_provider::Provider::mock_recording(Vec::new());
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        ctx.cfg = Arc::new(cfg);
        workflow_tool(
            &json!({
                "script_path": script_path,
                "resume_from_run_id": run_id
            }),
            &ctx,
        )
        .await
        .unwrap();
        wait_idle(&ctx).await;
        assert!(
            hit_seen.lock().unwrap().is_empty(),
            "cache hit sampled provider"
        );
        let hit = ctx.cfg.inbox.drain();
        assert!(matches!(
            hit.as_slice(),
            [InboxItem::WorkflowResult { summary, .. }] if summary.contains("\"got\":7")
        ));
        let resumed_sidecar: Value =
            serde_json::from_slice(&std::fs::read(run_dir.join("provenance.json")).unwrap())
                .unwrap();
        let resumed_attempts = resumed_sidecar["attempts"].as_array().unwrap();
        assert_eq!(resumed_attempts.len(), 2);
        assert_eq!(resumed_attempts[0]["execution"]["id"], first_workflow_id);
        assert_ne!(
            resumed_attempts[1]["execution"]["id"],
            resumed_attempts[0]["execution"]["id"]
        );

        let error = workflow_tool(
            &json!({
                "script_path": script_path,
                "resume_from_run_id": run_id,
                "args": {"blob": "x".repeat(512 * 1024)}
            }),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("args exceeds"), "{error:#}");
        assert_eq!(ctx.cfg.background_executions.running_count(), 0);

        std::fs::write(&script_path, changed_script).unwrap();
        let (provider, miss_seen) = kloop_provider::Provider::mock_recording(vec![
            kloop_provider::MockTurn::Blocks(vec![kloop_protocol::AssistantBlock::ToolUse {
                id: "structured-changed".into(),
                name: "structured_output".into(),
                input: json!({"count": 9}),
            }]),
        ]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        ctx.cfg = Arc::new(cfg);
        workflow_tool(
            &json!({
                "script_path": script_path,
                "resume_from_run_id": run_id
            }),
            &ctx,
        )
        .await
        .unwrap();
        wait_idle(&ctx).await;
        assert_eq!(miss_seen.lock().unwrap().len(), 1);
        let miss = ctx.cfg.inbox.drain();
        let [
            InboxItem::WorkflowResult {
                summary,
                output_path,
                ..
            },
        ] = miss.as_slice()
        else {
            panic!("expected resumed Workflow result: {miss:?}");
        };
        assert!(summary.contains("\"got\":9"), "{summary}");
        let run_dir = std::path::Path::new(output_path).parent().unwrap();
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test]
    async fn workflow_structured_agent_returns_object_and_journals_value() {
        let mut ctx = enabled_ctx("workflow-structured");
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(kloop_provider::Provider::mock(vec![vec![
            kloop_protocol::AssistantBlock::ToolUse {
                id: "structured-1".into(),
                name: "structured_output".into(),
                input: json!({"count": 7}),
            },
        ]]));
        ctx.cfg = Arc::new(cfg);
        workflow_tool(
            &json!({
                "script": "export const meta = { name: 'structured', description: 'structured child' }; const value = await agent('return count', { schema: { type: 'object', properties: { count: { type: 'integer' } }, required: ['count'], additionalProperties: false } }); return { got: value.count };"
            }),
            &ctx,
        )
        .await
        .unwrap();
        for _ in 0..400 {
            if ctx.cfg.background_executions.running_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let items = ctx.cfg.inbox.drain();
        let [
            InboxItem::WorkflowResult {
                summary,
                output_path,
                ..
            },
        ] = items.as_slice()
        else {
            panic!("expected structured Workflow result: {items:?}");
        };
        assert!(summary.contains("\"got\":7"), "{summary}");
        let run_dir = std::path::Path::new(output_path).parent().unwrap();
        let journal =
            std::fs::read_to_string(run_dir.join(crate::tools::codemode::journal::JOURNAL_FILE))
                .unwrap();
        assert!(journal.contains("\"result\":{\"count\":7}"), "{journal}");
        let _ = std::fs::remove_dir_all(run_dir);
    }
}
