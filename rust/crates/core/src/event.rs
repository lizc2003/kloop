//! The core-native event stream: one vocabulary every front-end consumes.
//!
//! Before plan 39 each front-end implemented a wide [`Ui`](crate::agent::Ui)
//! trait whose default methods downgraded everything to a note. Now core emits a
//! single [`Event`] stream through [`Ui::emit`](crate::agent::Ui::emit) and each
//! front-end projects it: the TUI into cells, the server/headless into wire
//! notifications, the plain REPL into stdout. An item's life is three-state —
//! [`Event::ItemStarted`], zero or more [`Event::ItemDelta`], then
//! [`Event::ItemCompleted`] (the finalized item, output/status included).
//!
//! The old per-method note downgrade survives as [`Event::as_note`]: a front-end
//! that renders only text and notes matches those two and routes the rest through
//! `as_note`, reproducing the previous default-impl behavior in one place.

use serde_json::Value;

use crate::agent::EndReason;
use crate::permissions::Mode;
use crate::tools::TodoSnapshot;
use kloop_protocol::LocalAgentId;
use kloop_protocol::LocalMessageId;

/// A stable identifier for an item within a turn. Tool calls reuse the model's
/// `tool_use` id; a sub-agent uses its label ("agent-*");
/// assistant/reasoning messages use a turn-local counter.
pub type ItemId = String;

/// Session-scoped background work is not owned by the turn that launched it.
/// Bash tasks use their own registry while Agents, Programs, and Workflows share
/// an execution registry; this read-only projection lets every frontend render
/// one lifecycle without inventing a late `turn_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundTaskKind {
    Bash,
    Agent,
    Program,
    Workflow,
}

impl BackgroundTaskKind {
    /// The name a task of this kind shows as: the tool the user invoked, so a
    /// backgrounded `bash` call reads as the same thing its transcript row does.
    /// Every front-end label comes from here, so the two cannot drift apart —
    /// and only `bash` can be backgrounded at all (PowerShell is
    /// foreground-only), which is why there is no umbrella "shell" name left.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bash => "Bash",
            Self::Agent => "Agent",
            Self::Program => "Program",
            Self::Workflow => "Workflow",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundTaskStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundTask {
    pub id: String,
    /// Durable run identity when the execution has one. Programs use `run-*`,
    /// Workflows use `wf_*`; ordinary shell and Agent work is execution-id-only.
    pub run_id: Option<String>,
    pub kind: BackgroundTaskKind,
    /// The model's one-line label for the task — the `description` argument of
    /// the tool that launched it, empty when the model gave none. A background
    /// shell may omit it; the other kinds always carry one.
    pub description: String,
    /// The exact shell command, `Bash` only. Kept separate from the label so the
    /// lifecycle row can show both: the label identifies the task, the command
    /// gets a row of its own instead of being truncated inside the title.
    pub command: Option<String>,
    pub status: BackgroundTaskStatus,
    pub output_path: Option<String>,
    pub detail: Option<String>,
}

impl BackgroundTask {
    /// One string that names the task for a one-line projection: the model's
    /// label, falling back to the command it ran. The TUI row reads both fields
    /// directly (it has two rows to spend); every single-line projection — the
    /// note, the terminal inbox message — goes through here so a shell the model
    /// left unlabelled still reads as the command it was.
    pub fn label(&self) -> &str {
        if self.description.is_empty() {
            self.command.as_deref().unwrap_or("")
        } else {
            &self.description
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentMessageStatus {
    Queued,
    Delivered,
    Undeliverable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentMessageUpdate {
    pub id: LocalMessageId,
    pub from: LocalAgentId,
    pub to: LocalAgentId,
    pub summary: String,
    pub status: AgentMessageStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduledTaskOrigin {
    Cron,
    LoopWakeup,
}

impl ScheduledTaskOrigin {
    /// The human-facing label shared by the prompt framing and the event line.
    pub fn label(self) -> &'static str {
        match self {
            Self::Cron => "cron",
            Self::LoopWakeup => "loop wakeup",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduledTaskStatus {
    Scheduled,
    Fired,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledTask {
    pub id: String,
    pub origin: ScheduledTaskOrigin,
    pub status: ScheduledTaskStatus,
    pub scheduled_for_ms: Option<i64>,
    pub reason: Option<String>,
    pub detail: Option<String>,
}

/// Everything core tells a front-end about a turn. The turn bracket
/// (`TurnStarted`/`TurnEnded`/`Usage`) is constructed by each front-end's worker
/// around its `run_turn` call; the rest flow through the `Ui::emit` seam as core
/// produces them.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    TurnStarted,
    TurnEnded(EndReason),
    /// An item appeared (a tool call began, a message started streaming, …).
    ItemStarted {
        id: ItemId,
        item: Item,
    },
    /// Streaming content for an open item.
    ItemDelta {
        id: ItemId,
        delta: Delta,
    },
    /// An item reached its final state — the payload is the finalized item
    /// (a tool call with its output/status, the full assistant text, …). This
    /// is the real-time projection of the block appended to History.
    ItemCompleted {
        id: ItemId,
        item: Item,
    },
    /// Full read-only projection of the root-owned session todo list. The
    /// revision lets front-ends discard delayed snapshots without parsing tool
    /// results or applying task-local patches.
    TodoUpdated(TodoSnapshot),
    /// A session-scoped background shell/agent/program changed state. Unlike an
    /// item event this deliberately has no turn owner: the terminal update may
    /// arrive after the launching turn completed.
    BackgroundTaskUpdated(BackgroundTask),
    /// One local peer message changed delivery state. This is independent of
    /// both the sender and recipient Agent lifecycle and never carries the body.
    AgentMessageUpdated(AgentMessageUpdate),
    /// A queued steer has been recorded to history and joined the conversation.
    /// `text` is the user's own text, without framing; a front-end that showed
    /// it as pending can now move it into the transcript at the same position
    /// the model and a resume see.
    SteerDelivered {
        text: String,
    },
    /// Owner-scoped scheduler lifecycle. Like background work this is session
    /// scoped and may arrive without the turn that created the job.
    ScheduledTaskUpdated(ScheduledTask),
    /// Full context size after a request (total input+output tokens).
    Usage(u64),
    /// The session entered (`branch = Some`) or left (`None`) a worktree.
    CwdChanged {
        cwd: String,
        branch: Option<String>,
    },
    /// The permission mode changed (e.g. `exit_plan_mode`).
    ModeChanged(Mode),
    /// The session's `/goal` was set, went on to another turn, paused or ended.
    /// This is the state; the words for it arrive as an [`Event::Note`] or as the
    /// command's output.
    GoalUpdated(GoalUpdate),
    /// A system line that is not model output (compaction, retries, …).
    Note(String),
}

/// `goal` is the user's own text on one line, cut to a note's length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalUpdate {
    /// `turn` is the one running or about to start.
    Active {
        goal: String,
        turn: u32,
        max_turns: Option<u32>,
    },
    Paused {
        goal: String,
        turns: u32,
        by: PausedBy,
    },
    Ended(GoalEnd),
}

/// Whether the person at the keyboard just caused the pause. Nobody needs to be
/// told about something they did themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PausedBy {
    User,
    Kloop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalEnd {
    Met,
    /// Judged impossible.
    Dropped,
    /// By `/goal clear`, or with the session `/clear` left.
    Cleared,
}

/// The content of an item. Reasoning carries only its display text — the
/// thinking signature is a transport detail handled in the protocol/provider
/// layers, never surfaced as a UI event.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    AssistantMessage {
        text: String,
        status: ItemStatus,
    },
    Reasoning {
        text: String,
        status: ItemStatus,
    },
    /// `agent` is "" for the main agent's calls and the sub-agent's label
    /// ("agent-*") for calls made inside a task. `output` is set only on the
    /// completed item (bounded for transport).
    ToolCall {
        agent: String,
        name: String,
        input: Value,
        status: ItemStatus,
        output: Option<String>,
    },
    /// A `task` call spawned a sub-agent to work on `task`.
    SubAgent {
        label: String,
        task: String,
        status: ItemStatus,
    },
}

/// Streaming content routed to an open item's channel.
#[derive(Clone, Debug, PartialEq)]
pub enum Delta {
    Text(String),
    Reasoning(String),
    Output(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStatus {
    InProgress,
    Completed,
    Failed,
}

/// The one-line preview a note-based UI shows for a tool call: the input JSON
/// truncated to 120 characters, matching the pre-plan-39 `summary`.
pub fn tool_summary(input: &Value) -> String {
    input.to_string().chars().take(120).collect()
}

fn background_task_note(task: &BackgroundTask) -> String {
    let kind = task.kind.label();
    let status = match task.status {
        BackgroundTaskStatus::Running => "Running",
        BackgroundTaskStatus::Completed => "Completed",
        BackgroundTaskStatus::Failed => "Failed",
        BackgroundTaskStatus::Cancelled => "Cancelled",
    };
    let mut note = format!("{kind}({}) · {status} · {}", task.label(), task.id);
    if let Some(run_id) = &task.run_id {
        note.push_str(&format!(" · resumable as {run_id}"));
    }
    if let Some(detail) = &task.detail {
        let label = if task.kind == BackgroundTaskKind::Workflow
            && task.status == BackgroundTaskStatus::Running
        {
            "Phase: "
        } else {
            ""
        };
        note.push_str(&format!(" · {label}{detail}"));
    }
    if let Some(output_path) = &task.output_path {
        note.push_str(&format!(" · output: {output_path}"));
    }
    note
}

/// 需要用户动手处理的提示（某份设置读不了、某层保护没生效）以这个记号开头。前端据此醒目显示，
/// 普通 note 仍是暗色；只显示文字的前端里，记号本身就是提醒。
pub const WARNING_MARK: &str = "⚠ ";

/// 把一段需要用户处理的提示标成警告。
pub fn warning_note(text: &str) -> String {
    format!("{WARNING_MARK}{text}")
}

/// 这条 note 是不是警告。
pub fn is_warning_note(note: &str) -> bool {
    note.starts_with(WARNING_MARK)
}

impl Event {
    /// The note a front-end that renders only text and notes shows for this
    /// event, or `None` if the event has no note form (deltas, tool completions,
    /// the turn bracket). Reproduces exactly the note strings the old `Ui`
    /// default methods produced, so a plain front-end keeps identical output.
    pub fn as_note(&self) -> Option<String> {
        match self {
            Event::Note(s) => Some(s.clone()),
            Event::CwdChanged { cwd, branch } => Some(match branch {
                Some(b) => format!("working directory → {cwd} (branch {b})"),
                None => format!("working directory → {cwd}"),
            }),
            Event::ModeChanged(mode) => Some(format!("permission mode → {}", mode.label())),
            Event::ItemStarted {
                item: Item::ToolCall {
                    agent, name, input, ..
                },
                ..
            } => {
                let summary = tool_summary(input);
                Some(if agent.is_empty() {
                    format!("{name} {summary}")
                } else {
                    format!("{agent} · {name} {summary}")
                })
            }
            Event::ItemStarted {
                item: Item::SubAgent { label, task, .. },
                ..
            } => Some(format!("{label} started: {task}")),
            Event::ItemCompleted {
                item: Item::SubAgent { label, status, .. },
                ..
            } => Some(format!(
                "{label} {}",
                if *status == ItemStatus::Completed {
                    "finished"
                } else {
                    "failed"
                }
            )),
            Event::BackgroundTaskUpdated(task) => Some(background_task_note(task)),
            Event::AgentMessageUpdated(message) => {
                let status = match message.status {
                    AgentMessageStatus::Queued => "queued",
                    AgentMessageStatus::Delivered => "delivered",
                    AgentMessageStatus::Undeliverable => "undeliverable",
                };
                Some(format!(
                    "Message from Agent · {} → {} · {} · {status} · {}",
                    message.from, message.to, message.id, message.summary
                ))
            }
            Event::ScheduledTaskUpdated(task) => {
                let origin = task.origin.label();
                let state = match task.status {
                    ScheduledTaskStatus::Scheduled => "scheduled",
                    ScheduledTaskStatus::Fired => "fired",
                    ScheduledTaskStatus::Cancelled => "cancelled",
                    ScheduledTaskStatus::Failed => "failed",
                };
                let detail = task
                    .detail
                    .as_deref()
                    .map(|value| format!(": {value}"))
                    .unwrap_or_default();
                Some(format!("{origin} {} {state}{detail}", task.id))
            }
            Event::ItemStarted { .. } | Event::ItemCompleted { .. } => None,
            Event::TurnStarted
            | Event::TurnEnded(_)
            | Event::ItemDelta { .. }
            | Event::TodoUpdated(_)
            | Event::SteerDelivered { .. }
            | Event::GoalUpdated(_)
            | Event::Usage(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_message_note_names_route_identity_and_status() {
        let event = Event::AgentMessageUpdated(AgentMessageUpdate {
            id: "message-4".parse().unwrap(),
            from: "agent-2".parse().unwrap(),
            to: "main".parse().unwrap(),
            summary: "check the race".into(),
            status: AgentMessageStatus::Undeliverable,
        });
        assert_eq!(
            event.as_note().as_deref(),
            Some(
                "Message from Agent · agent-2 → main · message-4 · undeliverable · check the race"
            )
        );
    }

    #[test]
    fn tool_start_note_matches_old_default() {
        let ev = Event::ItemStarted {
            id: "t1".into(),
            item: Item::ToolCall {
                agent: String::new(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
                status: ItemStatus::InProgress,
                output: None,
            },
        };
        assert_eq!(ev.as_note().as_deref(), Some(r#"bash {"command":"ls"}"#));
    }

    #[test]
    fn sub_agent_tool_start_note_carries_label() {
        let ev = Event::ItemStarted {
            id: "t1".into(),
            item: Item::ToolCall {
                agent: "agent-1".into(),
                name: "grep".into(),
                input: json!({"pattern": "x"}),
                status: ItemStatus::InProgress,
                output: None,
            },
        };
        assert_eq!(
            ev.as_note().as_deref(),
            Some(r#"agent-1 · grep {"pattern":"x"}"#)
        );
    }

    #[test]
    fn tool_completed_has_no_note() {
        let ev = Event::ItemCompleted {
            id: "t1".into(),
            item: Item::ToolCall {
                agent: String::new(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
                status: ItemStatus::Completed,
                output: Some("file.txt".into()),
            },
        };
        assert_eq!(ev.as_note(), None);
    }

    #[test]
    fn steer_delivery_has_no_note() {
        let ev = Event::SteerDelivered {
            text: "also check the logs".into(),
        };
        assert_eq!(ev.as_note(), None);
    }

    #[test]
    fn sub_agent_lifecycle_notes() {
        let start = Event::ItemStarted {
            id: "agent-1".into(),
            item: Item::SubAgent {
                label: "agent-1".into(),
                task: "look things up".into(),
                status: ItemStatus::InProgress,
            },
        };
        assert_eq!(
            start.as_note().as_deref(),
            Some("agent-1 started: look things up")
        );
        let ended_ok = Event::ItemCompleted {
            id: "agent-1".into(),
            item: Item::SubAgent {
                label: "agent-1".into(),
                task: String::new(),
                status: ItemStatus::Completed,
            },
        };
        assert_eq!(ended_ok.as_note().as_deref(), Some("agent-1 finished"));
        let ended_fail = Event::ItemCompleted {
            id: "agent-1".into(),
            item: Item::SubAgent {
                label: "agent-1".into(),
                task: String::new(),
                status: ItemStatus::Failed,
            },
        };
        assert_eq!(ended_fail.as_note().as_deref(), Some("agent-1 failed"));
    }

    #[test]
    fn background_task_note_preserves_terminal_detail() {
        let event = Event::BackgroundTaskUpdated(BackgroundTask {
            id: "program-2".into(),
            run_id: Some("run-123".into()),
            kind: BackgroundTaskKind::Program,
            description: "run checks".into(),
            command: None,
            status: BackgroundTaskStatus::Cancelled,
            output_path: None,
            detail: Some("session shutdown".into()),
        });
        assert_eq!(
            event.as_note().as_deref(),
            Some(
                "Program(run checks) · Cancelled · program-2 · resumable as run-123 · session shutdown"
            )
        );
    }

    #[test]
    fn background_task_note_formats_workflow_phase_and_shell_output() {
        let workflow = Event::BackgroundTaskUpdated(BackgroundTask {
            id: "workflow-3".into(),
            run_id: Some("wf_abc".into()),
            kind: BackgroundTaskKind::Workflow,
            description: "review changes".into(),
            command: None,
            status: BackgroundTaskStatus::Running,
            output_path: None,
            detail: Some("Verify 2/4".into()),
        });
        assert_eq!(
            workflow.as_note().as_deref(),
            Some(
                "Workflow(review changes) · Running · workflow-3 · resumable as wf_abc · Phase: Verify 2/4"
            )
        );

        // A shell the model left unlabelled falls back to the command it ran.
        let bash = Event::BackgroundTaskUpdated(BackgroundTask {
            id: "bg-9".into(),
            run_id: None,
            kind: BackgroundTaskKind::Bash,
            description: String::new(),
            command: Some("cargo test".into()),
            status: BackgroundTaskStatus::Completed,
            output_path: Some("/tmp/bg-9.out".into()),
            detail: Some("exit code 0".into()),
        });
        assert_eq!(
            bash.as_note().as_deref(),
            Some("Bash(cargo test) · Completed · bg-9 · exit code 0 · output: /tmp/bg-9.out")
        );

        // A labelled shell names the task by that label, never by the command.
        let described = Event::BackgroundTaskUpdated(BackgroundTask {
            id: "bg-10".into(),
            run_id: None,
            kind: BackgroundTaskKind::Bash,
            description: "Run the gate".into(),
            command: Some("cd /somewhere && cargo test --workspace".into()),
            status: BackgroundTaskStatus::Running,
            output_path: None,
            detail: None,
        });
        assert_eq!(
            described.as_note().as_deref(),
            Some("Bash(Run the gate) · Running · bg-10")
        );
    }

    #[test]
    fn text_and_reasoning_have_no_note() {
        let text = Event::ItemDelta {
            id: "m0".into(),
            delta: Delta::Text("hi".into()),
        };
        assert_eq!(text.as_note(), None);
        let reasoning = Event::ItemStarted {
            id: "r0".into(),
            item: Item::Reasoning {
                text: String::new(),
                status: ItemStatus::InProgress,
            },
        };
        assert_eq!(reasoning.as_note(), None);
    }
}
