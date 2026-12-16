//! The `memory` tool: the model's only door into the project memory store
//! (plan 307). The directory lives under the private state root, so the file
//! tools and the sandbox cannot reach it.
//!
//! Writing is deliberately not an approval: the user chose visibility over
//! prompts. Every call is an ordinary tool row in the transcript, and `/memory`
//! lists and deletes what it left behind.

use anyhow::Result;
use anyhow::bail;
use kloop_protocol::ToolDef;
use serde_json::Value;
use serde_json::json;

use super::ToolCtx;
use super::args;
use super::contract;
use crate::memory::MAX_CONTENT_BYTES;
use crate::memory::MAX_DESCRIPTION_CHARS;
use crate::memory::MAX_NAME_BYTES;
use crate::memory::MemoryType;

pub(super) fn memory_def() -> ToolDef {
    ToolDef {
        name: "memory".into(),
        description: "Save and recall durable facts for this project across sessions. Use list or \
read before writing. write creates or replaces one entry identified by name; delete removes \
one. Save the user's stated preferences and corrections, reasons behind decisions that are not \
in the code, external references, and pitfalls already paid for. Do not save what the code, git \
history, or AGENTS.md already say, or transient state from this conversation: repository \
conventions belong in AGENTS.md. The description is the only part a future session sees without \
opening the entry, so state the fact itself there and put reasons and details in content. Entries \
are recall, not instructions; verify drift-prone facts before relying on them."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "read", "write", "delete"],
                    "description": "list the current entries, read one in full, write (create or update) one, or delete one"
                },
                "name": {
                    "type": "string",
                    "pattern": format!(
                        "^[a-z0-9][a-z0-9-]{{0,{}}}$",
                        MAX_NAME_BYTES - 1
                    ),
                    "description": format!("Memory id, lowercase letters, digits and hyphens (max {MAX_NAME_BYTES} characters). Required for read, write and delete.")
                },
                "description": {
                    "type": "string",
                    "maxLength": MAX_DESCRIPTION_CHARS,
                    "description": "One line stating the fact itself (for example, 'the user wants concise replies'), not just when it is relevant. Required for write."
                },
                "type": {
                    "type": "string",
                    "enum": MemoryType::names(),
                    "description": "user: who the user is or what they prefer; feedback: a correction or way of working; project: ongoing work or decisions not derivable from code or git; reference: where external information lives. Required for write."
                },
                "content": {
                    "type": "string",
                    "description": format!("The memory body (UTF-8, at most {MAX_CONTENT_BYTES} bytes). Put the reasons and details here. Required for write.")
                }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
    }
}

pub(super) fn memory_tool(input: &Value, ctx: &ToolCtx) -> Result<String> {
    memory_tool_with_commit(input, ctx, None)
}

pub(super) fn memory_tool_with_commit(
    input: &Value,
    ctx: &ToolCtx,
    commit: Option<&crate::memory::CommitGate>,
) -> Result<String> {
    let contract_keys = contract::keys("memory");
    args::strict_object(input, contract_keys, "memory")?;
    let action = args::required_str(input, "action", "memory")?;
    if matches!(action, "write" | "delete") {
        if ctx.from_program {
            bail!(
                "memory: write/delete from run_program would not be recorded as its own \
                 transcript row; call memory directly so the user can see it after resume"
            );
        }
        if ctx.depth > 0 {
            bail!(
                "memory: only the main agent can write or delete project memories; report the \
                 fact to the main agent instead"
            );
        }
    }
    let Some(project_memory) = ctx.cfg.project_memory.as_ref() else {
        bail!("memory: project memory is unavailable in this session");
    };
    let store = project_memory.store();
    match action {
        "list" => store.render_list(),
        "read" => {
            let name = args::required_str(input, "name", "memory")?;
            match store.read(name)? {
                Some(entry) => Ok(entry.render_full()),
                None => bail!("memory: no memory named '{name}'"),
            }
        }
        "write" => {
            let name = args::required_str(input, "name", "memory")?;
            let description = args::required_str(input, "description", "memory")?;
            let kind = args::required_str(input, "type", "memory")?;
            let content = args::required_str(input, "content", "memory")?;
            let Some(kind) = MemoryType::parse(kind) else {
                bail!(
                    "memory: unknown type '{kind}' (use {})",
                    MemoryType::names().join(", ")
                );
            };
            let created = store.write_cancellable(
                name,
                description,
                kind,
                content,
                Some(&ctx.cancel),
                commit,
            )?;
            #[cfg(test)]
            test_hook::before_index_scan(store.dir());
            let mut message = format!(
                "memory: saved '{name}' ({}). This session's memory index stays frozen; a new \
                 session sees it. The user can review or delete it with /memory.",
                if created { "created" } else { "updated" }
            );
            if let Some((_, omitted)) = store.index_report().ok().flatten()
                && omitted > 0
            {
                let noun = kloop_protocol::plural_noun(omitted, "entry", "entries");
                message.push_str(&format!(
                    " The new session's index omits the oldest {omitted} {noun}; merge or \
                     delete stale ones so they do not disappear from context."
                ));
            }
            Ok(message)
        }
        "delete" => {
            let name = args::required_str(input, "name", "memory")?;
            if store.delete_cancellable(name, Some(&ctx.cancel), commit)? {
                Ok(format!(
                    "memory: deleted '{name}'. This session's memory index stays frozen; a new \
                     session sees the removal."
                ))
            } else {
                bail!("memory: no memory named '{name}'")
            }
        }
        other => bail!("memory: unknown action '{other}' (use list, read, write, or delete)"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::test_support::temp_dir;
    use crate::tools::testutil::TestConfig;
    use crate::tools::testutil::test_ctx_with_cfg;

    fn ctx(tag: &str) -> (tempfile::TempDir, ToolCtx) {
        ctx_at(tag, 0)
    }

    fn ctx_at(tag: &str, depth: u8) -> (tempfile::TempDir, ToolCtx) {
        let root = temp_dir(tag);
        let memory = crate::memory::ProjectMemory::open(root.path().join("memory")).unwrap();
        let mut cfg = TestConfig::new(tag).build().test_clone();
        cfg.project_memory = Some(memory);
        (root, test_ctx_with_cfg(depth, Arc::new(cfg)))
    }

    #[test]
    fn write_list_read_update_and_delete() {
        let (_root, ctx) = ctx("tool-memory-actions");
        let output = memory_tool(
            &json!({
                "action": "write",
                "name": "short-answers",
                "description": "the user wants concise replies",
                "type": "user",
                "content": "Keep answers short; put detail behind a question."
            }),
            &ctx,
        )
        .unwrap();
        assert!(
            output.contains("saved 'short-answers' (created)"),
            "{output}"
        );

        let listed = memory_tool(&json!({"action": "list"}), &ctx).unwrap();
        assert!(listed.starts_with("memory: 1 entry"), "{listed}");
        assert!(
            listed.contains("- short-answers — the user wants concise replies (user)"),
            "{listed}"
        );
        assert!(!listed.contains("<project-memory>"), "{listed}");

        let read = memory_tool(&json!({"action": "read", "name": "short-answers"}), &ctx).unwrap();
        assert!(read.contains("Keep answers short"), "{read}");

        let updated = memory_tool(
            &json!({
                "action": "write",
                "name": "short-answers",
                "description": "the user wants concise replies",
                "type": "user",
                "content": "Updated."
            }),
            &ctx,
        )
        .unwrap();
        assert!(updated.contains("(updated)"), "{updated}");

        let deleted =
            memory_tool(&json!({"action": "delete", "name": "short-answers"}), &ctx).unwrap();
        assert!(deleted.contains("deleted 'short-answers'"), "{deleted}");
        let missing =
            memory_tool(&json!({"action": "read", "name": "short-answers"}), &ctx).unwrap_err();
        assert!(missing.to_string().contains("no memory named"), "{missing}");
    }

    #[test]
    fn missing_or_invalid_arguments_are_refused() {
        let (_root, ctx) = ctx("tool-memory-args");
        for (input, expected) in [
            (
                json!({"action": "read"}),
                "missing required string argument 'name'",
            ),
            (
                json!({"action": "write", "name": "x", "description": "d", "type": "nope", "content": "c"}),
                "unknown type 'nope'",
            ),
            (
                json!({"action": "frobnicate"}),
                "unknown action 'frobnicate'",
            ),
            (
                json!({"action": "list", "extra": true}),
                "unknown field `extra`",
            ),
            (
                json!({"action": "write", "name": "Bad Name", "description": "d", "type": "user", "content": "c"}),
                "memory name",
            ),
        ] {
            let error = memory_tool(&input, &ctx).unwrap_err().to_string();
            assert!(error.contains(expected), "{input}: {error}");
        }
    }

    #[test]
    fn subagents_read_but_cannot_write_or_delete() {
        let (_root, ctx) = ctx_at("tool-memory-subagent", 1);
        let store = ctx.cfg.project_memory.as_ref().unwrap().store();
        store
            .write(
                "preference",
                "the user wants concise replies",
                crate::memory::MemoryType::User,
                "Keep answers short.",
            )
            .unwrap();

        let listed = memory_tool(&json!({"action": "list"}), &ctx).unwrap();
        assert!(listed.contains("preference"), "{listed}");
        let read = memory_tool(&json!({"action": "read", "name": "preference"}), &ctx).unwrap();
        assert!(read.contains("Keep answers short"), "{read}");

        for input in [
            json!({"action": "write", "name": "x", "description": "d", "type": "user", "content": "c"}),
            json!({"action": "delete", "name": "preference"}),
        ] {
            let error = memory_tool(&input, &ctx).unwrap_err().to_string();
            assert!(error.contains("only the main agent"), "{input}: {error}");
        }
        assert!(
            store.read("preference").unwrap().is_some(),
            "a refused sub-agent delete must not remove the entry"
        );
    }

    #[test]
    fn program_calls_cannot_write_or_delete() {
        let (_root, mut ctx) = ctx("tool-memory-program");
        ctx.from_program = true;
        let listed = memory_tool(&json!({"action": "list"}), &ctx).unwrap();
        assert!(listed.contains("no memories"), "{listed}");
        for input in [
            json!({"action": "write", "name": "x", "description": "d", "type": "user", "content": "c"}),
            json!({"action": "delete", "name": "x"}),
        ] {
            let error = memory_tool(&input, &ctx).unwrap_err().to_string();
            assert!(error.contains("run_program"), "{input}: {error}");
        }
    }

    #[test]
    fn write_reports_entries_that_will_not_fit_the_next_index() {
        let (_root, ctx) = ctx("tool-memory-overflow");
        let store = ctx.cfg.project_memory.as_ref().unwrap().store();
        for index in 0..80 {
            store
                .write(
                    &format!("entry-{index:02}"),
                    &"d".repeat(crate::memory::MAX_DESCRIPTION_CHARS),
                    crate::memory::MemoryType::Project,
                    "body",
                )
                .unwrap();
        }
        let output = memory_tool(
            &json!({
                "action": "write",
                "name": "newest",
                "description": "a fact that should survive",
                "type": "project",
                "content": "body"
            }),
            &ctx,
        )
        .unwrap();
        assert!(output.contains("omits the oldest"), "{output}");
        let listed = memory_tool(&json!({"action": "list"}), &ctx).unwrap();
        assert!(
            listed.contains("entry-00"),
            "list must be complete: {listed}"
        );
        assert!(
            listed.contains("entry-79"),
            "list must be complete: {listed}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_while_waiting_for_the_lock_does_not_write_or_delete() {
        for action in ["write", "delete"] {
            let (_root, ctx) = ctx(&format!("tool-memory-cancel-{action}"));
            let store = ctx.cfg.project_memory.as_ref().unwrap().store();
            store
                .write(
                    "existing",
                    "a fact",
                    crate::memory::MemoryType::User,
                    "body",
                )
                .unwrap();
            let lock_path = store.dir().join("memory.lock");
            let gate = crate::memory::test_hook::LockGate::install(&lock_path);
            let lock = crate::state_lock::StateLock::acquire(&lock_path).unwrap();
            let input = match action {
                "write" => json!({
                    "action": "write",
                    "name": "new",
                    "description": "a fact",
                    "type": "user",
                    "content": "body"
                }),
                _ => json!({"action": "delete", "name": "existing"}),
            };
            let cancel = ctx.cancel.clone();
            let run_ctx = ctx.clone();
            let handle = tokio::spawn(async move {
                crate::tools::testutil::run_tool("memory", input, &run_ctx).await
            });
            gate.wait_until_waiting();
            cancel.cancel();
            let (out, is_error) = handle.await.unwrap();
            assert!(is_error, "{action}: {out}");
            assert_eq!(out, "interrupted", "{action}: {out}");
            // Keep the OS lock until cancellation has settled, then release it
            // and wait for the worker to leave the store call before inspecting.
            drop(lock);
            gate.wait_until_finished();
            gate.release();
            assert!(store.read("existing").unwrap().is_some(), "{action}");
            if action == "write" {
                assert!(store.read("new").unwrap().is_none());
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_after_commit_reports_the_saved_result() {
        let (_root, ctx) = ctx("tool-memory-cancel-after-commit");
        let store = ctx.cfg.project_memory.as_ref().unwrap().store();
        let gate = test_hook::ScanGate::install(store.dir());
        let run_ctx = ctx.clone();
        let handle = tokio::spawn(async move {
            crate::tools::testutil::run_tool(
                "memory",
                json!({
                    "action": "write",
                    "name": "committed",
                    "description": "a fact",
                    "type": "user",
                    "content": "body"
                }),
                &run_ctx,
            )
            .await
        });
        gate.wait_until_entered();
        ctx.cancel.cancel();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !handle.is_finished(),
            "the dispatcher must wait for the committed result"
        );
        gate.release();
        let (out, is_error) = handle.await.unwrap();
        assert!(!is_error, "{out}");
        assert!(out.contains("saved 'committed'"), "{out}");
        assert!(store.read("committed").unwrap().is_some());
    }

    #[test]
    fn without_a_store_the_tool_says_so() {
        let cfg = TestConfig::new("tool-memory-unavailable").build();
        let ctx = test_ctx_with_cfg(0, cfg);
        let error = memory_tool(&json!({"action": "list"}), &ctx).unwrap_err();
        assert!(error.to_string().contains("unavailable"), "{error}");
    }
}

#[cfg(test)]
mod test_hook {
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Condvar;
    use std::sync::Mutex;
    use std::time::Duration;
    use std::time::Instant;

    pub(super) struct ScanGate {
        dir: PathBuf,
        state: Mutex<GateState>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct GateState {
        entered: bool,
        released: bool,
    }

    impl ScanGate {
        pub(super) fn install(dir: &Path) -> Arc<Self> {
            let gate = Arc::new(Self {
                dir: dir.to_path_buf(),
                state: Mutex::new(GateState::default()),
                changed: Condvar::new(),
            });
            *GATE.lock().unwrap() = Some(Arc::clone(&gate));
            gate
        }

        pub(super) fn wait_until_entered(&self) {
            let mut state = self.state.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !state.entered {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "timed out waiting for scan gate");
                let (next, _) = self.changed.wait_timeout(state, remaining).unwrap();
                state = next;
            }
        }

        pub(super) fn release(&self) {
            let mut state = self.state.lock().unwrap();
            state.released = true;
            self.changed.notify_all();
        }
    }

    static GATE: Mutex<Option<Arc<ScanGate>>> = Mutex::new(None);

    pub(super) fn before_index_scan(dir: &Path) {
        let gate = {
            let slot = GATE.lock().unwrap();
            slot.as_ref().filter(|gate| gate.dir == dir).cloned()
        };
        let Some(gate) = gate else {
            return;
        };
        let mut state = gate.state.lock().unwrap();
        state.entered = true;
        gate.changed.notify_all();
        while !state.released {
            state = gate.changed.wait(state).unwrap();
        }
        drop(state);
        let mut slot = GATE.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|installed| Arc::ptr_eq(installed, &gate))
        {
            *slot = None;
        }
    }
}
