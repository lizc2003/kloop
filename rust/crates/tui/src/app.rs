//! TUI state and its transitions. Everything here is pure with respect to the
//! terminal: agent events and key events come in, transcript cells and
//! [`Command`]s come out. The event loop in lib.rs owns the side effects.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use kloop_core::agent::EndReason;
use kloop_core::event::AgentMessageStatus;
use kloop_core::event::AgentMessageUpdate;
use kloop_core::event::BackgroundTask;
use kloop_core::event::BackgroundTaskStatus;
use kloop_core::event::Delta;
use kloop_core::event::Event;
use kloop_core::event::GoalEnd;
use kloop_core::event::GoalUpdate;
use kloop_core::event::Item;
use kloop_core::event::ItemStatus;
use kloop_core::event::PausedBy;
use kloop_core::interaction::QuestionAnswer;
use kloop_core::interaction::QuestionOutcome;
use kloop_core::interaction::QuestionRequest;
use kloop_core::permissions::ApprovalScope;
use kloop_core::permissions::ConfirmPreview;
use kloop_core::permissions::ConfirmRequest;
use kloop_core::permissions::Decision;
use kloop_core::permissions::Mode;
use kloop_core::rewind::AbandonedBranch;
use kloop_core::rollout::ForkPoint;
use kloop_core::tools::TodoSnapshot;
use kloop_protocol::ContentBlock;
use kloop_protocol::ImageSource;
use kloop_protocol::Injected;
use kloop_protocol::Message;
use kloop_protocol::Role;
use kloop_protocol::RoutePickerStage;
use tokio::sync::oneshot;

use crate::choice::QUESTION_PREFIX;
use crate::composer::Composer;
use crate::composer::ComposerAction;
use crate::composer::Draft;
use crate::composer::ReservationPaste;
use crate::events::AgentEvent;
use crate::menu;
use crate::notify::Notification;
use crate::notify::ProgramStatus;
use crate::notify::WaitingKind;

/// Tab stop for pasted text. A raw `\t` is one column to `UnicodeWidthStr` but
/// ratatui drops any grapheme holding a control char, so it would vanish on
/// screen while still shifting the cursor: expand it where it enters.
const PASTE_TAB_WIDTH: usize = 4;

/// Paste arrives as the terminal (or the clipboard) sent it: CRLF from other
/// systems, tabs from indented code, and the odd control byte. Newlines become
/// the composer's own, a tab becomes [`PASTE_TAB_WIDTH`] spaces, and every other
/// control character is dropped — the same rule `toolrow`'s `clean` applies.
fn canonicalize_paste(text: &str) -> String {
    let mut canonical = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                canonical.push('\n');
            }
            '\t' => canonical.extend(std::iter::repeat_n(' ', PASTE_TAB_WIDTH)),
            '\n' => canonical.push('\n'),
            control if control.is_control() => {}
            other => canonical.push(other),
        }
    }
    canonical
}

/// Rows a PgUp/PgDn moves the panel body. The option list keeps the same page
/// size as the preview it sits next to.
pub(crate) const PANEL_PAGE_ROWS: usize = 10;

/// What one key does to a numbered list panel — the approvals, questions,
/// provider picker and rewind picker all navigate the same way, and the details
/// had started to drift. `rows` is how many rows the cursor may occupy; a
/// pressed digit is the 1-based row number the panel prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListKey {
    /// ↑/↓ (or k/j): the cursor's new row.
    Moved(usize),
    /// A printed row number: move there, then do what Enter does on that panel.
    Pick(usize),
    /// PgUp/PgDn: scroll the panel body by this many viewport pages.
    Page(isize),
}

fn list_key(code: KeyCode, cursor: usize, rows: usize) -> Option<ListKey> {
    match code {
        KeyCode::Up | KeyCode::Char('k') => Some(ListKey::Moved(cursor.saturating_sub(1))),
        KeyCode::Down | KeyCode::Char('j') => {
            Some(ListKey::Moved((cursor + 1).min(rows.saturating_sub(1))))
        }
        KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
            let row = c.to_digit(10).expect("ascii digit") as usize - 1;
            (row < rows).then_some(ListKey::Pick(row))
        }
        KeyCode::PageUp => Some(ListKey::Page(-1)),
        KeyCode::PageDown => Some(ListKey::Page(1)),
        _ => None,
    }
}

fn is_composer_newline_key(key: &KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    (key.code == KeyCode::Enter && (shift || alt)) || (key.code == KeyCode::Char('j') && ctrl)
}

/// The composer edit a key performs, or `None` for anything else. Ctrl and Alt
/// are told apart (`Ctrl+B` moves a grapheme, `Alt+B` a word) so a combined
/// chord — AltGr reaches Windows as Ctrl+Alt — cannot trip a single-modifier
/// action, and an unbound Meta chord is `None`, not typed text. Beyond plain
/// Backspace/Delete only motions are bound: one press of those two removes a
/// single visible unit (a grapheme, or a whole atom — a large paste or an
/// image), and range deletes stay unbound since there is nothing to undo
/// (plan 211).
fn composer_action(key: &KeyEvent) -> Option<ComposerAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        // Ctrl chords: hard line ends, one grapheme, word motion.
        KeyCode::Char('a') if ctrl && !alt => Some(ComposerAction::MoveLineStart),
        KeyCode::Char('e') if ctrl && !alt => Some(ComposerAction::MoveLineEnd),
        KeyCode::Char('b') if ctrl && !alt => Some(ComposerAction::MoveLeft),
        KeyCode::Char('f') if ctrl && !alt => Some(ComposerAction::MoveRight),
        // Meta chords. macOS Terminal sends Option+← as `ESC b`, which crossterm
        // parses as Alt+'b', so the letter and the arrow both mean word motion.
        KeyCode::Char('b') if alt && !ctrl => Some(ComposerAction::MoveWordLeft),
        KeyCode::Char('f') if alt && !ctrl => Some(ComposerAction::MoveWordRight),
        // Word motion also answers Ctrl+←/→.
        KeyCode::Left if ctrl || alt => Some(ComposerAction::MoveWordLeft),
        KeyCode::Right if ctrl || alt => Some(ComposerAction::MoveWordRight),
        // Plain editing keys.
        KeyCode::Left => Some(ComposerAction::MoveLeft),
        KeyCode::Right => Some(ComposerAction::MoveRight),
        KeyCode::Up => Some(ComposerAction::MoveUp),
        KeyCode::Down => Some(ComposerAction::MoveDown),
        KeyCode::Home => Some(ComposerAction::MoveLineStart),
        KeyCode::End => Some(ComposerAction::MoveLineEnd),
        // Backspace and Delete only delete with no chord attached: a Meta or
        // Ctrl+Backspace/Delete is left unbound rather than deleting a word.
        KeyCode::Backspace if !(ctrl || alt) => Some(ComposerAction::DeleteBackward),
        KeyCode::Delete if !(ctrl || alt) => Some(ComposerAction::DeleteForward),
        // Only an unmodified (Shift aside, for capitals) character types.
        KeyCode::Char(character) if !ctrl && !alt => Some(ComposerAction::Insert(character)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Ok,
    Failed,
}

/// Where a plan in the transcript stands. The cell is written the moment the
/// approval prompt is queued, so "shown, not yet answered" is a state the user
/// sees — and a second plan can be posted under a first one that was turned
/// down, which is exactly the comparison a rejection invites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanStatus {
    Pending,
    Approved,
    Declined,
}

/// One transcript entry. Tool calls are collapsed to a single status row —
/// their full output lives in history/offload, not on screen.
///
/// Cells live in [`App::cells`] only while uncommitted (still mutable, or the
/// recent tail shown in the inline viewport). Once a cell is final and scrolls
/// past the top of the viewport, the event loop writes it into the terminal's
/// native scrollback via `insert_before` (plan 38 slice 0) and drops it here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    User(String),
    Assistant(String),
    /// Model reasoning. The text accumulates like Assistant but is not shown;
    /// the cell renders as a CC-style verb + elapsed (`∗ Thinking… (Xs)` live,
    /// `∗ Thought for Xs` once sealed). `seconds` is stamped by the event loop
    /// when the block closes — None while live or when resumed (no timing on
    /// disk).
    Thinking {
        text: String,
        seconds: Option<u64>,
    },
    Tool {
        name: String,
        /// The tool input as a JSON string; the renderer (`toolrow`) formats a
        /// human-readable row from it (`● Bash $ ls`, `Read file.rs`, …).
        input: String,
        status: ToolStatus,
        /// The result text preview (bounded in core), filled in at ToolEnd and
        /// shown under the row. None while running or when there was no output.
        output: Option<String>,
    },
    /// One live row per sub-agent: its tool calls fold into a counter plus a
    /// preview of the latest call instead of separate rows, so parallel
    /// sub-agents never interleave in the transcript.
    Agent {
        agent: String,
        task: String,
        status: ToolStatus,
        tools: usize,
        last_tool: String,
    },
    /// Session-scoped detached work owns a lifecycle independent of the turn that
    /// launched it, so it must not reuse the turn-owned Agent row.
    BackgroundTask(BackgroundTask),
    /// Local peer-message delivery state, keyed by message-N and independent of
    /// the sender/recipient Agent execution lifecycle.
    AgentMessage(AgentMessageUpdate),
    /// The rule that closes a turn, carrying its wall-clock seconds. A turn
    /// that simply stops producing output leaves the screen looking like it is
    /// still working; this is where the eye stops, and it is what separates one
    /// turn from the next once both are in scrollback.
    TurnEnd(u64),
    Note(String),
    /// Output of a slash command — a wrapped, dim multi-line block (unlike a
    /// Note, which collapses to one truncated line).
    System(String),
    /// A plan put up for approval (plan 194). It arrives with a prompt, but it
    /// is transcript content, not popup content: a popup body is a handful of
    /// rows and the first thing a short terminal takes away, while a plan
    /// routinely runs past forty. Here it is read with the ordinary scrollback,
    /// rendered as the markdown it is, and a plan that was turned down stays on
    /// screen next to the one that replaced it.
    Plan {
        text: String,
        status: PlanStatus,
    },
    /// The opening session banner (plan 38 slice 6): a rounded box with the
    /// brand title plus the build's version, the model, cwd, branch, and
    /// starting mode. Built once in `run` with display-ready strings (the
    /// git/env reads happen there, keeping the renderer pure) and prepended to
    /// the transcript, so it is the first thing that scrolls into scrollback.
    SessionHeader {
        /// `v0.1.0 (2319ea3)` — the caller's build stamp (plan 161), passed in
        /// rather than read here so tests can pin it.
        version: String,
        model: String,
        cwd: String,
        branch: Option<String>,
        mode: String,
    },
}

/// One modal interaction owns the terminal at a time. Permission approvals and
/// general questions share this FIFO so concurrent tool calls cannot interleave.
#[derive(Debug)]
pub enum PendingInteraction {
    Confirm {
        req: ConfirmRequest,
        reply: oneshot::Sender<Decision>,
        /// Which row of [`confirm_choices`] the panel highlights. Per prompt,
        /// so a queued one always opens on its own safe default (Yes).
        cursor: usize,
    },
    Question(PendingQuestion),
}

/// One row of an approval panel: the answer it sends, how it reads, and the
/// single letter that picks it without moving the cursor. Built here, from the
/// request's authoritative `approval_scopes`, so the rendered list and the key
/// handler's mapping cannot drift apart — and so no row can offer a scope core
/// would reject.
pub struct ConfirmChoice {
    pub decision: Decision,
    pub label: String,
    pub detail: Option<String>,
    pub key: char,
}

pub fn confirm_choices(req: &ConfirmRequest) -> Vec<ConfirmChoice> {
    let rules = req
        .remember_rules
        .as_ref()
        .filter(|rules| !rules.is_empty())
        .map(|rules| rules.join(", "));
    let mut choices: Vec<ConfirmChoice> = req
        .approval_scopes
        .iter()
        .map(|scope| {
            let (label, detail, key) = match scope {
                ApprovalScope::Once => ("Yes", rules.clone(), 'y'),
                ApprovalScope::WorkspaceSession => (
                    "Yes, and don't ask again this workspace session",
                    rules.clone(),
                    'a',
                ),
                ApprovalScope::Project => (
                    "Yes, and don't ask again in this project",
                    Some(match &rules {
                        Some(rules) => {
                            format!("{rules} · across sessions and linked worktrees")
                        }
                        None => "across sessions and linked worktrees".to_string(),
                    }),
                    'p',
                ),
            };
            ConfirmChoice {
                decision: Decision::Allow(*scope),
                label: label.to_string(),
                detail: match scope {
                    // The Once row needs no rule echo: nothing is remembered.
                    ApprovalScope::Once => None,
                    _ => detail,
                },
                key,
            }
        })
        .collect();
    // Denial is always the last row, so Esc has one fixed meaning everywhere.
    // A person's No stops the turn (plan 216): the label promises they get to
    // say what to do instead, and only an ended turn keeps that promise.
    choices.push(ConfirmChoice {
        decision: Decision::Stop,
        label: "No, and tell kloop what to do differently".to_string(),
        detail: None,
        key: 'n',
    });
    choices
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionPhase {
    Select,
    Other,
}

#[derive(Debug)]
pub struct PendingQuestion {
    pub req: QuestionRequest,
    pub question_index: usize,
    pub cursor: usize,
    pub selected: Vec<usize>,
    pub answers: Vec<QuestionAnswer>,
    pub phase: QuestionPhase,
    pub editor: Composer,
    reply: oneshot::Sender<QuestionOutcome>,
}

impl PendingQuestion {
    fn new(req: QuestionRequest, reply: oneshot::Sender<QuestionOutcome>) -> Self {
        Self {
            req,
            question_index: 0,
            cursor: 0,
            selected: Vec::new(),
            answers: Vec::new(),
            phase: QuestionPhase::Select,
            editor: Composer::new(),
            reply,
        }
    }

    pub fn current(&self) -> &kloop_core::interaction::Question {
        &self.req.questions[self.question_index]
    }

    /// 单选问答的预览跟着光标走：`@file` 菜单之外，选项本身也可以带内容给用户看。
    /// 光标落在选项行时显示该项的 `preview`，落在自由输入或「Chat about this」行时为 None。
    pub fn selected_preview(&self) -> Option<&str> {
        let current = self.current();
        if current.multi_select {
            // core 校验禁止多选搭配 preview，这里再挡住以免将来渲染出半选预览。
            return None;
        }
        current
            .options
            .get(self.cursor)
            .and_then(|option| option.preview.as_deref())
    }
}

/// The open rewind picker (plan 18): the fork targets the worker read off the
/// session file, and which one the cursor sits on. Only present while the user
/// is choosing; selecting or cancelling clears it.
pub struct ForkPicker {
    pub points: Vec<ForkPoint>,
    pub cursor: usize,
}

/// The open route picker (plan 159): one wizard, three stages, entered at
/// whichever stage the command that opened it named. It carries the whole
/// catalog payload because it walks providers and models the session is not on —
/// none of that can be read off the active route.
pub struct ProviderPicker {
    pub catalog: kloop_core::provider_route::RoutePicker,
    /// The stage on screen. `catalog.stage` is the one it was entered at, and
    /// Esc there closes rather than descending further.
    pub stage: RoutePickerStage,
    pub provider_cursor: usize,
    pub model_cursor: usize,
    pub effort_cursor: usize,
}

impl ProviderPicker {
    /// Open at `catalog.stage`, with every cursor already sitting on what the
    /// session uses now: nobody opens this panel to be told where they are.
    fn open(
        catalog: kloop_core::provider_route::RoutePicker,
        remembered_models: &HashMap<String, String>,
    ) -> Self {
        let provider_cursor = catalog
            .providers
            .iter()
            .position(|provider| provider.id == catalog.active.provider_id)
            .unwrap_or(0);
        let mut picker = Self {
            stage: catalog.stage,
            catalog,
            provider_cursor,
            model_cursor: 0,
            effort_cursor: 0,
        };
        // The Model and Effort entry points start inside the active route, so
        // seed their cursors from it rather than from the provider's defaults.
        picker.model_cursor = picker
            .models()
            .iter()
            .position(|model| model == &picker.catalog.active.model)
            .unwrap_or_else(|| picker.remembered_model_row(remembered_models));
        picker.effort_cursor = picker.effort_row();
        picker
    }

    pub fn provider(&self) -> &kloop_protocol::ProviderDescriptor {
        &self.catalog.providers[self.provider_cursor]
    }

    pub fn models(&self) -> &[String] {
        &self.provider().models
    }

    pub fn model(&self) -> &str {
        &self.models()[self.model_cursor.min(self.models().len() - 1)]
    }

    /// `unset` plus whatever the selected model declared — the list the effort
    /// stage shows and the command it sends is drawn from.
    pub fn efforts(&self) -> Vec<Option<kloop_protocol::ReasoningEffort>> {
        self.catalog.effort_choices(self.model())
    }

    fn rows(&self) -> usize {
        match self.stage {
            RoutePickerStage::Provider => self.catalog.providers.len(),
            RoutePickerStage::Model => self.models().len(),
            RoutePickerStage::Effort => self.efforts().len(),
        }
    }

    fn cursor(&mut self) -> &mut usize {
        match self.stage {
            RoutePickerStage::Provider => &mut self.provider_cursor,
            RoutePickerStage::Model => &mut self.model_cursor,
            RoutePickerStage::Effort => &mut self.effort_cursor,
        }
    }

    fn remembered_model_row(&self, remembered_models: &HashMap<String, String>) -> usize {
        let model = remembered_or_default_model(remembered_models, self.provider());
        self.provider()
            .models
            .iter()
            .position(|candidate| candidate == &model)
            .unwrap_or(0)
    }

    /// Where the effort cursor opens: the session's current level, else the
    /// selected provider's configured one, else `unset` — which is row 0 and is
    /// on every list, because no declaration can gate "send no field".
    fn effort_row(&self) -> usize {
        let choices = self.efforts();
        let row = |wanted: Option<kloop_protocol::ReasoningEffort>| {
            choices.iter().position(|choice| *choice == wanted)
        };
        row(self.catalog.active.effort)
            .or_else(|| row(self.provider().default_effort))
            .unwrap_or(0)
    }

    fn advance(&mut self, remembered_models: &HashMap<String, String>) {
        match self.stage {
            RoutePickerStage::Provider => {
                self.model_cursor = self.remembered_model_row(remembered_models);
                self.stage = RoutePickerStage::Model;
            }
            RoutePickerStage::Model => {
                self.effort_cursor = self.effort_row();
                self.stage = RoutePickerStage::Effort;
            }
            RoutePickerStage::Effort => {}
        }
    }

    /// One line for the whole walk. Two commands would put two revisions on the
    /// route timeline for one decision, which reads later as a user who changed
    /// their mind twice.
    fn command(&self) -> String {
        format!(
            "/provider {} {} {}",
            self.provider().id,
            self.model(),
            kloop_protocol::ReasoningEffort::choice_str(self.efforts()[self.effort_cursor]),
        )
    }
}

/// What the event loop must do after a key was handled; the side-effectful
/// counterpart to the pure state change already applied.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    None,
    /// Send this user text to the agent task (a turn is now running).
    Submit(String),
    /// Ask the worker for this session's rewind targets (Ctrl+R, idle only).
    /// The worker replies with a `ForkPoints` event that opens the picker.
    RequestForkPoints,
    /// Rewind History onto the fork cut at `seq` (the picker's selection).
    /// The worker forks, swaps History, and replies with a `Forked` event; a
    /// summarizing rewind is busy until its `TurnEnded`, like a slash command.
    Fork {
        seq: u64,
        abandoned: AbandonedBranch,
    },
    /// Run this slash-command line (`/help`, `/compact`, …) on the worker,
    /// which owns History. Only produced when idle; the worker replies with a
    /// System block and a TurnEnded that clears the busy state.
    Slash(String),
    /// Enqueue this text into the running turn's steering queue (plan 22): it
    /// is delivered as a user message at the next round boundary, without
    /// interrupting the turn, with the images it names (plan 242; taken via
    /// [`App::take_submit_images`]). Only produced while a turn is running.
    Steer(String),
    /// Cycle the permission mode (shift+Tab): the loop applies it to the shared
    /// gate. App state already updated its own `mode` mirror.
    SetMode(Mode),
    /// Cancel the in-flight turn's CancellationToken.
    Interrupt,
    /// Read an image off the OS clipboard (Ctrl+V) and attach it. The read is a
    /// side effect, so it runs in the event loop, not here.
    PasteClipboardImage,
    /// The composer's current `@`-token asks for file candidates: the loop walks
    /// the tree (an I/O search) and feeds matches back via
    /// [`App::set_file_results`]. Carries the exact target identity.
    SearchFiles(menu::CompletionTarget),
    Quit,
}

/// What put the session in flight. A turn's sent text is its draft's expansion;
/// a slash command's echo is the display text while its worker line is the
/// expansion, so an interrupted skill turn restores the command the user typed.
enum InFlight {
    Turn(Draft),
    /// A slash command: `draft` is the command text with paste atoms and no
    /// images (those stayed in the composer); `echo` is the text shown.
    Command {
        draft: Draft,
        echo: String,
    },
}

pub struct App {
    pub session_id: String,
    /// The uncommitted transcript tail: cells still mutating plus the recent
    /// finalized ones the viewport shows. Older finalized cells have left for
    /// native scrollback (see [`Cell`], [`App::drain_committed`]).
    pub cells: Vec<Cell>,
    /// Rendered lines of `cells[0]` already frozen into native scrollback, with
    /// the width they were rendered at. A cell taller than the viewport cannot
    /// be shown whole, and committing it whole would strand the live tail behind
    /// a full-screen blank pad (plan 99), so the commit freezes its overflowing
    /// prefix instead and the viewport picks the cell up where scrollback left
    /// off. The width is part of the state because the count only means anything
    /// at the width it was wrapped for.
    pub(crate) head_frozen: Option<(usize, usize)>,
    /// Latest immutable projection of the root-owned todo list. `None` means the
    /// startup seed has not arrived yet; an accepted revision-0 empty snapshot is
    /// therefore distinct from uninitialized state.
    pub todos: Option<TodoSnapshot>,
    /// Pure display preference. Snapshot updates, turns, rewinds, and `/clear`
    /// never reset it; Ctrl+T is its only mutator.
    pub show_todos: bool,
    /// Set when a turn ends: the panel steps off the composer, though the
    /// snapshot — and the registry records behind it — stay. The next accepted
    /// snapshot clears it. Plan 74 keeps a finished list queryable, so this
    /// retires the display only; it is not a reset, and it never touches
    /// `show_todos`.
    todo_panel_retired: bool,
    /// The multi-line input widget (plan 38 slice 3): text, cursor, input
    /// history, paste placeholders, and image attachments.
    pub composer: Composer,
    /// Images of the just-submitted turn or steer, in placeholder order, taken by the
    /// event loop to build the user message. Held here rather than on the
    /// Command so a Command stays a cheap value to compare.
    submit_images: Vec<ImageSource>,
    /// The draft of the operation in flight, for [`App::return_input`] to put
    /// back with its images where they were.
    in_flight: Option<InFlight>,
    pub running: bool,
    /// A startup task still owns the keyboard; the footer shows this line
    /// instead of the idle hints, and input is ignored except for quitting.
    pub startup: Option<String>,
    pub interactions: VecDeque<PendingInteraction>,
    /// Steer text submitted while a turn runs, in queue order. It is shown in
    /// the live chrome until core reports the matching `SteerDelivered`; only
    /// then does it become a transcript Cell, at the position the model saw it.
    pub pending_steers: VecDeque<String>,
    turn_notifications: VecDeque<Notification>,
    /// The session's `/goal`, never [`GoalUpdate::Ended`]. A session switch
    /// leaves it alone: whether a goal survives one is core's to say.
    pub goal: Option<GoalUpdate>,
    /// What the operation in flight last did to the goal, which decides what its
    /// end is worth telling the user.
    goal_change: Option<GoalUpdate>,
    /// One waiting alert for as long as the interaction queue stays nonempty.
    waiting_notified: bool,
    /// What the tab shows between turns: Done or Error after the last one, Idle
    /// after a turn the user ended. A new turn overrides it with Working.
    turn_outcome: ProgramStatus,
    /// Scroll offset (in display lines) into the active choice panel's body, so
    /// a diff or plan taller than the panel can be read in full. Reset to 0 when
    /// the front panel changes; clamped to a valid range at render time.
    pub panel_scroll: usize,
    /// 最近一帧里预览区可见的行数；PgUp/PgDn 按它翻页，不跳过屏幕外的内容。
    pub panel_page_rows: usize,
    /// Latest Agent activity (note / tool / sub-agent). No longer churned
    /// into the status line — activity shows in the transcript. Kept as recent
    /// state for the animated status HUD (plan 38 slice 5).
    pub last_note: Option<String>,
    /// Whether the last Assistant cell still accepts text deltas.
    assistant_open: bool,
    /// Same for the last Thinking cell and thinking deltas.
    thinking_open: bool,
    /// Turn-local native item ids to their live assistant/reasoning cells.
    assistant_cells: HashMap<String, usize>,
    reasoning_cells: HashMap<String, usize>,
    /// tool_use id -> cells index, to resolve ToolEnd.
    tool_cells: HashMap<String, usize>,
    /// agent label -> cells index of its Agent row.
    agent_cells: HashMap<String, usize>,
    /// 后台任务行：活着时按 id 原地替换，冻进 scrollback 后只追加终态行。
    background_rows: TrackedRows,
    /// 排队消息行：与后台任务行同样的原地/冻结规则。
    agent_message_rows: TrackedRows,
    /// The rewind picker while it is open (Ctrl+R when idle); None otherwise.
    /// While open it captures the keyboard, like a confirm prompt.
    pub fork_picker: Option<ForkPicker>,
    /// A rewind is summarizing the turns it drops. Enter keeps the draft: a
    /// steer would land in the session the rewind is about to leave.
    rewinding: bool,
    pub provider_picker: Option<ProviderPicker>,
    /// The current permission mode, shown in the status bar. A display mirror of
    /// the shared gate: shift+Tab updates it here and via `Command::SetMode`; an
    /// `exit_plan_mode` approval refreshes it via `Event::ModeChanged`. The
    /// loop seeds it from the real gate before the first draw.
    pub mode: Mode,
    /// Ctrl+C is a two-tap quit (CC parity): the first press arms this and shows
    /// a hint; the next Ctrl+C quits, any other key disarms it.
    pub ctrl_c_exit_armed: bool,
    /// Esc on a non-empty composer is a two-tap clear, the same shape: the first
    /// press arms this and shows a hint, the next Esc clears, any other key
    /// disarms it. An empty composer needs no confirmation, so Esc goes straight
    /// through to the running turn.
    pub esc_clear_armed: bool,
    /// The open completion popup (slash `/` or file `@`), or None. At most one is
    /// open at a time; it floats above the composer and captures navigation /
    /// accept / cancel keys (plan 38 slice 4).
    pub popup: Option<menu::Popup>,
    /// Bumped whenever the popup is closed. An `@` search walks the tree off the
    /// event loop; this is how its result learns the user dismissed the menu
    /// meanwhile instead of reopening it (plan 263 review).
    popup_generation: u64,
    /// The slash-command catalog (built-ins + skills/commands), used to filter
    /// the `/` menu. Seeded once at startup via [`App::with_commands`].
    commands: Vec<menu::CommandInfo>,
    /// Current session working-directory projection, refreshed by CwdChanged.
    pub cwd: String,
    /// The session's git branch, or None outside a repository. Seeded at startup
    /// and refreshed when the session switches cwd (worktree enter/exit) or
    /// session (`/clear`, rewind); the footer shows it beside the mode badge.
    pub branch: Option<String>,
    /// The idle user selection. It is the only route projection changed by a
    /// successful provider switch; in-flight work uses [`frozen_route`].
    pub selected_route: Option<kloop_protocol::ActiveProviderRoute>,
    /// Route snapshot for the currently running turn/operation, if any.
    pub frozen_route: Option<kloop_protocol::ActiveProviderRoute>,
    frozen_context_window: Option<u64>,
    /// Last successful model choice per logical provider, used by the picker
    /// when a provider is selected without an explicit model.
    pub remembered_models: HashMap<String, String>,
    /// 上下文占用估算，随每轮采样和操作结束后的 `Usage` 事件刷新。
    pub context_used: u64,
    /// 当前选中路由的配置窗口，随成功的 provider/model 切换更新。
    pub context_window: Option<u64>,
}

/// Result of replacing a paste reservation with its text. `landing` tells the
/// caller whether the text actually landed (visible or stashed draft) or the
/// label was already gone; `Command` alone conflates the latter two.
pub struct PastedText {
    pub command: Command,
    pub landing: ReservationPaste,
}

/// 按稳定 id 管理一条可变状态行：活着时 `live` 记它在 `cells` 里的下标，冻结进
/// 原生 scrollback 后从 `live` 移出并进入 `frozen`，等到终态更新再追加一条链接行。
#[derive(Default)]
struct TrackedRows {
    live: HashMap<String, usize>,
    frozen: HashSet<String>,
}

impl TrackedRows {
    fn clear(&mut self) {
        self.live.clear();
        self.frozen.clear();
    }

    fn freeze(&mut self, id: String) {
        self.frozen.insert(id);
    }

    fn shift(&mut self, n: usize, len: usize) {
        shift_indices(&mut self.live, n, len);
    }

    fn apply(
        &mut self,
        cells: &mut Vec<Cell>,
        id: String,
        terminal: bool,
        cell: Cell,
        is_same_row: fn(&Cell) -> bool,
    ) {
        if let Some(index) = self.live.get(&id).copied() {
            if cells.get(index).is_some_and(is_same_row) {
                cells[index] = cell;
                if terminal {
                    self.live.remove(&id);
                }
                return;
            }
            self.live.remove(&id);
        }
        if self.frozen.contains(&id) {
            if !terminal {
                return;
            }
            self.frozen.remove(&id);
            cells.push(cell);
            return;
        }
        let index = cells.len();
        cells.push(cell);
        if !terminal {
            self.live.insert(id, index);
        }
    }
}

/// The alert a goal's own change deserves, if any.
fn goal_notification(change: &GoalUpdate) -> Option<Notification> {
    match change {
        GoalUpdate::Ended(GoalEnd::Met) => Some(Notification::GoalMet),
        GoalUpdate::Ended(GoalEnd::Dropped) => Some(Notification::GoalDropped),
        GoalUpdate::Paused {
            by: PausedBy::Kloop,
            ..
        } => Some(Notification::GoalPaused),
        GoalUpdate::Active { .. }
        | GoalUpdate::Paused {
            by: PausedBy::User, ..
        }
        | GoalUpdate::Ended(GoalEnd::Cleared) => None,
    }
}

/// 「记住的模型，否则用默认模型」：provider 选择器与 `/provider` 预览共用。
fn remembered_or_default_model(
    remembered_models: &HashMap<String, String>,
    provider: &kloop_protocol::ProviderDescriptor,
) -> String {
    remembered_models
        .get(&provider.id)
        .filter(|model| provider.models.contains(model))
        .cloned()
        .unwrap_or_else(|| provider.default_model.clone())
}

impl App {
    pub fn new(session_id: String) -> Self {
        Self {
            session_id,
            cells: Vec::new(),
            head_frozen: None,
            todos: None,
            show_todos: true,
            todo_panel_retired: false,
            composer: Composer::new(),
            submit_images: Vec::new(),
            in_flight: None,
            running: false,
            startup: None,
            interactions: VecDeque::new(),
            pending_steers: VecDeque::new(),
            turn_notifications: VecDeque::new(),
            goal: None,
            goal_change: None,
            waiting_notified: false,
            turn_outcome: ProgramStatus::Idle,
            panel_scroll: 0,
            panel_page_rows: PANEL_PAGE_ROWS,
            last_note: None,
            assistant_open: false,
            thinking_open: false,
            assistant_cells: HashMap::new(),
            reasoning_cells: HashMap::new(),
            tool_cells: HashMap::new(),
            agent_cells: HashMap::new(),
            background_rows: TrackedRows::default(),
            agent_message_rows: TrackedRows::default(),
            fork_picker: None,
            rewinding: false,
            provider_picker: None,
            mode: Mode::default(),
            ctrl_c_exit_armed: false,
            esc_clear_armed: false,
            popup: None,
            popup_generation: 0,
            commands: Vec::new(),
            cwd: String::new(),
            branch: None,
            selected_route: None,
            frozen_route: None,
            frozen_context_window: None,
            remembered_models: HashMap::new(),
            context_used: 0,
            context_window: None,
        }
    }

    /// Seed the slash-command catalog for the `/` menu (built-ins + skills).
    pub fn with_commands(mut self, commands: Vec<menu::CommandInfo>) -> Self {
        self.commands = commands;
        self
    }

    pub fn with_working_directory(mut self, cwd: String, branch: Option<String>) -> Self {
        self.cwd = cwd;
        self.branch = branch;
        self
    }

    /// Seed the footer's context window and used-token estimate from Config. The
    /// model half of the status arrives with the route via [`Self::with_route`].
    pub fn with_context(mut self, window: Option<u64>, used: u64) -> Self {
        self.context_window = window;
        self.context_used = used;
        self
    }

    pub fn with_route(mut self, route: kloop_protocol::ActiveProviderRoute) -> Self {
        self.selected_route = Some(route);
        self
    }

    pub(crate) fn display_route(&self) -> Option<&kloop_protocol::ActiveProviderRoute> {
        if self.running {
            self.frozen_route.as_ref().or(self.selected_route.as_ref())
        } else {
            self.selected_route.as_ref()
        }
    }

    pub(crate) fn display_context_window(&self) -> Option<u64> {
        if self.running && self.frozen_route.is_some() {
            self.frozen_context_window
        } else {
            self.context_window
        }
    }

    pub fn freeze_selected_route(&mut self) {
        if self.frozen_route.is_none() {
            self.frozen_route = self.selected_route.clone();
            self.frozen_context_window = self.context_window;
        }
    }

    fn clear_frozen_route(&mut self) {
        self.frozen_route = None;
        self.frozen_context_window = None;
    }

    /// Remember the model only after a successful provider transition. A late
    /// ProviderChanged for an older revision cannot overwrite newer selection.
    fn accept_selected_route(
        &mut self,
        route: kloop_protocol::ActiveProviderRoute,
        context_window: Option<u64>,
    ) {
        if self
            .selected_route
            .as_ref()
            .is_none_or(|current| route.revision >= current.revision)
        {
            self.remembered_models
                .insert(route.provider_id.clone(), route.model.clone());
            self.selected_route = Some(route);
            self.context_window = context_window;
        }
    }

    pub fn picker_model(&self, provider: &kloop_protocol::ProviderDescriptor) -> String {
        remembered_or_default_model(&self.remembered_models, provider)
    }

    /// Mirror a session the worker switched to, and drop every piece of view
    /// state that belonged to the old one. The caller fills the transcript.
    ///
    /// Returns steer text that was still waiting: the new session has a fresh
    /// inbox, so those entries belong to the old one and are gone. The caller
    /// says so in the rebuilt transcript instead of letting them disappear.
    fn switch_session(&mut self, session: crate::events::SessionSwitch) -> Vec<String> {
        let crate::events::SessionSwitch {
            session_id,
            route,
            context_window,
            mode,
            cwd,
            branch,
            todos,
            report: _,
        } = session;
        let unsent = std::mem::take(&mut self.pending_steers)
            .into_iter()
            .collect();
        self.session_id = session_id;
        self.accept_selected_route(route, context_window);
        self.mode = mode;
        self.cwd = cwd;
        self.branch = branch;
        // A new registry restarts its revisions, so the old revision is no
        // fence against it: the new session's list replaces outright.
        self.todos = Some(todos);
        self.todo_panel_retired = false;
        // Commands and rewinds run only while idle, so any prompt still queued
        // was raised by the old session's background work, which is stopped
        // now. Dropping a reply answers it with a denial.
        self.interactions.clear();
        self.waiting_notified = false;
        self.panel_scroll = 0;
        self.cells.clear();
        self.head_frozen = None;
        self.tool_cells.clear();
        self.agent_cells.clear();
        self.background_rows.clear();
        self.agent_message_rows.clear();
        self.assistant_cells.clear();
        self.reasoning_cells.clear();
        self.assistant_open = false;
        self.thinking_open = false;
        self.last_note = None;
        // Tab and desktop state belonged to the old session too.
        self.turn_outcome = ProgramStatus::Idle;
        self.turn_notifications.clear();
        self.goal_change = None;
        unsent
    }

    /// The transcript line for steers a session switch stranded, so they are
    /// visible rather than silently lost with the old session's inbox.
    fn push_unsent_steers(&mut self, unsent: Vec<String>) {
        if unsent.is_empty() {
            return;
        }
        let mut note = format!(
            "{} queued message(s) were not sent — the session changed:",
            unsent.len()
        );
        for text in unsent {
            note.push_str("\n  ↳ ");
            note.push_str(&text);
        }
        self.cells.push(Cell::System(note));
    }

    pub fn apply(&mut self, event: AgentEvent) {
        self.drop_withdrawn_interactions();
        match event {
            // Agent output — the single core Event stream (plan 39).
            AgentEvent::Core(ev) => self.apply_core(ev),
            AgentEvent::OperationFinished => self.apply_turn_ended(None),
            AgentEvent::System(text) => {
                self.assistant_open = false;
                self.thinking_open = false;
                self.cells.push(Cell::System(text));
            }
            AgentEvent::ProviderChanged {
                route,
                context_window,
            } => {
                self.accept_selected_route(route.clone(), context_window);
                self.cells.push(Cell::System(format!(
                    "provider: {} {} (revision {})",
                    route.provider_id, route.model, route.revision
                )));
            }
            AgentEvent::RouteFrozen {
                route,
                context_window,
            } => {
                if self.running {
                    self.frozen_route = Some(route);
                    self.frozen_context_window = context_window;
                }
            }
            AgentEvent::InputReturned { text, images } => self.return_input(text, images),
            AgentEvent::ProviderPicker(catalog) => {
                if catalog.providers.is_empty() {
                    self.cells
                        .push(Cell::System("no configured providers".into()));
                } else {
                    self.provider_picker =
                        Some(ProviderPicker::open(catalog, &self.remembered_models));
                }
            }
            AgentEvent::Cleared { session, version } => {
                let header = Cell::SessionHeader {
                    version,
                    model: session.route.model.clone(),
                    cwd: session.cwd.clone(),
                    branch: session.branch.clone(),
                    mode: session.mode.label().to_string(),
                };
                let mut note = format!("conversation cleared — new session {}", session.session_id);
                for line in &session.report {
                    note.push('\n');
                    note.push_str(line);
                }
                let unsent = self.switch_session(session);
                self.cells = vec![header, Cell::System(note)];
                self.push_unsent_steers(unsent);
                self.context_used = 0;
            }
            // The UI loop intercepts Quit before apply; this arm only keeps the
            // match exhaustive.
            AgentEvent::Quit => {}
            AgentEvent::ForkPoints(points) => {
                if points.is_empty() {
                    self.cells
                        .push(Cell::System("nothing to rewind to yet".into()));
                } else {
                    // Points are oldest-first; the newest turn (bottom of the
                    // list) is the usual rewind target, so start the cursor there.
                    let cursor = points.len() - 1;
                    self.fork_picker = Some(ForkPicker { points, cursor });
                }
            }
            AgentEvent::Forked { session, messages } => {
                let report = session.report.clone();
                let unsent = self.switch_session(session);
                // The fork's content, rebuilt exactly like resuming into a session.
                self.cells = cells_from_history(&messages);
                // cells_from_history tags the tail "resumed session"; relabel it
                // so the transcript says a rewind happened, not a resume. A
                // branch summary is new on the branch, not something kept.
                if matches!(self.cells.last(), Some(Cell::Note(_))) {
                    let kept = messages
                        .iter()
                        .filter(|message| message.injected != Some(Injected::BranchSummary))
                        .count();
                    self.cells.pop();
                    self.cells
                        .push(Cell::Note(format!("rewound — {kept} message(s) kept")));
                }
                if !report.is_empty() {
                    self.cells.push(Cell::System(report.join("\n")));
                }
                self.push_unsent_steers(unsent);
                self.fork_picker = None;
            }
            AgentEvent::Confirm { req, reply } => {
                // The requester may be gone before the event is consumed (a
                // sibling prompt failed and core withdrew the batch). Alerting
                // for it would announce a panel the next apply drops.
                if reply.is_closed() {
                    return;
                }
                // The plan goes in at the moment it was proposed, not when its
                // turn at the front of the queue comes: prompts can stack up
                // behind one another, and a plan that appeared third would read
                // as if it had been written after whatever came in meanwhile.
                if let Some(ConfirmPreview::Plan(plan)) = &req.preview {
                    self.post_plan(plan.clone());
                }
                self.interactions.push_back(PendingInteraction::Confirm {
                    req,
                    reply,
                    cursor: 0,
                });
            }
            AgentEvent::Question { req, reply } => {
                if reply.is_closed() {
                    return;
                }
                self.interactions
                    .push_back(PendingInteraction::Question(PendingQuestion::new(
                        req, reply,
                    )));
            }
        }
    }

    /// 记下一条 note：关掉流式输出、更新最近活动、追加 Note 行。
    fn push_note(&mut self, note: String) {
        self.assistant_open = false;
        self.thinking_open = false;
        self.last_note = Some(note.clone());
        self.cells.push(Cell::Note(note));
    }

    /// Project one core [`Event`] onto the transcript. Message and reasoning
    /// items are driven by their deltas (their start/complete events only bound
    /// the stream — the sealing is done by the next event clearing the open
    /// flag, exactly as before plan 39); tool calls and sub-agents map to status
    /// rows.
    fn apply_core(&mut self, ev: Event) {
        match ev {
            Event::ItemStarted { id, item } => self.apply_item_started(id, item),
            Event::ItemDelta { id, delta } => self.apply_item_delta(id, delta),
            Event::ItemCompleted { id, item } => self.apply_item_completed(id, item),
            // The turn bracket has no dedicated transcript cell.
            Event::TurnStarted => {}
            Event::TodoUpdated(snapshot) => {
                let accept = self
                    .todos
                    .as_ref()
                    .is_none_or(|current| snapshot.revision > current.revision);
                if accept {
                    self.todos = Some(snapshot);
                    self.todo_panel_retired = false;
                }
            }
            Event::BackgroundTaskUpdated(task) => self.apply_background_task(task),
            Event::AgentMessageUpdated(message) => self.apply_agent_message(message),
            Event::SteerDelivered { text } => {
                // The front-end put the message in the live queued area when it
                // was submitted; core now says it is in history, so it joins the
                // transcript at the point the model (and a resume) sees it.
                self.pending_steers.pop_front();
                self.assistant_open = false;
                self.thinking_open = false;
                self.cells.push(Cell::User(text.trim().to_string()));
            }
            Event::ScheduledTaskUpdated(task) => {
                if let Some(note) = Event::ScheduledTaskUpdated(task).as_note() {
                    self.push_note(note);
                }
            }
            Event::Note(note) => self.push_note(note),
            Event::CwdChanged { cwd, branch } => {
                let note = match &branch {
                    Some(branch) => format!("working directory → {cwd} (branch {branch})"),
                    None => format!("working directory → {cwd}"),
                };
                self.cwd = cwd;
                self.branch = branch;
                self.push_note(note);
            }
            Event::ModeChanged(mode) => {
                // exit_plan_mode flipped the gate on the agent side; keep the
                // status-bar badge in step.
                self.mode = mode;
            }
            Event::Usage(used) => {
                self.context_used = used;
            }
            Event::GoalUpdated(update) => {
                self.goal = match &update {
                    GoalUpdate::Active { .. } | GoalUpdate::Paused { .. } => Some(update.clone()),
                    GoalUpdate::Ended(_) => None,
                };
                self.goal_change = Some(update);
            }
            Event::TurnEnded(reason) => self.apply_turn_ended(Some(reason)),
        }
    }

    /// An item opened. Message/reasoning items claim a cell to stream into; a
    /// tool call or sub-agent gets its status row.
    fn apply_item_started(&mut self, id: String, item: Item) {
        match item {
            Item::AssistantMessage { text, .. } => {
                if let Some(&index) = self.assistant_cells.get(&id) {
                    self.replace_answer(index, text);
                } else {
                    self.assistant_cells.insert(id, self.cells.len());
                    self.cells.push(Cell::Assistant(text));
                }
                self.refresh_display_streaming();
            }
            Item::Reasoning { text, .. } => {
                if let Some(&index) = self.reasoning_cells.get(&id) {
                    if let Some(Cell::Thinking { text: current, .. }) = self.cells.get_mut(index) {
                        *current = text;
                    }
                } else {
                    self.reasoning_cells.insert(id, self.cells.len());
                    self.cells.push(Cell::Thinking {
                        text,
                        seconds: None,
                    });
                }
                self.refresh_display_streaming();
            }
            Item::ToolCall {
                agent, name, input, ..
            } => {
                let input = input.to_string();
                // A one-line "verb detail" preview used by the note stream and
                // the folded sub-agent row (the full cell is formatted at render).
                let preview = crate::toolrow::tool_preview(&name, &input);
                if !agent.is_empty() {
                    // A sub-agent's call folds into its Agent row: bump the
                    // counter, refresh the preview. No per-call cell, so
                    // parallel agents cannot interleave.
                    self.last_note = Some(format!("{agent} · {preview}"));
                    if let Some(Cell::Agent {
                        tools, last_tool, ..
                    }) = self.agent_cell(&agent)
                    {
                        *tools += 1;
                        *last_tool = preview;
                    }
                    return;
                }
                self.assistant_open = false;
                self.thinking_open = false;
                self.last_note = Some(preview);
                self.tool_cells.insert(id, self.cells.len());
                self.cells.push(Cell::Tool {
                    name,
                    input,
                    status: ToolStatus::Running,
                    output: None,
                });
            }
            Item::SubAgent { label, task, .. } => {
                self.assistant_open = false;
                self.thinking_open = false;
                self.last_note = Some(format!("{label} started: {task}"));
                self.agent_cells.insert(label.clone(), self.cells.len());
                self.cells.push(Cell::Agent {
                    agent: label,
                    task,
                    status: ToolStatus::Running,
                    tools: 0,
                    last_tool: String::new(),
                });
            }
        }
    }

    /// Streamed content for an open item. A delta may arrive before its
    /// `ItemStarted` (a resumed stream, a provider that only deltas), so each
    /// branch opens the cell it needs rather than assuming one is there.
    fn apply_item_delta(&mut self, id: String, delta: Delta) {
        match delta {
            Delta::Text(text) => {
                let index = match self.assistant_cells.get(&id).copied() {
                    Some(index) => index,
                    None => {
                        let index = self.cells.len();
                        self.assistant_cells.insert(id, index);
                        self.cells.push(Cell::Assistant(String::new()));
                        index
                    }
                };
                if let Some(Cell::Assistant(current)) = self.cells.get_mut(index) {
                    current.push_str(&text);
                }
                self.refresh_display_streaming();
            }
            Delta::Reasoning(text) => {
                let index = match self.reasoning_cells.get(&id).copied() {
                    Some(index) => index,
                    None => {
                        let index = self.cells.len();
                        self.reasoning_cells.insert(id, index);
                        self.cells.push(Cell::Thinking {
                            text: String::new(),
                            seconds: None,
                        });
                        index
                    }
                };
                if let Some(Cell::Thinking { text: current, .. }) = self.cells.get_mut(index) {
                    current.push_str(&text);
                }
                self.refresh_display_streaming();
            }
            // Program output has no dedicated transcript cell.
            Delta::Output(_) => {}
        }
    }

    /// An item sealed: the completed payload replaces whatever the deltas built,
    /// and the cell index is released.
    fn apply_item_completed(&mut self, id: String, item: Item) {
        match item {
            Item::AssistantMessage { text, .. } => {
                match self.assistant_cells.remove(&id) {
                    Some(index) => self.replace_answer(index, text),
                    None if !text.is_empty() => self.cells.push(Cell::Assistant(text)),
                    None => {}
                }
                self.refresh_display_streaming();
            }
            Item::Reasoning { text, .. } => {
                match self.reasoning_cells.remove(&id) {
                    Some(index) => {
                        if let Some(Cell::Thinking { text: current, .. }) =
                            self.cells.get_mut(index)
                        {
                            *current = text;
                        }
                    }
                    None if !text.is_empty() => self.cells.push(Cell::Thinking {
                        text,
                        seconds: None,
                    }),
                    None => {}
                }
                self.refresh_display_streaming();
            }
            Item::ToolCall {
                agent,
                status,
                output,
                ..
            } => {
                // Sub-agent calls have no cell of their own; their agent's
                // row is resolved by its own completion.
                if !agent.is_empty() {
                    return;
                }
                if let Some(&i) = self.tool_cells.get(&id)
                    && let Some(Cell::Tool {
                        status: cell_status,
                        output: out,
                        ..
                    }) = self.cells.get_mut(i)
                {
                    *cell_status = if status == ItemStatus::Completed {
                        ToolStatus::Ok
                    } else {
                        ToolStatus::Failed
                    };
                    // Keep the preview for the transcript; empty output
                    // leaves the row a single line.
                    if let Some(text) = output {
                        *out = Some(text);
                    }
                }
            }
            Item::SubAgent { label, status, .. } => {
                if let Some(Cell::Agent { status: cell, .. }) = self.agent_cell(&label) {
                    *cell = if status == ItemStatus::Completed {
                        ToolStatus::Ok
                    } else {
                        ToolStatus::Failed
                    };
                }
            }
        }
    }

    /// Put `text` in place of an answer's text: its item restarted, or completed
    /// with the full text. The answer may be the head with a prefix already in
    /// scrollback, frozen as settled against the old text — which holds for any
    /// continuation of that text, but not for a different one. Then the head
    /// comes back whole and re-freezes: a stretch of scrollback repeated beats
    /// one lost.
    fn replace_answer(&mut self, index: usize, text: String) {
        if let Some(Cell::Assistant(current)) = self.cells.get_mut(index) {
            if index == 0 && !text.starts_with(current.as_str()) {
                self.head_frozen = None;
            }
            *current = text;
        }
    }

    /// A background task's row: one cell per task, replaced in place while it
    /// runs and released once it reaches a terminal status.
    fn apply_background_task(&mut self, task: BackgroundTask) {
        self.assistant_open = false;
        self.thinking_open = false;
        if let Some(note) = Event::BackgroundTaskUpdated(task.clone()).as_note() {
            self.last_note = Some(note);
        }
        let terminal = task.status != BackgroundTaskStatus::Running;
        let id = task.id.clone();
        self.background_rows.apply(
            &mut self.cells,
            id,
            /*terminal*/ terminal,
            Cell::BackgroundTask(task),
            |cell| matches!(cell, Cell::BackgroundTask(_)),
        );
    }

    /// A peer message's row, on the same in-place-until-terminal rule as a
    /// background task.
    fn apply_agent_message(&mut self, message: AgentMessageUpdate) {
        self.assistant_open = false;
        self.thinking_open = false;
        if let Some(note) = Event::AgentMessageUpdated(message.clone()).as_note() {
            self.last_note = Some(note);
        }
        let id = message.id.to_string();
        let terminal = message.status != AgentMessageStatus::Queued;
        self.agent_message_rows.apply(
            &mut self.cells,
            id,
            /*terminal*/ terminal,
            Cell::AgentMessage(message),
            |cell| matches!(cell, Cell::AgentMessage(_)),
        );
    }

    /// Drop the completed operation's view state and record any turn outcome.
    fn apply_turn_ended(&mut self, reason: Option<EndReason>) {
        self.running = false;
        self.rewinding = false;
        self.in_flight = None;
        self.clear_frozen_route();
        self.assistant_open = false;
        self.thinking_open = false;
        self.assistant_cells.clear();
        self.reasoning_cells.clear();
        self.last_note = None;
        // Any prompt still queued belongs to the turn that just died;
        // dropping the senders resolves them as Deny.
        self.interactions.clear();
        self.waiting_notified = false;
        self.panel_scroll = 0;
        // The panel tracks a turn in flight, not a standing checklist:
        // it leaves the composer with the turn that raised it, finished
        // or not. Keeping an unfinished list pinned there was the
        // common case — a model that has delivered its answer rarely
        // goes back to tick its own boxes — and between turns it read as
        // work still running. The next todo update brings it back.
        self.todo_panel_retired = true;
        // An interrupted turn drops task futures mid-await, so a
        // sub-agent's completion may never arrive: no row may outlive
        // its turn still spinning.
        for cell in &mut self.cells {
            match cell {
                Cell::Agent { status, .. } if *status == ToolStatus::Running => {
                    *status = ToolStatus::Failed;
                }
                // The queue was just dropped, which core reads as a denial. Say
                // so: a plan left unanswered would sit in the transcript looking
                // like one that was signed off — and never become committable.
                Cell::Plan { status, .. } if *status == PlanStatus::Pending => {
                    *status = PlanStatus::Declined;
                }
                _ => {}
            }
        }
        let goal_change = self.goal_change.take();
        let Some(reason) = reason else {
            // `/goal resume` can run a long check and settle the goal without
            // a turn.
            self.turn_notifications
                .extend(goal_change.as_ref().and_then(goal_notification));
            return;
        };
        match reason {
            EndReason::Completed => match goal_change {
                // The next turn starts by itself: nothing to come back for.
                Some(GoalUpdate::Active { .. }) => self.turn_outcome = ProgramStatus::Done,
                // The turn had ended when the user interrupted the judgement.
                Some(GoalUpdate::Paused {
                    by: PausedBy::User, ..
                }) => self.turn_outcome = ProgramStatus::Idle,
                change => {
                    self.turn_outcome = ProgramStatus::Done;
                    self.turn_notifications.push_back(
                        change
                            .as_ref()
                            .and_then(goal_notification)
                            .unwrap_or(Notification::TurnCompleted),
                    );
                }
            },
            EndReason::MaxRounds => {
                self.cells.push(Cell::Note("stopped: max rounds".into()));
                self.turn_outcome = ProgramStatus::Error;
                self.turn_notifications.push_back(Notification::MaxRounds);
            }
            // The user ended it: the transcript note is enough, and no tab or
            // desktop alert should chase someone who just pressed the key.
            EndReason::Aborted => {
                self.cells.push(Cell::Note("interrupted".into()));
                self.turn_outcome = ProgramStatus::Idle;
            }
            // The turn is over because the user said No; the note says whose
            // move it is, since nothing else on screen does.
            EndReason::Stopped => {
                self.cells.push(Cell::Note(
                    "stopped — tell kloop what to do differently".into(),
                ));
                self.turn_outcome = ProgramStatus::Idle;
            }
            EndReason::Error(e) => {
                self.cells.push(Cell::Note(format!("error: {e}")));
                self.turn_outcome = ProgramStatus::Error;
                self.turn_notifications.push_back(Notification::TurnFailed);
            }
        }
    }

    /// Check focus and the live front panel when the event loop is ready to
    /// write. A terminal that has not reported focus counts as unfocused.
    pub(crate) fn take_notification(&mut self, focused: Option<bool>) -> Option<Notification> {
        self.drop_withdrawn_interactions();
        if focused == Some(true) {
            self.turn_notifications.clear();
            return None;
        }
        if let Some(notification) = self.turn_notifications.pop_front() {
            return Some(notification);
        }
        if self.waiting_notified {
            return None;
        }
        let notification = match self.interactions.front()? {
            PendingInteraction::Confirm { req, .. } => Notification::Approval {
                title: req.title.clone(),
            },
            PendingInteraction::Question(_) => Notification::Question,
        };
        self.waiting_notified = true;
        Some(notification)
    }

    /// What the tab should show: a pending panel outranks a running turn (that
    /// is exactly what the user must come back for), and the last outcome fills
    /// the idle gap until the next turn starts.
    pub(crate) fn program_status(&self) -> ProgramStatus {
        match self.interactions.front() {
            Some(PendingInteraction::Confirm { .. }) => {
                ProgramStatus::Waiting(WaitingKind::Approval)
            }
            Some(PendingInteraction::Question(_)) => ProgramStatus::Waiting(WaitingKind::Question),
            None if self.running || matches!(self.goal, Some(GoalUpdate::Active { .. })) => {
                ProgramStatus::Working
            }
            None => self.turn_outcome,
        }
    }

    /// The todo list as the chrome above the composer sees it: `None` while the
    /// list is empty or the panel has retired, even though the snapshot is still
    /// held. The panel, Ctrl+T and the footer hint all ask this one question, so
    /// they can never disagree about whether there is a panel to toggle.
    pub fn live_todos(&self) -> Option<&TodoSnapshot> {
        self.todos
            .as_ref()
            .filter(|snapshot| !snapshot.todos.is_empty() && !self.todo_panel_retired)
    }

    /// The composer's first word as a command name, when it names a known
    /// command or skill (the slash-menu catalog). `None` for ordinary text: a
    /// line like `/usr/bin is wrong` is a message, and an unknown `/word` is
    /// left to `commands::run`, which answers it with a listing.
    pub fn held_command(&self) -> Option<&str> {
        let rest = self.composer.text().trim().strip_prefix('/')?;
        let name = rest.split(char::is_whitespace).next()?;
        (!name.is_empty() && self.commands.iter().any(|command| command.name == name))
            .then_some(name)
    }

    fn refresh_display_streaming(&mut self) {
        let last = self.cells.len().checked_sub(1);
        self.assistant_open =
            last.is_some_and(|last| self.assistant_cells.values().any(|index| *index == last));
        self.thinking_open =
            last.is_some_and(|last| self.reasoning_cells.values().any(|index| *index == last));
    }

    /// How many of the head cell's rendered lines are already in native
    /// scrollback at `width`. A prefix frozen at another width says nothing
    /// about this one's wrapping, so it counts as zero: the cell comes back
    /// whole and the next commit re-freezes its overflow at the new width
    /// (a duplicated prefix in scrollback beats a blind cut in the live tail).
    pub(crate) fn head_skip(&self, width: usize) -> usize {
        match self.head_frozen {
            Some((frozen_width, lines)) if frozen_width == width => lines,
            _ => 0,
        }
    }

    /// Record that the head cell's first `lines` rendered lines (at `width`)
    /// have just been written into native scrollback.
    pub(crate) fn freeze_head_lines(&mut self, width: usize, lines: usize) {
        self.head_frozen = Some((width, lines));
    }

    /// Land the branch for `cwd` that the loop resolved off-thread. The
    /// `CwdChanged` event itself may carry none (the worktree tool leaving a
    /// tree), and the `git` read that fills it cannot block the event loop — so
    /// it arrives here later. Ignored once the session moved on, and the note
    /// written when the cwd changed is updated in place if it is still the last
    /// cell: it is the one place the transcript names the branch.
    pub fn fill_branch(&mut self, cwd: &str, branch: Option<String>) {
        if self.cwd != cwd {
            return;
        }
        let plain = format!("working directory → {cwd}");
        let with_branch = branch
            .as_ref()
            .map(|branch| format!("working directory → {cwd} (branch {branch})"));
        if let Some(Cell::Note(note)) = self.cells.last_mut()
            && *note == plain
            && let Some(with_branch) = with_branch
        {
            *note = with_branch;
        }
        self.branch = branch;
    }

    pub(crate) fn display_cell_live(&self, index: usize) -> bool {
        self.assistant_cells.values().any(|value| *value == index)
            || self.reasoning_cells.values().any(|value| *value == index)
    }

    /// Whether the last cell is an Assistant cell still receiving text deltas.
    /// The renderer streams that one cell with a safe-boundary buffer (so a
    /// half-formed markdown block shows raw, not reflowing); every other
    /// Assistant cell is sealed and renders as full markdown. A streaming
    /// Assistant is always the last cell — any other event closes it — so this
    /// is the single place the live/sealed distinction lives.
    pub fn streaming_assistant(&self) -> bool {
        self.assistant_open && matches!(self.cells.last(), Some(Cell::Assistant(_)))
    }

    /// The mirror of [`streaming_assistant`] for a live thinking block: the last
    /// cell is a Thinking still receiving deltas. The event loop renders this one
    /// with a running elapsed; any other cell is sealed and shows its final time.
    pub fn streaming_thinking(&self) -> bool {
        self.thinking_open && matches!(self.cells.last(), Some(Cell::Thinking { .. }))
    }

    /// Stamp the just-closed thinking block with how long it ran, so the frozen
    /// cell can show `∗ Thought for Xs`. Applies to the newest unsealed Thinking
    /// cell — at most one is open at a time, and it is the one just closed.
    pub fn seal_thinking(&mut self, seconds: u64) {
        if let Some(Cell::Thinking { seconds: s, .. }) = self
            .cells
            .iter_mut()
            .rev()
            .find(|c| matches!(c, Cell::Thinking { seconds: None, .. }))
        {
            *s = Some(seconds);
        }
    }

    /// Put a plan up for approval where its `exit_plan_mode` row stands. The row
    /// would otherwise sit above the plan still Running, which holds every
    /// commit behind it, so a plan taller than the screen could not reach
    /// scrollback until after it was answered (plan 214). It would also end as
    /// `✓` even when the plan is declined, since a decline is not a tool error;
    /// the plan's own ✓/✗ is the call's outcome. Same index, so no other index
    /// map moves; the call's late ToolEnd finds no row and is a no-op.
    fn post_plan(&mut self, text: String) {
        let plan = Cell::Plan {
            text,
            status: PlanStatus::Pending,
        };
        let row = self.cells.iter().rposition(|cell| {
            matches!(cell, Cell::Tool { name, status: ToolStatus::Running, .. }
                if name == "exit_plan_mode")
        });
        match row {
            Some(index) => {
                self.tool_cells.retain(|_, i| *i != index);
                self.cells[index] = plan;
            }
            // The row is already frozen into scrollback.
            None => self.cells.push(plan),
        }
    }

    /// Drop the prompts nobody is waiting on any more. A No stops the turn tree
    /// that asked it (plan 216), and core withdraws that tree's other pending
    /// approvals by dropping their futures, which closes the reply channel; left
    /// queued, each would be put to the user in turn with its answer going
    /// nowhere. Nothing tells the loop when that happens, but the withdrawn
    /// call's own completion event follows, so checking on every event is
    /// enough. A withdrawn plan keeps its Pending mark until the turn ends,
    /// which marks it not approved.
    fn drop_withdrawn_interactions(&mut self) {
        let before = self.interactions.len();
        self.interactions.retain(|interaction| match interaction {
            PendingInteraction::Confirm { reply, .. } => !reply.is_closed(),
            PendingInteraction::Question(question) => !question.reply.is_closed(),
        });
        if self.interactions.len() != before {
            self.panel_scroll = 0;
        }
        if self.interactions.is_empty() {
            self.waiting_notified = false;
        }
    }

    /// Stamp the oldest plan still awaiting an answer. `exit_plan_mode` is not
    /// concurrency-safe, so two plans are never on the table at once and the
    /// oldest pending cell is this answer's. If it has already been frozen into
    /// scrollback there is nothing left to stamp, and this is a no-op — the
    /// same way a late ToolEnd for a committed row is.
    fn settle_plan(&mut self, status: PlanStatus) {
        if let Some(Cell::Plan {
            status: current, ..
        }) = self.cells.iter_mut().find(
            |cell| matches!(cell, Cell::Plan { status, .. } if *status == PlanStatus::Pending),
        ) {
            *current = status;
        }
    }

    /// Close the transcript's turn with its wall-clock elapsed. The event loop
    /// owns the clock (the `App` has none), so it stamps this the moment
    /// `running` drops — after any end-of-turn note, so the rule sits last.
    pub fn seal_turn(&mut self, seconds: u64) {
        self.cells.push(Cell::TurnEnd(seconds));
    }

    fn agent_cell(&mut self, agent: &str) -> Option<&mut Cell> {
        let &i = self.agent_cells.get(agent)?;
        self.cells.get_mut(i)
    }

    /// Drop the first `n` cells: the event loop has just written them into the
    /// terminal's native scrollback (`insert_before`). Every index-into-`cells`
    /// map shifts down by `n`; entries that pointed into the committed prefix are
    /// dropped (their cells can no longer be mutated — they are frozen in
    /// scrollback, so a late ToolEnd/AgentEnd for them becomes a harmless no-op).
    pub fn drain_committed(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        let n = n.min(self.cells.len());
        // The partially frozen head is part of the committed prefix; whatever
        // comes next starts unfrozen.
        self.head_frozen = None;
        for cell in &self.cells[..n] {
            match cell {
                Cell::BackgroundTask(task) if task.status == BackgroundTaskStatus::Running => {
                    self.background_rows.freeze(task.id.clone());
                }
                Cell::AgentMessage(message) if message.status == AgentMessageStatus::Queued => {
                    self.agent_message_rows.freeze(message.id.to_string());
                }
                _ => {}
            }
        }
        self.cells.drain(0..n);
        // Every map from a key to a `cells` index shifts down by the committed
        // prefix; entries that pointed into it are dropped.
        let len = self.cells.len();
        shift_indices(&mut self.tool_cells, n, len);
        shift_indices(&mut self.agent_cells, n, len);
        self.background_rows.shift(n, len);
        self.agent_message_rows.shift(n, len);
        shift_indices(&mut self.assistant_cells, n, len);
        shift_indices(&mut self.reasoning_cells, n, len);
    }

    pub fn on_key(&mut self, composer_width: usize, key: KeyEvent) -> Command {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // Ctrl+C is a two-tap quit on every surface — main input, confirm popup,
        // rewind picker: the first press arms a hint, the second quits, any other
        // key disarms. Handle it before routing so all three agree (CC parity —
        // Esc does interrupt/dismiss, Ctrl+C exits). Ctrl+D is not bound: the
        // two-tap Ctrl+C is the only quit path.
        let was_armed = std::mem::take(&mut self.ctrl_c_exit_armed);
        // Both two-tap arms disarm on any key, so both are taken up front — every
        // branch below (including the ones that return early) is "any other key"
        // for the arm it does not own.
        let esc_was_armed = std::mem::take(&mut self.esc_clear_armed);
        if ctrl && key.code == KeyCode::Char('c') {
            if was_armed {
                return Command::Quit;
            }
            self.ctrl_c_exit_armed = true;
            return Command::None;
        }
        if ctrl
            && matches!(key.code, KeyCode::Char('t') | KeyCode::Char('T'))
            && self.live_todos().is_some()
        {
            self.show_todos = !self.show_todos;
            return Command::None;
        }
        // A pending interaction captures the keyboard.
        if !self.interactions.is_empty() {
            return self.on_interaction_key(composer_width, key);
        }
        if self.provider_picker.is_some() {
            return self.on_provider_key(key);
        }
        // So does an open rewind picker.
        if self.fork_picker.is_some() {
            return self.on_fork_key(key);
        }
        // A newline inside the composer instead of a submit: Ctrl+J (the reliable
        // LF), or Shift/Alt+Enter where the terminal distinguishes it. Handle it
        // before completion accept so an open menu cannot steal Shift+Enter.
        if is_composer_newline_key(&key) {
            self.composer.insert_newline();
            return self.after_edit();
        }
        // An open completion popup (slash `/` or file `@`) captures navigation /
        // accept / cancel; every other key falls through to edit the composer,
        // after which the tail re-syncs the popup (re-filter or close).
        if self.popup.is_some()
            && let Some(cmd) = self.on_popup_key(key)
        {
            return cmd;
        }
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Ctrl+V / Alt+V pastes an image off the OS clipboard (the terminal keeps
        // Cmd+V for its own text paste, so a distinct key like codex / CC). The
        // read is a side effect the loop performs.
        if (ctrl || alt) && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
            return Command::PasteClipboardImage;
        }
        match (key.code, ctrl) {
            // Esc is about the composer first: a draft is work, so dropping it
            // takes two taps with a hint in between (the Ctrl+C shape), and Esc
            // reaches the running turn only once there is nothing left to lose —
            // where it needs no confirmation and interrupts on the first press.
            // A confirm popup / rewind picker capture Esc before this (they
            // return early at the top of on_key); an open completion menu is
            // closed by `after_edit` below.
            (KeyCode::Esc, _) => {
                if !self.composer.is_blank() {
                    if !esc_was_armed {
                        self.esc_clear_armed = true;
                        return Command::None;
                    }
                    self.composer.clear();
                } else if self.running {
                    return Command::Interrupt;
                }
            }
            (KeyCode::Char('r'), true) => {
                // Rewind (plan 18) is idle-only: a running turn owns History, so
                // Ctrl+R is ignored mid-turn. The worker answers with ForkPoints.
                if !self.running {
                    return Command::RequestForkPoints;
                }
            }
            (KeyCode::Enter, _) => return self.submit_draft(),
            // shift+Tab cycles the permission mode (manual ⇄ plan; bypass is
            // opt-in via the CLI flag only). Allowed any time — the gate reads
            // the mode live per tool call.
            (KeyCode::BackTab, _) => {
                self.mode = self.mode.cycled();
                return Command::SetMode(self.mode);
            }
            // Everything else that edits the composer goes through
            // `composer_action`; a key it does not know is consumed silently —
            // this is where an unbound Meta chord is swallowed and where the
            // retired in-app scroll keys (the terminal's native scrollback owns
            // scrolling now) land.
            _ => match composer_action(&key) {
                Some(action) => self.composer.apply(action, composer_width),
                None => return Command::None,
            },
        }
        // A composer-editing key ran: re-sync the completion popup from the new
        // text/cursor (open/refilter a `/`/`@` menu, request a file search, or
        // close it). Non-editing arms above return directly and skip this.
        self.after_edit()
    }

    /// Re-derive the completion popup from the composer after an edit. Returns
    /// [`Command::SearchFiles`] when an `@`-token needs the loop to walk the
    /// tree; otherwise resolves the slash menu (or closes the popup) here and
    /// returns [`Command::None`].
    fn after_edit(&mut self) -> Command {
        match self.detect_trigger() {
            Some(target) if target.kind == menu::PopupKind::Slash => {
                let items = menu::slash_items(&self.commands, &target.query);
                self.popup = (!items.is_empty()).then_some(menu::Popup {
                    target,
                    items,
                    cursor: 0,
                });
                Command::None
            }
            // The loop searches and calls `set_file_results`; leave the current
            // popup (if any) until the results land so the menu doesn't flicker.
            Some(target) => Command::SearchFiles(target),
            None => {
                self.close_popup();
                Command::None
            }
        }
    }

    /// Close the completion menu, and tell any `@` search still walking the
    /// tree that its result is no longer wanted: the composer may still hold
    /// the same token (Esc does not edit it), so the target check in
    /// [`App::set_file_results`] alone would let it reopen a menu the user
    /// dismissed.
    fn close_popup(&mut self) {
        if self.popup.take().is_some() {
            self.popup_generation += 1;
        }
    }

    /// The generation of the current popup state; a file search carries it so a
    /// dismissal invalidates results already in flight.
    pub fn popup_generation(&self) -> u64 {
        self.popup_generation
    }

    /// The completion trigger at the cursor, unless the token sits inside a
    /// paste atom's label. A big paste whose last line ends in `@` leaves the
    /// cursor on `@]` — label text, not a mention — and accepting a completion
    /// there would rewrite the whole paste it stands for.
    pub(crate) fn detect_trigger(&self) -> Option<menu::CompletionTarget> {
        let target =
            menu::detect_trigger(self.composer.text(), self.composer.cursor(), !self.running)?;
        (!self.composer.range_touches_atom(target.range)).then_some(target)
    }

    /// 补全写回时 `@` 前的字符：同形引号会提前闭合提及，候选校验要按它来。
    pub(crate) fn file_mention_opening(&self, target: &menu::CompletionTarget) -> Option<char> {
        let text = self.composer.text();
        text.get(..target.range.start().get())
            .and_then(|prefix| prefix.chars().next_back())
    }

    /// A key while a completion popup is open. `Some(cmd)` when the popup consumed
    /// it (navigation / accept / cancel); `None` to let it fall through to
    /// composer editing (which then re-syncs via [`App::after_edit`]).
    fn on_popup_key(&mut self, key: KeyEvent) -> Option<Command> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => {
                self.popup.as_mut()?.move_up();
                Some(Command::None)
            }
            KeyCode::Down => {
                self.popup.as_mut()?.move_down();
                Some(Command::None)
            }
            KeyCode::Char('p') if ctrl => {
                self.popup.as_mut()?.move_up();
                Some(Command::None)
            }
            KeyCode::Char('n') if ctrl => {
                self.popup.as_mut()?.move_down();
                Some(Command::None)
            }
            // Tab / Enter complete the highlighted entry into the composer; Enter
            // does not submit while the menu is open (plan: Tab/Enter 补全).
            KeyCode::Tab | KeyCode::Enter => {
                self.accept_popup();
                Some(Command::None)
            }
            // Esc closes the menu without touching the composer (a running turn's
            // interrupt / idle clear is a second Esc, once the menu is gone).
            KeyCode::Esc => {
                self.close_popup();
                Some(Command::None)
            }
            _ => None,
        }
    }

    /// Insert the highlighted entry's replacement token and close the popup. The
    /// completed token carries a trailing space, so its trigger no longer fires.
    fn accept_popup(&mut self) {
        if let Some(popup) = self.popup.take() {
            if self.detect_trigger().as_ref() != Some(&popup.target) {
                return;
            }
            if let Some(item) = popup.selected() {
                if popup.target.kind == menu::PopupKind::File
                    && !kloop_core::mention::path_is_mentionable(
                        &item.label,
                        self.file_mention_opening(&popup.target),
                    )
                {
                    return;
                }
                self.composer
                    .replace_range(popup.target.range, popup.target.cursor, &item.insert);
            }
        }
    }

    /// Fill the file menu with the loop's search results for `target`. Ignored if
    /// the composer has moved on, so a late result cannot reopen a same-query
    /// token at another byte range; an empty result closes the popup.
    pub fn set_file_results(&mut self, target: menu::CompletionTarget, paths: Vec<String>) {
        if self.detect_trigger().as_ref() != Some(&target) || target.kind != menu::PopupKind::File {
            return;
        }
        let opening = self.file_mention_opening(&target);
        let items = menu::file_items(paths, opening);
        self.popup = (!items.is_empty()).then_some(menu::Popup {
            target,
            items,
            cursor: 0,
        });
    }

    /// Enter on the composer: submit it (or run a slash command / steer a
    /// running turn). Newline-insert (Shift/Alt+Enter, Ctrl+J) is routed before
    /// this. Public so a front-end that held the key — a paste still loading —
    /// can submit on its own instead of replaying an Enter that a panel opened
    /// meanwhile would answer.
    pub fn submit_draft(&mut self) -> Command {
        if self.composer.is_blank() {
            return Command::None;
        }
        // The compact display text (placeholders intact) — what slash detection
        // reads, and the echo for a slash command. Every other transcript cell
        // echoes the EXPANDED text: a `[Pasted #1: …]` label is a composer
        // affordance, and once the turn is sent the transcript has to show what
        // was actually sent (which is also what a resumed session replays).
        let display = self.composer.text().trim().to_string();
        // A slash command runs only when idle; it records no user message, but
        // it is echoed like one: `/compact` can work for a minute, and without
        // the echo pressing Enter leaves the screen exactly as it was. While a
        // turn runs, a '/'-line is steering.
        if !self.running
            && !display.is_empty()
            && (kloop_core::commands::is_command(&display) || self.held_command().is_some())
        {
            // The command line goes out EXPANDED — `/name <pasted block>` has to
            // reach the skill / summarizer as its content, not as a
            // `[Pasted #1: n chars]` label. Detection and the echo stay on the
            // display text: a placeholder never starts with `/`, and an echo is
            // an acknowledgement, so the raw paste does not belong in scrollback.
            let (command, draft) = self.composer.submit_command().expect("checked not blank");
            let command = command.trim().to_string();
            self.cells.push(Cell::User(display.clone()));
            self.in_flight = Some(InFlight::Command {
                draft,
                echo: display.clone(),
            });
            self.running = true;
            self.freeze_selected_route();
            return Command::Slash(command);
        }
        if self.rewinding {
            return Command::None;
        }
        if self.running {
            // A known command cannot run mid-turn — it owns session state, and
            // the front-end already treats the turn as busy — so the draft stays
            // in the composer and the hint above it says why. Pressing Enter
            // again once the turn ends submits it for real.
            if self.held_command().is_some() {
                return Command::None;
            }
            // Steering: the text and the images it names ride the running turn
            // (absorbed at its next round boundary). No new turn starts, and the
            // text does not enter the transcript yet: it waits in the queued
            // area until core says it was delivered, so the transcript order
            // matches the model's and a resume's. The echo is the text alone,
            // as a resumed steer replays.
            let sub = self.composer.submit().expect("checked not blank");
            self.pending_steers.push_back(sub.text.trim().to_string());
            self.submit_images = sub.images;
            return Command::Steer(sub.text);
        }
        let sub = self.composer.submit().expect("checked not blank");
        let echo = sub.text.trim().to_string();
        if !echo.is_empty() {
            self.cells.push(Cell::User(echo));
        }
        // Each image also replays as a placeholder line, like a resumed one.
        for source in &sub.images {
            self.cells.push(Cell::User(image_placeholder(source)));
        }
        self.submit_images = sub.images;
        self.in_flight = Some(InFlight::Turn(sub.draft));
        self.running = true;
        self.freeze_selected_route();
        Command::Submit(sub.text)
    }

    /// Take the images attached to the turn just submitted (the event loop builds
    /// the user message with them). Empty for a text-only turn.
    pub fn take_submit_images(&mut self) -> Vec<ImageSource> {
        std::mem::take(&mut self.submit_images)
    }

    /// The turn never happened — interrupted before the model produced a thing,
    /// so it is in neither history nor the session file. Undo the echo and put
    /// the input back in the composer to be fixed and resent.
    fn return_input(&mut self, text: String, images: Vec<ImageSource>) {
        let in_flight = self.in_flight.take();
        // A command's carried text is the expanded command line; its echo is the
        // display text (a paste label never starts with `/`). A turn's echo is
        // the sent text itself. The draft is matched against the text the worker
        // handed back, so a stale draft cannot clobber what the user is typing.
        let (draft, echo, command) = match in_flight {
            Some(InFlight::Command { draft, echo }) => (Some(draft), echo, true),
            Some(InFlight::Turn(draft)) if draft.text() == text => {
                (Some(draft), text.clone(), false)
            }
            Some(InFlight::Turn(_)) | None => (None, text.clone(), false),
        };
        // Esc only reaches a running turn from an empty composer (a draft makes
        // it a two-tap clear), but the user can start typing in the gap between
        // the interrupt and the worker handing this back. Their new draft wins:
        // leave the transcript and the composer alone rather than splicing the
        // old text into what they are now writing. A command left its images
        // behind, and labels alone are not a draft.
        if command {
            if self.composer.has_text() {
                return;
            }
        } else if !self.composer.is_blank() {
            return;
        }
        // The draft's images lead the returned ones and each was echoed; any
        // after them are `--image` blocks that rode this turn and ride the next.
        // A command echoed only its line; its images stayed in the composer and
        // were never transcript placeholders.
        let (restored, echoed) = match &draft {
            Some(draft) if command => (draft.image_count(), 0),
            Some(draft) => (draft.image_count(), draft.image_count()),
            None => (0, images.len()),
        };
        self.drop_input_echo(&echo, echoed);
        match draft {
            Some(draft) if command => self.composer.restore_command(draft),
            Some(draft) => self.composer.restore(draft),
            None if !text.is_empty() => self.composer.paste(&text),
            None => {}
        }
        for source in images.into_iter().skip(restored) {
            self.composer.attach_image(source);
        }
    }

    /// Drop the cells this input was echoed as — the text line plus one
    /// placeholder per attachment, exactly what [`App::submit_draft`] pushed.
    /// Matched against the returned text rather than counted blindly: if the
    /// tail is not that echo, the transcript keeps everything. A stale echo is
    /// cosmetic; deleting a cell that belongs to something else is not.
    fn drop_input_echo(&mut self, text: &str, images: usize) {
        // The `Cell::User` line immediately before `cut`, when that is what is
        // there. `cut == 0` (nothing left to inspect) reads as "no match".
        fn tail(cells: &[Cell], cut: usize) -> Option<&str> {
            match cells.get(cut.checked_sub(1)?)? {
                Cell::User(line) => Some(line.as_str()),
                _ => None,
            }
        }
        let echo = text.trim();
        let mut cut = self.cells.len();
        for _ in 0..images {
            if !tail(&self.cells, cut).is_some_and(|line| line.starts_with("[image: ")) {
                return;
            }
            cut -= 1;
        }
        if !echo.is_empty() {
            if tail(&self.cells, cut).is_none_or(|line| line != echo) {
                return;
            }
            cut -= 1;
        }
        // Cutting to nothing while the head cell has a prefix in native
        // scrollback would leave that prefix on screen with no cell behind it.
        // Scrollback cannot be erased, so the echo stays.
        if cut == 0 && self.head_frozen.is_some() {
            return;
        }
        self.cells.truncate(cut);
    }

    /// A bracketed-paste of text (the event loop routes image-file pastes to
    /// [`App::attach_image`] instead).
    pub fn paste_text(&mut self, s: &str) -> Command {
        let text = canonicalize_paste(s);
        if let Some(PendingInteraction::Question(question)) = self.interactions.front_mut()
            && question.phase == QuestionPhase::Other
        {
            question.editor.insert_text(&text);
            return Command::None;
        }
        self.composer.paste(&text);
        self.after_edit()
    }

    pub fn interaction_active(&self) -> bool {
        !self.interactions.is_empty()
    }

    pub fn question_editor_active(&self) -> bool {
        matches!(
            self.interactions.front(),
            Some(PendingInteraction::Question(PendingQuestion {
                phase: QuestionPhase::Other,
                ..
            }))
        )
    }

    fn on_interaction_key(&mut self, width: usize, key: KeyEvent) -> Command {
        match self.interactions.front() {
            Some(PendingInteraction::Confirm { .. }) => self.on_confirm_key(key),
            Some(PendingInteraction::Question(_)) => self.on_question_key(width, key),
            None => Command::None,
        }
    }

    /// Attach an already-read image at the cursor: a reservation filled on the
    /// spot. The live path reserves and resolves across the read instead; this
    /// is the one-step form tests and one-off callers want.
    #[cfg(test)]
    pub fn attach_image(&mut self, source: ImageSource) {
        let token = self.composer.reserve_image();
        self.composer.resolve_image(token, source);
        self.close_popup();
    }

    /// Reserve the `[Image #N]` a paste still reading its bytes will fill. The
    /// label is in the draft immediately, so it moves with edits and keeps its
    /// order among pastes; the token names it.
    pub fn reserve_image(&mut self) -> u64 {
        let token = self.composer.reserve_image();
        // The label edits the line under an open completion menu, so the menu
        // and any search filling it no longer describe this text.
        self.close_popup();
        token
    }

    /// Fill a reservation; `false` when its label is gone (deleted, or the
    /// draft was sent or cleared).
    pub fn resolve_image(&mut self, token: u64, source: ImageSource) -> bool {
        // Filling a label that is already in the text changes neither the text
        // nor the cursor, so a menu opened while the bytes were loading stays
        // where it is — and keeps owning Enter, which is what should answer it.
        self.composer.resolve_image(token, source)
    }

    /// Drop a reservation with no image behind it. `false` when its label is
    /// already gone.
    pub fn abandon_image(&mut self, token: u64) -> bool {
        self.composer.abandon_image(token)
    }

    /// The pasted path did not read as an image: replace its label with the
    /// paste's text, in whichever document holds the label (history recall can
    /// have stashed it). Never at the cursor of whatever draft is current by
    /// then. `command` is what a text paste in the visible draft would return;
    /// `landing` says where the text actually went (or that it could not).
    pub fn paste_text_at_reservation(&mut self, token: u64, text: &str) -> PastedText {
        let text = canonicalize_paste(text);
        match self.composer.paste_text_at_reservation(token, &text) {
            ReservationPaste::Visible => PastedText {
                command: self.after_edit(),
                landing: ReservationPaste::Visible,
            },
            landing @ (ReservationPaste::Stashed | ReservationPaste::Gone) => PastedText {
                command: Command::None,
                landing,
            },
        }
    }

    /// Which draft the composer holds. The composer advances it whenever the
    /// visible document is swapped — a submit, a clear, history recall — so
    /// work started against one document (a paste still loading, a submit held
    /// for it) can tell it is no longer looking at that one.
    pub fn draft_generation(&self) -> u64 {
        self.composer.document_generation()
    }

    fn on_confirm_key(&mut self, key: KeyEvent) -> Command {
        // Ctrl-modified keys are inert here: Ctrl+C (two-tap quit) is intercepted
        // before routing, and no other Ctrl combo should answer a prompt.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Command::None;
        }
        let Some(PendingInteraction::Confirm { req, cursor, .. }) = self.interactions.front_mut()
        else {
            return Command::None;
        };
        let choices = confirm_choices(req);
        let last = choices.len() - 1;
        let decision = match list_key(key.code, *cursor, choices.len()) {
            // Paging scrolls the panel body (a tall diff); the arrows belong
            // to the option list now, so a long preview is read with PgUp/PgDn.
            Some(ListKey::Page(pages)) => {
                let step = pages * self.panel_page_rows.max(1) as isize;
                self.panel_scroll = self.panel_scroll.saturating_add_signed(step);
                None
            }
            Some(ListKey::Moved(at)) => {
                *cursor = at;
                None
            }
            Some(ListKey::Pick(row)) => Some(choices[row].decision),
            None => match key.code {
                KeyCode::Enter => Some(choices[(*cursor).min(last)].decision),
                // Esc is the deny row, which is always last.
                KeyCode::Esc => Some(choices[last].decision),
                // The y/a/p/n letters a returning user's fingers already know.
                KeyCode::Char(c) => choices
                    .iter()
                    .find(|choice| choice.key == c.to_ascii_lowercase())
                    .map(|choice| choice.decision),
                _ => None,
            },
        };
        let Some(decision) = decision else {
            return Command::None;
        };
        let pending = self.interactions.pop_front().expect("checked non-empty");
        let PendingInteraction::Confirm { req, reply, .. } = pending else {
            unreachable!("interaction type changed while handling approval")
        };
        if matches!(req.preview, Some(ConfirmPreview::Plan(_))) {
            self.settle_plan(match decision {
                Decision::Allow(_) => PlanStatus::Approved,
                Decision::Deny | Decision::Stop => PlanStatus::Declined,
            });
        }
        // The next queued prompt (if any) starts unscrolled.
        self.panel_scroll = 0;
        let _ = reply.send(decision);
        Command::None
    }

    fn on_question_key(&mut self, width: usize, key: KeyEvent) -> Command {
        if key.modifiers.contains(KeyModifiers::CONTROL) && !self.question_editor_active() {
            return Command::None;
        }
        if key.code == KeyCode::Esc {
            self.resolve_question(QuestionOutcome::Cancelled);
            return Command::None;
        }

        let Some(PendingInteraction::Question(question)) = self.interactions.front_mut() else {
            return Command::None;
        };
        let mut outcome = None;
        match question.phase {
            QuestionPhase::Select => {
                let option_count = question.current().options.len();
                // The two rows past the options are Other and Chat about this.
                let key = match list_key(key.code, question.cursor, option_count + 2) {
                    Some(ListKey::Moved(at)) => {
                        if at != question.cursor {
                            question.cursor = at;
                            self.panel_scroll = 0;
                        }
                        return Command::None;
                    }
                    Some(ListKey::Page(pages)) => {
                        let step = pages * self.panel_page_rows.max(1) as isize;
                        self.panel_scroll = self.panel_scroll.saturating_add_signed(step);
                        return Command::None;
                    }
                    // A row number acts as "move there, then confirm" — or, on
                    // a multi-select's own options, as "tick that row".
                    Some(ListKey::Pick(row)) => {
                        let tick = question.current().multi_select && row < option_count;
                        if row != question.cursor {
                            question.cursor = row;
                            self.panel_scroll = 0;
                        }
                        KeyEvent::new(
                            if tick {
                                KeyCode::Char(' ')
                            } else {
                                KeyCode::Enter
                            },
                            key.modifiers,
                        )
                    }
                    None => key,
                };
                match key.code {
                    KeyCode::Char(' ') if question.current().multi_select => {
                        if question.cursor < option_count {
                            if let Some(position) = question
                                .selected
                                .iter()
                                .position(|index| *index == question.cursor)
                            {
                                question.selected.remove(position);
                            } else {
                                question.selected.push(question.cursor);
                                question.selected.sort_unstable();
                            }
                        }
                    }
                    KeyCode::Enter if question.cursor == option_count => {
                        question.phase = QuestionPhase::Other;
                        question.editor.clear();
                        self.panel_scroll = 0;
                    }
                    // The last row is Esc made visible: leave the question
                    // unanswered and hand the turn back to plain conversation.
                    KeyCode::Enter if question.cursor > option_count => {
                        outcome = Some(QuestionOutcome::Cancelled);
                    }
                    KeyCode::Enter if question.current().multi_select => {
                        if question.selected.is_empty() {
                            question.selected.push(question.cursor);
                        }
                        outcome = finish_question(question, None);
                        if outcome.is_none() {
                            self.panel_scroll = 0;
                        }
                    }
                    KeyCode::Enter => {
                        question.selected.clear();
                        question.selected.push(question.cursor);
                        outcome = finish_question(question, None);
                        if outcome.is_none() {
                            self.panel_scroll = 0;
                        }
                    }
                    _ => {}
                }
            }
            QuestionPhase::Other => {
                if is_composer_newline_key(&key) {
                    question.editor.insert_newline();
                } else if key.code == KeyCode::Enter
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    let value = question.editor.text().trim().to_string();
                    if !value.is_empty() {
                        outcome = finish_question(question, Some(value));
                        if outcome.is_none() {
                            self.panel_scroll = 0;
                        }
                    }
                } else if let Some(action) = composer_action(&key) {
                    question
                        .editor
                        .apply_with_prefix(action, width, QUESTION_PREFIX);
                }
            }
        }
        if let Some(outcome) = outcome {
            self.resolve_question(outcome);
        }
        Command::None
    }

    fn resolve_question(&mut self, outcome: QuestionOutcome) {
        let Some(PendingInteraction::Question(question)) = self.interactions.pop_front() else {
            return;
        };
        self.panel_scroll = 0;
        let _ = question.reply.send(outcome);
    }
    fn on_provider_key(&mut self, key: KeyEvent) -> Command {
        let picker = self.provider_picker.as_mut().expect("checked some");
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Command::None;
        }
        // A row number acts as "move there, then Enter": the panel prints those
        // numbers, so they have to answer.
        let key = match list_key(key.code, *picker.cursor(), picker.rows()) {
            Some(ListKey::Moved(at)) => {
                *picker.cursor() = at;
                return Command::None;
            }
            Some(ListKey::Pick(row)) => {
                *picker.cursor() = row;
                KeyEvent::new(KeyCode::Enter, key.modifiers)
            }
            _ => key,
        };
        match key.code {
            KeyCode::Enter if picker.stage == RoutePickerStage::Effort => {
                let command = picker.command();
                self.provider_picker = None;
                return Command::Slash(command);
            }
            KeyCode::Enter => picker.advance(&self.remembered_models),
            // Esc at the entry stage closes: `/effort` opened one list, and
            // backing out of it into a model list nobody asked for would answer
            // a different question than the one the command posed.
            KeyCode::Esc if picker.stage == picker.catalog.stage => self.provider_picker = None,
            KeyCode::Esc => {
                picker.stage = match picker.stage {
                    RoutePickerStage::Effort => RoutePickerStage::Model,
                    RoutePickerStage::Model | RoutePickerStage::Provider => {
                        RoutePickerStage::Provider
                    }
                };
            }
            _ => {}
        }
        Command::None
    }

    /// Keys for the open rewind picker: ↑↓/j/k move, Enter rewinds at the
    /// selected point, `s` summarizes the dropped turns first, Esc backs out
    /// without touching History (Ctrl+C is the two-tap quit, intercepted
    /// before routing here).
    fn on_fork_key(&mut self, key: KeyEvent) -> Command {
        let picker = self.fork_picker.as_mut().expect("checked some");
        // Ctrl-modified keys are inert here (Ctrl+C two-tap quit is intercepted
        // before routing; no Ctrl combo should move the cursor).
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Command::None;
        }
        // Same as everywhere else: the printed row numbers pick directly.
        let key = match list_key(key.code, picker.cursor, picker.points.len()) {
            Some(ListKey::Moved(at)) => {
                picker.cursor = at;
                return Command::None;
            }
            Some(ListKey::Pick(row)) => {
                picker.cursor = row;
                KeyEvent::new(KeyCode::Enter, key.modifiers)
            }
            _ => key,
        };
        match key.code {
            KeyCode::Enter => {
                // The picker is only opened with a non-empty list, so the cursor
                // always indexes a real point.
                let seq = picker.points[picker.cursor].seq;
                self.fork_picker = None;
                return Command::Fork {
                    seq,
                    abandoned: AbandonedBranch::Drop,
                };
            }
            // A full round-trip before anything changes on screen, so it is
            // busy like a slash command, and Esc gets the rewind back.
            KeyCode::Char('s') => {
                let seq = picker.points[picker.cursor].seq;
                self.fork_picker = None;
                self.running = true;
                self.rewinding = true;
                self.cells.push(Cell::Note(
                    "summarizing the turns being rewound away — Esc cancels the rewind".into(),
                ));
                return Command::Fork {
                    seq,
                    abandoned: AbandonedBranch::Summarize,
                };
            }
            KeyCode::Esc => self.fork_picker = None,
            _ => {}
        }
        Command::None
    }
}

/// Rebase one key→`cells`-index map after `n` leading cells left for native
/// scrollback: surviving entries shift down by `n`, entries into the committed
/// prefix drop. A late event for a dropped row is then a harmless no-op.
fn shift_indices(map: &mut HashMap<String, usize>, n: usize, cells: usize) {
    map.retain(|_, index| {
        *index = index.wrapping_sub(n);
        *index < cells
    });
}

fn finish_question(
    question: &mut PendingQuestion,
    other: Option<String>,
) -> Option<QuestionOutcome> {
    question.answers.push(QuestionAnswer {
        question_index: question.question_index,
        selected: std::mem::take(&mut question.selected),
        other,
    });
    if question.question_index + 1 < question.req.questions.len() {
        question.question_index += 1;
        question.cursor = 0;
        question.phase = QuestionPhase::Select;
        question.editor.clear();
        return None;
    }
    let answers = std::mem::take(&mut question.answers);
    Some(match question.req.validate_answers(&answers) {
        Ok(()) => QuestionOutcome::Answered(answers),
        Err(error) => QuestionOutcome::Unavailable(format!(
            "TUI produced an invalid question answer: {error}"
        )),
    })
}

/// One line for an injected message: what it was, and which one — two
/// reinjections in the same turn have to stay apart.
fn injected_label(injected: &Injected) -> String {
    match injected {
        // Handled by the caller, which shows the user's own words instead.
        Injected::Steering => "steering".into(),
        Injected::SubAgent { label } => format!("sub-agent result · {label}"),
        Injected::Program { label } => format!("background program result · {label}"),
        Injected::Workflow { task_id } => format!("workflow result · {task_id}"),
        Injected::Shell { id } => format!("background shell update · {id}"),
        Injected::Scheduled { id } => format!("scheduled task · {id}"),
        Injected::MissedScheduled { id } => format!("missed scheduled task · {id}"),
        Injected::SchedulerFailure => "scheduler failure".into(),
        Injected::Goal { turn } => format!("goal continuation · turn {turn}"),
        Injected::PeerMessage { from } => format!("peer agent message · from {from}"),
        Injected::PeerUndeliverable => "peer agent delivery failure".into(),
        Injected::ContextSummary => "context summary — earlier messages compacted".into(),
        Injected::DroppedPrefix => "earlier messages dropped without summarization".into(),
        Injected::UserAnchors => "your earlier messages, carried verbatim across compaction".into(),
        Injected::RestoredFiles => "files in use re-read after compaction".into(),
        Injected::BranchSummary => "what the rewound-away turns learned".into(),
        Injected::Hook => "hook output".into(),
        Injected::Harness => "harness reminder".into(),
    }
}

/// The transcript line for a user image, live echo and resumed replay alike:
/// the base64 is not shown, only that an image rode the turn.
fn image_placeholder(source: &ImageSource) -> String {
    let ImageSource::Base64 { media_type, .. } = source;
    format!("[image: {media_type}]")
}

/// Replay a resumed session's history into transcript cells so `--resume`
/// shows the conversation instead of a blank screen. Tool calls collapse to
/// the same status rows the live path produces: paired result's `is_error`
/// decides ✓/✗, and an unpaired call renders as failed (resume repair marks
/// orphans as interrupted errors anyway). Tool-result blocks themselves are
/// skipped — their content is history-internal.
pub fn cells_from_history(messages: &[Message]) -> Vec<Cell> {
    // Pair each tool_use with its result: the is_error decides ✓/✗ and the
    // (bounded) content becomes the preview under the row, same as the live path.
    let results: HashMap<&str, (bool, String)> = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                is_error,
                content,
            } => Some((
                tool_use_id.as_str(),
                (*is_error, content.as_text().chars().take(4000).collect()),
            )),
            _ => None,
        })
        .collect();
    let mut cells = Vec::new();
    for message in messages {
        // A user-role message is not always the user talking: the inbox reinjects
        // sub-agent results, background output and steering as user text so the
        // model folds them in, and compaction replaces a folded prefix the same
        // way. Replaying those verbatim shows machine framing as if it had been
        // typed — a background sub-agent's summary alone runs past twenty
        // thousand characters. The producer records what it made, so this reads
        // that identity rather than the framing prose (which is prompt wording,
        // and does get reworded).
        if let Some(injected) = &message.injected {
            cells.push(match injected {
                // Steering is the user talking; the framing was for the model.
                Injected::Steering => Cell::User(
                    message
                        .content
                        .iter()
                        .find_map(|block| match block {
                            ContentBlock::Text { text } => {
                                Some(kloop_core::inbox::steering_body(text).to_string())
                            }
                            _ => None,
                        })
                        .unwrap_or_default(),
                ),
                other => Cell::Note(injected_label(other)),
            });
            continue;
        }
        for block in &message.content {
            match (message.role, block) {
                (Role::User, ContentBlock::Text { text }) => {
                    cells.push(Cell::User(text.clone()));
                }
                (Role::User, ContentBlock::Image { source }) => {
                    cells.push(Cell::User(image_placeholder(source)));
                }
                (Role::Assistant, ContentBlock::Text { text }) => {
                    cells.push(Cell::Assistant(text.clone()));
                }
                // Empty thinking text (display=omitted models) has nothing to
                // show; redacted thinking never does.
                (Role::Assistant, ContentBlock::Thinking { thinking, .. })
                    if !thinking.is_empty() =>
                {
                    // No timing on disk, so a resumed block shows `∗ Thought`
                    // without an elapsed — and a second identical line says
                    // nothing the first did not. A turn often holds several
                    // blocks, so they fold into one row (keeping every block's
                    // text, which the row does not show but a future expander
                    // would).
                    match cells.last_mut() {
                        Some(Cell::Thinking {
                            text,
                            seconds: None,
                        }) => {
                            text.push_str("\n\n");
                            text.push_str(thinking);
                        }
                        _ => cells.push(Cell::Thinking {
                            text: thinking.clone(),
                            seconds: None,
                        }),
                    }
                }
                (Role::Assistant, ContentBlock::ToolUse { id, name, input }) => {
                    let (status, output) = match results.get(id.as_str()) {
                        Some((false, text)) => (ToolStatus::Ok, Some(text.clone())),
                        Some((true, text)) => (ToolStatus::Failed, Some(text.clone())),
                        // Orphaned call (killed session): failed, no result yet.
                        None => (ToolStatus::Failed, None),
                    };
                    cells.push(Cell::Tool {
                        name: name.clone(),
                        input: input.to_string(),
                        status,
                        output,
                    });
                }
                _ => {}
            }
        }
    }
    if !cells.is_empty() {
        cells.push(Cell::Note(format!(
            "resumed session — {} message(s)",
            messages.len()
        )));
    }
    cells
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Constructors for the core events the tests drive through `apply` — since
    // plan 39 the worker wraps every `Ui::emit` in `AgentEvent::Core`.
    fn text_delta(s: &str) -> AgentEvent {
        text_delta_for("m", s)
    }
    fn text_delta_for(id: &str, s: &str) -> AgentEvent {
        AgentEvent::Core(Event::ItemDelta {
            id: id.into(),
            delta: Delta::Text(s.into()),
        })
    }
    fn thinking_delta(s: &str) -> AgentEvent {
        AgentEvent::Core(Event::ItemDelta {
            id: "r".into(),
            delta: Delta::Reasoning(s.into()),
        })
    }
    fn tool_start(agent: &str, id: &str, name: &str, input: &str) -> AgentEvent {
        AgentEvent::Core(Event::ItemStarted {
            id: id.into(),
            item: Item::ToolCall {
                agent: agent.into(),
                name: name.into(),
                input: serde_json::from_str(input).unwrap(),
                status: ItemStatus::InProgress,
                output: None,
            },
        })
    }
    fn tool_end(agent: &str, id: &str, ok: bool, output: &str) -> AgentEvent {
        AgentEvent::Core(Event::ItemCompleted {
            id: id.into(),
            item: Item::ToolCall {
                agent: agent.into(),
                name: String::new(),
                input: serde_json::Value::Null,
                status: if ok {
                    ItemStatus::Completed
                } else {
                    ItemStatus::Failed
                },
                output: (!output.is_empty()).then(|| output.to_string()),
            },
        })
    }
    fn agent_start(agent: &str, task: &str) -> AgentEvent {
        AgentEvent::Core(Event::ItemStarted {
            id: agent.into(),
            item: Item::SubAgent {
                label: agent.into(),
                task: task.into(),
                status: ItemStatus::InProgress,
            },
        })
    }
    fn agent_end(agent: &str, ok: bool) -> AgentEvent {
        AgentEvent::Core(Event::ItemCompleted {
            id: agent.into(),
            item: Item::SubAgent {
                label: agent.into(),
                task: String::new(),
                status: if ok {
                    ItemStatus::Completed
                } else {
                    ItemStatus::Failed
                },
            },
        })
    }
    fn todo_snapshot(revision: u64, subject: &str) -> TodoSnapshot {
        TodoSnapshot {
            revision,
            todos: vec![kloop_core::tools::TodoItem {
                subject: subject.into(),
                status: kloop_core::tools::TodoStatus::Pending,
            }],
        }
    }

    fn completed_todo_snapshot(revision: u64, subject: &str) -> TodoSnapshot {
        let mut snapshot = todo_snapshot(revision, subject);
        snapshot.todos[0].status = kloop_core::tools::TodoStatus::Completed;
        snapshot
    }

    fn usage(u: u64) -> AgentEvent {
        AgentEvent::Core(Event::Usage(u))
    }

    fn turn_ended(reason: EndReason) -> AgentEvent {
        AgentEvent::Core(Event::TurnEnded(reason))
    }
    fn mode_changed(mode: Mode) -> AgentEvent {
        AgentEvent::Core(Event::ModeChanged(mode))
    }

    fn background_update(
        id: &str,
        kind: kloop_core::event::BackgroundTaskKind,
        run_id: Option<&str>,
        status: kloop_core::event::BackgroundTaskStatus,
        detail: Option<&str>,
        output_path: Option<&str>,
    ) -> AgentEvent {
        AgentEvent::Core(Event::BackgroundTaskUpdated(
            kloop_core::event::BackgroundTask {
                id: id.into(),
                run_id: run_id.map(str::to_string),
                kind,
                description: "inspect logs".into(),
                command: None,
                status,
                output_path: output_path.map(str::to_string),
                detail: detail.map(str::to_string),
            },
        ))
    }

    #[test]
    fn background_updates_upsert_one_session_owned_lifecycle_row() {
        use kloop_core::event::BackgroundTaskKind;
        use kloop_core::event::BackgroundTaskStatus;

        let mut app = App::new("s".into());
        app.apply(background_update(
            "workflow-4",
            BackgroundTaskKind::Workflow,
            Some("wf_4"),
            BackgroundTaskStatus::Running,
            None,
            None,
        ));
        app.apply(background_update(
            "workflow-4",
            BackgroundTaskKind::Workflow,
            Some("wf_4"),
            BackgroundTaskStatus::Running,
            Some("Verify"),
            None,
        ));
        app.apply(background_update(
            "workflow-4",
            BackgroundTaskKind::Workflow,
            Some("wf_4"),
            BackgroundTaskStatus::Completed,
            None,
            Some("/tmp/result.json"),
        ));

        assert_eq!(
            app.cells,
            vec![Cell::BackgroundTask(BackgroundTask {
                id: "workflow-4".into(),
                run_id: Some("wf_4".into()),
                kind: BackgroundTaskKind::Workflow,
                description: "inspect logs".into(),
                command: None,
                status: BackgroundTaskStatus::Completed,
                output_path: Some("/tmp/result.json".into()),
                detail: None,
            })]
        );
        assert!(app.background_rows.live.is_empty());
        assert!(app.background_rows.frozen.is_empty());
    }

    #[test]
    fn frozen_background_running_updates_are_ignored_and_terminal_is_linked() {
        use kloop_core::event::BackgroundTaskKind;
        use kloop_core::event::BackgroundTaskStatus;

        let mut app = App::new("s".into());
        app.apply(background_update(
            "program-2",
            BackgroundTaskKind::Program,
            Some("run-2"),
            BackgroundTaskStatus::Running,
            None,
            None,
        ));
        app.cells.push(Cell::Assistant("later".into()));
        app.drain_committed(1);
        assert_eq!(app.cells, vec![Cell::Assistant("later".into())]);
        assert!(app.background_rows.live.is_empty());
        assert!(app.background_rows.frozen.contains("program-2"));

        app.apply(background_update(
            "program-2",
            BackgroundTaskKind::Program,
            Some("run-2"),
            BackgroundTaskStatus::Running,
            Some("still running"),
            None,
        ));
        assert_eq!(app.cells, vec![Cell::Assistant("later".into())]);

        app.apply(background_update(
            "program-2",
            BackgroundTaskKind::Program,
            Some("run-2"),
            BackgroundTaskStatus::Failed,
            Some("exit 1"),
            Some("/tmp/program.err"),
        ));
        assert_eq!(app.cells.len(), 2);
        assert!(matches!(
            &app.cells[1],
            Cell::BackgroundTask(task)
                if task.id == "program-2"
                    && task.run_id.as_deref() == Some("run-2")
                    && task.status == BackgroundTaskStatus::Failed
        ));
        assert!(!app.background_rows.frozen.contains("program-2"));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn alt(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }

    fn front_confirm_cursor(app: &App) -> usize {
        match app.interactions.front() {
            Some(PendingInteraction::Confirm { cursor, .. }) => *cursor,
            _ => panic!("expected a queued confirmation"),
        }
    }

    fn front_confirm_description(app: &App) -> &str {
        match app.interactions.front() {
            Some(PendingInteraction::Confirm { req, .. }) => &req.description,
            _ => panic!("expected a queued confirmation"),
        }
    }

    fn question_request(multi_select: bool, preview: Option<&str>) -> QuestionRequest {
        QuestionRequest {
            questions: vec![kloop_core::interaction::Question {
                question: "Which option?".into(),
                header: "Choice".into(),
                options: vec![
                    kloop_core::interaction::QuestionOption {
                        label: "A".into(),
                        description: "first".into(),
                        preview: preview.map(str::to_string),
                    },
                    kloop_core::interaction::QuestionOption {
                        label: "B".into(),
                        description: "second".into(),
                        preview: None,
                    },
                ],
                multi_select,
            }],
            metadata: None,
        }
    }

    fn type_str(app: &mut App, s: &str) {
        for c in s.chars() {
            app.on_key(80, key(KeyCode::Char(c)));
        }
    }

    /// shift+Tab cycles the mode (manual ⇄ plan), updating the App's badge and
    /// emitting SetMode for the loop to apply; an exit_plan_mode approval
    /// (ModeChanged) refreshes the badge without a key.
    #[test]
    fn shift_tab_cycles_mode_and_mode_changed_syncs_badge() {
        let mut app = App::new("s".into());
        assert_eq!(app.mode, Mode::Manual);
        assert_eq!(
            app.on_key(80, key(KeyCode::BackTab)),
            Command::SetMode(Mode::Plan)
        );
        assert_eq!(app.mode, Mode::Plan);
        assert_eq!(
            app.on_key(80, key(KeyCode::BackTab)),
            Command::SetMode(Mode::Manual)
        );
        assert_eq!(app.mode, Mode::Manual);

        // The agent side leaving plan mode syncs the badge with no keypress.
        app.mode = Mode::Plan;
        app.apply(mode_changed(Mode::Bypass));
        assert_eq!(app.mode, Mode::Bypass);
    }

    #[test]
    fn todo_revisions_replace_atomically_and_ctrl_t_is_display_only() {
        let mut app = App::new("s".into());
        app.apply(text_delta("streaming"));
        let cells = app.cells.clone();
        assert!(app.streaming_assistant());

        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            0, "Seed",
        ))));
        assert_eq!(app.todos.as_ref().unwrap().revision, 0);
        assert_eq!(app.cells, cells);
        assert!(app.streaming_assistant());

        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            2, "Newest",
        ))));
        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            1, "Stale",
        ))));
        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            2,
            "Duplicate",
        ))));
        assert_eq!(app.todos.as_ref().unwrap().todos[0].subject, "Newest");
        assert_eq!(app.cells, cells);
        assert!(app.streaming_assistant());

        assert!(app.show_todos);
        assert_eq!(app.on_key(80, ctrl('t')), Command::None);
        assert!(!app.show_todos);
        assert_eq!(app.todos.as_ref().unwrap().revision, 2);
        assert_eq!(app.on_key(80, ctrl('t')), Command::None);
        assert!(app.show_todos);

        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(app.todos.as_ref().unwrap().revision, 2);
        app.apply(AgentEvent::Core(Event::TodoUpdated(TodoSnapshot {
            revision: 3,
            todos: Vec::new(),
        })));
        assert!(app.todos.as_ref().unwrap().todos.is_empty());
        assert!(app.show_todos);
        assert_eq!(app.on_key(80, ctrl('t')), Command::None);
        assert!(app.show_todos, "an empty list has no toggle target");
    }

    #[test]
    fn the_panel_retires_with_the_turn_that_raised_it() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            1, "Open",
        ))));
        assert!(app.live_todos().is_some(), "still up mid-turn");
        // An unfinished list goes too: the model that stopped answering is not
        // going to come back and tick its own boxes.
        app.apply(turn_ended(EndReason::Aborted));
        assert!(app.live_todos().is_none());

        app.apply(AgentEvent::Core(Event::TodoUpdated(
            completed_todo_snapshot(2, "Open"),
        )));
        assert!(app.live_todos().is_some());
        app.apply(turn_ended(EndReason::Completed));
        assert!(app.live_todos().is_none());

        // Display-only: the snapshot, its revision fence and the Ctrl+T
        // preference all survive, so a stale snapshot still loses and cannot
        // bring the panel back.
        assert_eq!(app.todos.as_ref().unwrap().revision, 2);
        assert!(app.show_todos);
        assert_eq!(app.on_key(80, ctrl('t')), Command::None);
        assert!(app.show_todos, "a retired panel has no toggle target");
        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            1, "Stale",
        ))));
        assert!(app.live_todos().is_none());

        // The next accepted snapshot — the next epoch's first todo — brings it
        // back with no keypress.
        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            3,
            "Next epoch",
        ))));
        assert_eq!(
            app.live_todos()
                .map(|snapshot| snapshot.todos[0].subject.as_str()),
            Some("Next epoch")
        );
    }

    #[test]
    fn deltas_accumulate_until_a_tool_row_splits_them() {
        let mut app = App::new("s".into());
        app.apply(text_delta("hel"));
        app.apply(text_delta("lo"));
        app.apply(tool_start("", "t1", "bash", "{}"));
        app.apply(text_delta_for("m2", "world"));
        app.apply(tool_end("", "t1", false, ""));

        assert_eq!(
            app.cells,
            vec![
                Cell::Assistant("hello".into()),
                Cell::Tool {
                    name: "bash".into(),
                    input: "{}".into(),
                    status: ToolStatus::Failed,
                    output: None,
                },
                Cell::Assistant("world".into()),
            ]
        );
    }

    /// Sub-agent events fold into one Agent row each: tool calls bump the
    /// counter and preview instead of adding cells, AgentEnd resolves the
    /// status — two parallel agents never interleave rows.
    #[test]
    fn subagent_events_fold_into_one_row_per_agent() {
        let mut app = App::new("s".into());
        app.apply(agent_start("agent-1", "find the bug"));
        app.apply(agent_start("agent-2", "write the docs"));
        // Interleaved tool activity from both agents plus the main agent.
        app.apply(tool_start("agent-1", "t1", "grep", "{\"pattern\":\"bug\"}"));
        app.apply(tool_start(
            "agent-2",
            "t2",
            "read_file",
            "{\"path\":\"README\"}",
        ));
        app.apply(tool_end("agent-1", "t1", true, ""));
        app.apply(tool_start(
            "agent-1",
            "t3",
            "bash",
            "{\"command\":\"cargo test\"}",
        ));
        app.apply(agent_end("agent-1", true));
        app.apply(agent_end("agent-2", false));

        assert_eq!(
            app.cells,
            vec![
                Cell::Agent {
                    agent: "agent-1".into(),
                    task: "find the bug".into(),
                    status: ToolStatus::Ok,
                    tools: 2,
                    // The folded preview is the human-readable form now.
                    last_tool: "Bash $ cargo test".into(),
                },
                Cell::Agent {
                    agent: "agent-2".into(),
                    task: "write the docs".into(),
                    status: ToolStatus::Failed,
                    tools: 1,
                    last_tool: "Read README".into(),
                },
            ]
        );
    }

    /// Committing the front cells to scrollback drops them here and re-bases
    /// every index-into-`cells` map: entries in the committed prefix vanish,
    /// the rest shift down by the committed count.
    #[test]
    fn drain_committed_rebases_index_maps() {
        let mut app = App::new("s".into());
        app.apply(tool_start("", "t1", "bash", "{}"));
        app.cells.push(Cell::Assistant("middle".into()));
        app.apply(tool_start("", "t2", "grep", "{}"));
        assert_eq!(app.cells.len(), 3);

        app.drain_committed(2);
        assert_eq!(app.cells.len(), 1);
        assert_eq!(app.tool_cells.get("t1"), None, "committed cell dropped");
        assert_eq!(app.tool_cells.get("t2"), Some(&0), "survivor shifted down");

        // A late ToolEnd for the now-frozen t1 is a harmless no-op; t2 resolves.
        app.apply(tool_end("", "t1", true, ""));
        app.apply(tool_end("", "t2", true, ""));
        assert_eq!(
            app.cells,
            vec![Cell::Tool {
                name: "grep".into(),
                input: "{}".into(),
                status: ToolStatus::Ok,
                output: None,
            }]
        );
    }

    /// A sub-agent still Running when the turn dies (interrupt drops the task
    /// future before its AgentEnd) is patched to Failed.
    #[test]
    fn turn_end_fails_agents_left_running() {
        let mut app = App::new("s".into());
        app.running = true;
        app.apply(agent_start("agent-1", "long job"));
        app.apply(turn_ended(EndReason::Aborted));
        assert_eq!(
            app.cells[0],
            Cell::Agent {
                agent: "agent-1".into(),
                task: "long job".into(),
                status: ToolStatus::Failed,
                tools: 0,
                last_tool: String::new(),
            }
        );
    }

    #[test]
    fn turn_end_does_not_fail_session_owned_background_rows() {
        let mut app = App::new("s".into());
        app.running = true;
        app.apply(background_update(
            "agent-9",
            kloop_core::event::BackgroundTaskKind::Agent,
            None,
            BackgroundTaskStatus::Running,
            None,
            None,
        ));
        app.apply(turn_ended(EndReason::Aborted));
        assert!(matches!(
            &app.cells[0],
            Cell::BackgroundTask(task) if task.status == BackgroundTaskStatus::Running
        ));
        assert_eq!(app.background_rows.live.get("agent-9"), Some(&0));
    }

    /// Thinking and answer deltas are routed by item id even when the two
    /// channels interleave; each lifecycle owns one cell.
    #[test]
    fn interleaved_display_deltas_keep_one_cell_per_item() {
        let mut app = App::new("s".into());
        app.apply(thinking_delta("let me"));
        app.apply(thinking_delta(" see"));
        app.apply(text_delta("answer"));
        app.apply(thinking_delta(" more thought"));
        app.apply(text_delta("!"));

        assert_eq!(
            app.cells,
            vec![
                Cell::Thinking {
                    text: "let me see more thought".into(),
                    seconds: None
                },
                Cell::Assistant("answer!".into()),
            ]
        );
    }

    #[test]
    fn interleaved_display_completion_updates_the_original_cells() {
        let mut app = App::new("s".into());
        app.apply(text_delta("a"));
        app.apply(thinking_delta("r"));
        app.apply(text_delta("b"));
        app.apply(AgentEvent::Core(Event::ItemCompleted {
            id: "m".into(),
            item: Item::AssistantMessage {
                text: "ab".into(),
                status: ItemStatus::Completed,
            },
        }));
        app.apply(AgentEvent::Core(Event::ItemCompleted {
            id: "r".into(),
            item: Item::Reasoning {
                text: "r".into(),
                status: ItemStatus::Failed,
            },
        }));

        assert_eq!(
            app.cells,
            vec![
                Cell::Assistant("ab".into()),
                Cell::Thinking {
                    text: "r".into(),
                    seconds: None,
                },
            ]
        );
    }

    /// A streaming answer at the head may have its settled prefix in
    /// scrollback. Completing it with the text it grew to keeps that seam; a
    /// completion that is not a continuation of it gives the seam up, so the
    /// answer comes back whole instead of resuming mid-way through other text.
    #[test]
    fn an_answer_replaced_by_other_text_gives_up_its_frozen_prefix() {
        let complete = |text: &str| {
            AgentEvent::Core(Event::ItemCompleted {
                id: "m".into(),
                item: Item::AssistantMessage {
                    text: text.into(),
                    status: ItemStatus::Completed,
                },
            })
        };
        let mut app = App::new("s".into());
        app.apply(text_delta("first para\n\nsecond"));
        app.freeze_head_lines(40, 1);
        app.apply(complete("first para\n\nsecond para"));
        assert_eq!(app.head_skip(40), 1, "a continuation keeps the seam");

        let mut app = App::new("s".into());
        app.apply(text_delta("first para\n\nsecond"));
        app.freeze_head_lines(40, 1);
        app.apply(complete("rewritten"));
        assert_eq!(app.head_skip(40), 0, "other text drops it");
    }

    #[test]
    fn forward_delete_routes_to_a_whole_grapheme() {
        let mut app = App::new("s".into());
        type_str(&mut app, "a👩🏽‍💻z");
        app.on_key(80, key(KeyCode::Home));
        app.on_key(80, key(KeyCode::Right));
        assert_eq!(app.on_key(80, key(KeyCode::Delete)), Command::None);
        assert_eq!(app.composer.text(), "az");
        app.on_key(80, key(KeyCode::End));
        assert_eq!(app.on_key(80, key(KeyCode::Delete)), Command::None);
        assert_eq!(app.composer.text(), "az");
    }

    #[test]
    fn paste_newlines_and_control_chars_are_canonicalized_without_trimming_content() {
        for (input, expected) in [
            ("abc\ndef", "abc\ndef"),
            ("abc\r\ndef", "abc\ndef"),
            ("abc\rdef", "abc\ndef"),
            (" abc\r\ndef \n", " abc\ndef \n"),
            // Indented code keeps its indentation, in columns the terminal can
            // actually draw.
            ("if x {\n\treturn;\n}", "if x {\n    return;\n}"),
            // Control bytes the terminal would render as nothing at best.
            ("a\u{7}b\u{1b}[0mc", "ab[0mc"),
        ] {
            assert_eq!(canonicalize_paste(input), expected);

            let mut app = App::new("s".into());
            assert_eq!(app.paste_text(input), Command::None);
            assert_eq!(app.composer.text(), expected);
            assert_eq!(
                app.on_key(80, key(KeyCode::Enter)),
                Command::Submit(expected.into())
            );
        }
    }

    /// A pasted tab keeps its indentation on screen — four columns wide, with
    /// the cursor after the last one. A raw tab would have counted one column
    /// here and been dropped by the renderer entirely.
    #[test]
    fn pasted_tab_indentation_is_visible_and_moves_the_cursor() {
        let mut app = App::new("s".into());
        assert_eq!(app.paste_text("a\n\tb"), Command::None);
        assert_eq!(app.composer.text(), "a\n    b");
        let view = app.composer.view(80);
        let rows: Vec<String> = view
            .rows
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(rows, vec!["› a".to_string(), "      b".to_string()]);
        assert_eq!((view.cursor_row, view.cursor_col), (1, 7));
    }

    /// A big paste whose preview ends in `@` leaves the cursor on `@]` — the
    /// label's own tail, whose `]` happens to match a path like `app/[id]/page.tsx`.
    /// That is not a mention: accepting a completion there would rewrite the
    /// whole paste the label stands for.
    #[test]
    fn a_paste_label_ending_in_at_does_not_trigger_the_file_menu() {
        let mut app = App::new("s".into());
        let pasted = "please check cc @\nline two\nline three\nline four\nline five";
        assert_eq!(app.paste_text(pasted), Command::None);
        assert!(
            app.composer.text().ends_with("@]"),
            "{}",
            app.composer.text()
        );
        assert!(app.popup.is_none());
    }

    #[test]
    fn newline_shortcuts_insert_without_submit_then_enter_submits_multiline() {
        let shortcuts = [
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        ];

        for shortcut in shortcuts {
            let mut app = App::new("s".into());
            type_str(&mut app, "first");
            assert_eq!(app.on_key(80, shortcut), Command::None);
            assert_eq!(app.composer.text(), "first\n");
            assert!(!app.running);
            assert!(app.cells.is_empty());

            type_str(&mut app, "second");
            assert_eq!(
                app.on_key(80, key(KeyCode::Enter)),
                Command::Submit("first\nsecond".into())
            );
            assert_eq!(app.cells, vec![Cell::User("first\nsecond".into())]);
        }
    }

    #[test]
    fn vertical_navigation_uses_the_current_composer_width() {
        let mut app = App::new("s".into());
        type_str(&mut app, "history");
        app.composer.submit();
        type_str(&mut app, "abcdefgh");
        app.on_key(6, key(KeyCode::Up));
        assert_eq!(app.composer.text(), "abcdefgh", "soft row, not history");
        app.on_key(6, key(KeyCode::Up));
        assert_eq!(app.composer.text(), "abcdefgh", "soft row, not history");
        app.on_key(6, key(KeyCode::Up));
        assert_eq!(app.composer.text(), "history");
    }

    #[test]
    fn typing_editing_and_submit() {
        let mut app = App::new("s".into());
        type_str(&mut app, "你好ab");
        app.on_key(80, key(KeyCode::Left));
        app.on_key(80, key(KeyCode::Backspace)); // removes 'a'
        app.on_key(80, key(KeyCode::Home));
        app.on_key(80, key(KeyCode::Right));
        type_str(&mut app, "x");
        assert_eq!(app.composer.text(), "你x好b");

        let cmd = app.on_key(80, key(KeyCode::Enter));
        assert_eq!(cmd, Command::Submit("你x好b".into()));
        assert!(app.running);
        assert_eq!(app.composer.text(), "");
        assert_eq!(app.cells, vec![Cell::User("你x好b".into())]);

        // While running, Enter steers instead of starting a new turn. The text
        // waits in the queued area, not in the transcript, until delivery.
        type_str(&mut app, "next");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Steer("next".into())
        );
        assert_eq!(app.cells, vec![Cell::User("你x好b".into())]);
        assert_eq!(app.pending_steers, VecDeque::from(["next".into()]));
    }

    /// Steering (Enter while a turn runs) queues the text as Command::Steer
    /// without ending the turn and without entering the transcript; the
    /// delivery event is what moves it into the cells, in FIFO order.
    #[test]
    fn steering_while_running_queues_without_a_new_turn() {
        let mut app = App::new("s".into());
        app.running = true;
        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            4,
            "Retained while steering",
        ))));
        app.show_todos = false;
        type_str(&mut app, "also do X");
        let cmd = app.on_key(80, key(KeyCode::Enter));
        assert_eq!(cmd, Command::Steer("also do X".into()));
        assert!(app.running, "steering does not end or restart the turn");
        assert_eq!(app.composer.text(), "");
        assert!(
            app.cells.is_empty(),
            "nothing joins the transcript before delivery"
        );
        assert_eq!(
            app.pending_steers,
            VecDeque::from(["also do X".to_string()])
        );
        assert_eq!(app.todos.as_ref().unwrap().revision, 4);
        assert_eq!(
            app.todos.as_ref().unwrap().todos[0].subject,
            "Retained while steering"
        );
        assert!(!app.show_todos);

        // Two waiting messages are delivered one event at a time, in order.
        type_str(&mut app, "and then Y");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Steer("and then Y".into())
        );
        app.apply(AgentEvent::Core(Event::SteerDelivered {
            text: "also do X".into(),
        }));
        assert_eq!(app.cells, vec![Cell::User("also do X".into())]);
        assert_eq!(
            app.pending_steers,
            VecDeque::from(["and then Y".to_string()])
        );
        app.apply(AgentEvent::Core(Event::SteerDelivered {
            text: "and then Y".into(),
        }));
        assert_eq!(
            app.cells,
            vec![
                Cell::User("also do X".into()),
                Cell::User("and then Y".into()),
            ]
        );
        assert!(app.pending_steers.is_empty());

        // An unexpected empty queue must not lose the delivery: the event is
        // still the transcript's source of truth.
        app.apply(AgentEvent::Core(Event::SteerDelivered {
            text: "from elsewhere".into(),
        }));
        assert_eq!(app.cells.last(), Some(&Cell::User("from elsewhere".into())));
    }

    /// A rewind that is summarizing takes the keyboard like a command, not like
    /// a turn: Enter does nothing and the draft stays in the composer. It is
    /// never queued as steering into the session being left.
    #[test]
    fn typing_during_a_rewind_stays_in_the_composer() {
        let mut app = App::new("s".into());
        app.running = true;
        app.rewinding = true;
        type_str(&mut app, "keep this draft");
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(app.composer.text(), "keep this draft");
        assert!(app.pending_steers.is_empty());
    }

    fn png(data: &str) -> ImageSource {
        ImageSource::Base64 {
            media_type: "image/png".into(),
            data: data.into(),
        }
    }

    /// 误粘的图片紧挨着光标，按 Backspace 就整块删掉，随后的 Enter 不再把它送出。
    #[test]
    fn backspace_after_a_pasted_image_removes_it() {
        let mut app = App::new("s".into());
        app.attach_image(png("one"));
        assert_eq!(app.composer.text(), "[Image #1]");
        assert_eq!(app.on_key(80, key(KeyCode::Backspace)), Command::None);
        assert!(app.composer.is_blank());
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert!(app.take_submit_images().is_empty());
    }

    /// A fresh turn sends the text with its `[Image #N]` placeholders and the
    /// images in placeholder order; the echo is the text plus one line per
    /// image, exactly what a resumed session replays.
    #[test]
    fn a_fresh_turn_sends_its_images_in_placeholder_order() {
        let mut app = App::new("s".into());
        type_str(&mut app, "compare ");
        app.attach_image(png("one"));
        type_str(&mut app, " with ");
        app.attach_image(png("two"));
        let text = "compare [Image #1] with [Image #2]";
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit(text.into())
        );
        assert_eq!(app.take_submit_images(), vec![png("one"), png("two")]);
        assert_eq!(
            app.cells,
            vec![
                Cell::User(text.into()),
                Cell::User("[image: image/png]".into()),
                Cell::User("[image: image/png]".into()),
            ]
        );
    }

    /// Steering carries the images its text names into the running turn, an
    /// image-only steer included; the echo is the text, as a resumed steer
    /// replays.
    #[test]
    fn steering_carries_its_images_into_the_running_turn() {
        let mut app = App::new("s".into());
        app.running = true;
        app.attach_image(png("one"));
        type_str(&mut app, " look");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Steer("[Image #1] look".into())
        );
        assert_eq!(app.take_submit_images(), vec![png("one")]);
        assert!(app.composer.is_blank());

        // 下一条输入从 #1 重新编号。
        app.attach_image(png("two"));
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Steer("[Image #1]".into())
        );
        assert_eq!(app.take_submit_images(), vec![png("two")]);
        assert_eq!(
            app.pending_steers,
            VecDeque::from(["[Image #1] look".to_string(), "[Image #1]".to_string()])
        );
        assert!(
            app.cells.is_empty(),
            "the echoes wait in the queued area until delivery"
        );
    }

    /// An idle slash line routes to the worker as Command::Slash, marks the app
    /// busy, and echoes itself into the transcript — a command that works for a
    /// minute (`/compact`) must not leave the screen unchanged. While a turn
    /// runs, the same text is steering — Ctrl+C is the only hard stop.
    #[test]
    fn slash_command_routes_only_when_idle() {
        let mut app = App::new("s".into());
        type_str(&mut app, "/help");
        let cmd = app.on_key(80, key(KeyCode::Enter));
        assert_eq!(cmd, Command::Slash("/help".into()));
        assert!(app.running, "the app shows busy until the worker replies");
        assert_eq!(app.composer.text(), "");
        assert_eq!(app.cells, vec![Cell::User("/help".into())]);

        // While running, a '/'-line is just steering text, not a command.
        type_str(&mut app, "/cost");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Steer("/cost".into())
        );
        assert_eq!(app.cells, vec![Cell::User("/help".into())]);
        assert_eq!(app.pending_steers, VecDeque::from(["/cost".to_string()]));
    }

    /// A skill's expanded prompt is not the user's input: interrupted before the
    /// model replied, the composer gets back the line that was typed, so
    /// retrying runs the skill again instead of submitting whatever its body
    /// expanded to (a body that starts with `/` would run a different command).
    #[test]
    fn an_interrupted_skill_command_restores_the_typed_line() {
        let mut app = App::new("restore-command".into());
        type_str(&mut app, "/review the diff");
        assert!(matches!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Slash(_)
        ));
        assert_eq!(app.composer.text(), "");
        app.apply(AgentEvent::InputReturned {
            text: "/review the diff".into(),
            images: Vec::new(),
        });
        assert_eq!(app.composer.text(), "/review the diff");
        assert!(
            !app.cells
                .iter()
                .any(|cell| matches!(cell, Cell::User(line) if line == "/review the diff")),
            "the echo goes back with the input"
        );
    }

    /// The images left in the composer by a slash command are the user's. If
    /// they clear them while the command runs, an interrupt must not bring them
    /// back; if they keep them, the restored command line must not drop them.
    #[test]
    fn an_interrupted_skill_command_respects_the_composer_images() {
        let image = ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "AA==".into(),
        };
        for clear in [false, true] {
            let mut app = App::new(format!("restore-images-{clear}"));
            type_str(&mut app, "/review ");
            app.composer.attach_image(image.clone());
            assert!(matches!(
                app.on_key(80, key(KeyCode::Enter)),
                Command::Slash(_)
            ));
            assert_eq!(app.composer.image_sources().len(), 1);
            if clear {
                app.composer.clear();
            }
            app.apply(AgentEvent::InputReturned {
                text: "/review".into(),
                images: Vec::new(),
            });
            assert!(
                app.composer.text().trim().starts_with("/review"),
                "clear={clear}: {}",
                app.composer.text()
            );
            assert_eq!(
                app.composer.image_sources().len(),
                usize::from(!clear),
                "clear={clear}"
            );
        }
    }

    #[test]
    fn an_interrupted_skill_command_does_not_replace_a_new_paste() {
        let mut app = App::new("keep-new-paste".into());
        type_str(&mut app, "/review");
        assert!(matches!(app.submit_draft(), Command::Slash(_)));
        app.composer
            .paste(&"a line in the next draft\n".repeat(100));
        let new_draft = app.composer.text().to_owned();
        assert!(new_draft.starts_with("[Pasted #"));
        app.apply(AgentEvent::InputReturned {
            text: "/review".into(),
            images: Vec::new(),
        });
        assert_eq!(app.composer.text(), new_draft);
    }

    #[test]
    fn an_interrupted_skill_command_keeps_image_numbers_and_pending_reads() {
        let mut app = App::new("keep-pending-image".into());
        let image = ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "AA==".into(),
        };
        type_str(&mut app, "/review");
        app.composer.attach_image(image.clone());
        app.composer.backspace();
        app.composer.attach_image(image.clone());
        assert!(matches!(app.submit_draft(), Command::Slash(_)));
        let token = app.composer.reserve_image();
        app.apply(AgentEvent::InputReturned {
            text: "/review".into(),
            images: Vec::new(),
        });
        assert!(app.composer.resolve_image(token, image.clone()));
        assert_eq!(app.composer.image_sources(), vec![image.clone(), image]);
        assert_eq!(app.composer.text(), "/review [Image #2][Image #3]");
    }

    /// A known command typed while a turn runs cannot run (it owns session
    /// state) and must not reach the model as text either — the draft stays put
    /// and the hint row above the composer says when it will go.
    #[test]
    fn a_known_command_typed_mid_turn_waits_in_the_composer() {
        let mut app = app_with_commands();
        app.running = true;

        type_str(&mut app, "/compact");
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(app.composer.text(), "/compact", "the draft is untouched");
        assert!(app.cells.is_empty(), "nothing was sent or echoed");
        assert_eq!(app.held_command(), Some("compact"));

        // A skill name is the same story: it is in the catalog, so it waits.
        let mut app = app_with_commands().with_commands(vec![menu::CommandInfo {
            name: "review".into(),
            description: "review a diff".into(),
        }]);
        app.running = true;
        type_str(&mut app, "/review this diff");
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(app.composer.text(), "/review this diff");

        // Editing away the leading `/` takes the hint with it: the row is
        // derived from the composer, so there is nothing to disarm.
        app.on_key(80, key(KeyCode::Home));
        app.on_key(80, key(KeyCode::Delete));
        assert_eq!(app.composer.text(), "review this diff");
        assert_eq!(app.held_command(), None);

        // An unknown `/word` is not a command — `commands::run` would answer it
        // with a listing — so it steers like any other text.
        let mut app = app_with_commands();
        app.running = true;
        type_str(&mut app, "/usr/bin 这个路径不对");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Steer("/usr/bin 这个路径不对".into())
        );

        // A path-shaped line is a message at any time: the command name is one
        // word without `/`, so `/usr/bin is wrong` never reaches the command
        // layer even when idle.
        let mut app = app_with_commands();
        type_str(&mut app, "/usr/bin 这个路径不对");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit("/usr/bin 这个路径不对".into())
        );

        // A loaded skill name that contains `/` outranks the path rule: the
        // catalog is what `commands::run` can actually resolve.
        let mut app = app_with_commands().with_commands(vec![menu::CommandInfo {
            name: "team/review".into(),
            description: "review a team diff".into(),
        }]);
        type_str(&mut app, "/team/review this diff");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Slash("/team/review this diff".into())
        );

        // Idle, a one-word name is a real command (routing does not consult the
        // catalog — an unknown name is answered by `commands::run`).
        let mut app = App::new("s".into());
        type_str(&mut app, "/compact");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Slash("/compact".into())
        );
    }

    /// A slash command goes out expanded: `/name <pasted block>` has to deliver
    /// the block's content to the skill / summarizer, not its `[Pasted #N: …]`
    /// label. The echo stays the compact display text — it is an acknowledgement,
    /// and a large paste does not belong in scrollback.
    #[test]
    fn slash_command_sends_the_expanded_paste_not_its_placeholder() {
        let pasted = "focus on the parser\n".repeat(20);
        let mut app = App::new("s".into());
        type_str(&mut app, "/compact ");
        app.paste_text(&pasted);
        let display = app.composer.text().to_string();
        assert!(
            display.contains("[Pasted #1:"),
            "the composer still shows the compact label: {display:?}"
        );

        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Slash(format!("/compact {pasted}").trim().to_string())
        );
        assert_eq!(app.cells, vec![Cell::User(display.trim().to_string())]);

        // A skill takes its arguments the same way; the trailing whitespace of the
        // display text is trimmed off both the command and the echo.
        let mut app = App::new("s".into());
        type_str(&mut app, "/name ");
        app.paste_text(&pasted);
        let display = app.composer.text().to_string();
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Slash(format!("/name {pasted}").trim().to_string())
        );
        assert_eq!(app.cells, vec![Cell::User(display.trim().to_string())]);
    }

    /// A command's System output renders as its own cell.
    #[test]
    fn system_output_is_its_own_cell() {
        let mut app = App::new("s".into());
        app.cells.push(Cell::User("earlier".into()));
        app.apply(AgentEvent::System(
            "model: x\ncontext: ~0 / 100 tokens (0%)".into(),
        ));
        assert_eq!(
            app.cells.last(),
            Some(&Cell::System(
                "model: x\ncontext: ~0 / 100 tokens (0%)".into()
            ))
        );
    }

    fn route(revision: u64) -> kloop_protocol::ActiveProviderRoute {
        kloop_protocol::ActiveProviderRoute {
            revision,
            provider_id: "mock".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            model: "mock-model".into(),
            continuity: kloop_protocol::ReasoningContinuity::Preserved,
            effort: None,
        }
    }

    pub(crate) fn switch(session_id: &str, report: &[&str]) -> crate::events::SessionSwitch {
        crate::events::SessionSwitch {
            session_id: session_id.into(),
            route: route(3),
            context_window: Some(200_000),
            mode: Mode::Bypass,
            cwd: "~/repo".into(),
            branch: Some("main".into()),
            todos: TodoSnapshot {
                revision: 0,
                todos: Vec::new(),
            },
            report: report.iter().map(|line| (*line).to_string()).collect(),
        }
    }

    /// `/clear` leaves nothing of the old session on screen: the transcript is
    /// the new session's banner and one line saying what happened, and every
    /// mirror (id, mode, cwd, todo list, gauge) is the new session's.
    #[test]
    fn cleared_starts_the_transcript_over_on_the_new_session() {
        let mut app = App::new("old".into()).with_context(Some(1_000_000), 50_000);
        app.cells.push(Cell::User("earlier".into()));
        app.tool_cells.insert("t1".into(), 0);
        app.background_rows.live.insert("agent-8".into(), 0);
        app.background_rows.frozen.insert("program-8".into());
        app.todos = Some(todo_snapshot(4, "From the old session"));
        app.show_todos = false;
        app.mode = Mode::Plan;
        app.cwd = "~/repo/.kloop/worktrees/wt".into();
        app.context_used = 50_000;
        // Text typed while the `/clear` command runs is steering into the old
        // session's inbox; the new session never drains it.
        app.pending_steers.push_back("queued while clearing".into());
        // A prompt raised by the old session's background work.
        let (reply, answer) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "run a stale command?".into(),
                ..Default::default()
            },
            reply,
        });

        app.apply(AgentEvent::Cleared {
            session: switch("new", &["stopped 1 background task(s)"]),
            version: "v0.1.0 (abc1234)".into(),
        });

        assert_eq!(app.session_id, "new");
        assert_eq!(app.context_window, Some(200_000));
        assert_eq!(
            app.cells,
            vec![
                Cell::SessionHeader {
                    version: "v0.1.0 (abc1234)".into(),
                    model: "mock-model".into(),
                    cwd: "~/repo".into(),
                    branch: Some("main".into()),
                    mode: Mode::Bypass.label().to_string(),
                },
                Cell::System(
                    "conversation cleared — new session new\nstopped 1 background task(s)".into()
                ),
                Cell::System(
                    "1 queued message(s) were not sent — the session changed:\n  ↳ queued while clearing"
                        .into()
                ),
            ]
        );
        assert!(app.pending_steers.is_empty());
        assert!(app.tool_cells.is_empty());
        assert!(app.background_rows.live.is_empty());
        assert!(app.background_rows.frozen.is_empty());
        assert!(app.interactions.is_empty());
        assert!(
            answer.blocking_recv().is_err(),
            "the stale prompt is dropped"
        );
        assert_eq!(app.mode, Mode::Bypass);
        assert_eq!(app.cwd, "~/repo");
        assert_eq!(app.context_used, 0);
        assert_eq!(app.selected_route, Some(route(3)));
        // The new registry starts at revision 0, below the old list's 4: it
        // must replace it anyway, and later revisions of it must land too.
        assert_eq!(
            app.todos,
            Some(TodoSnapshot {
                revision: 0,
                todos: Vec::new(),
            })
        );
        app.apply(AgentEvent::Core(Event::TodoUpdated(todo_snapshot(
            1, "New list",
        ))));
        assert_eq!(app.todos, Some(todo_snapshot(1, "New list")));
        // Ctrl+T is a display preference, not session state.
        assert!(!app.show_todos);
    }

    fn descriptor(
        id: &str,
        models: &[&str],
        default_effort: Option<kloop_protocol::ReasoningEffort>,
    ) -> kloop_protocol::ProviderDescriptor {
        kloop_protocol::ProviderDescriptor {
            id: id.into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            default_model: models[0].into(),
            models: models.iter().map(|model| (*model).to_string()).collect(),
            availability: kloop_protocol::ProviderAvailabilityCode::Ready,
            default_effort,
        }
    }

    fn active(provider_id: &str, model: &str) -> kloop_protocol::ActiveProviderRoute {
        kloop_protocol::ActiveProviderRoute {
            revision: 2,
            provider_id: provider_id.into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            model: model.into(),
            continuity: kloop_protocol::ReasoningContinuity::Preserved,
            effort: None,
        }
    }

    fn open_picker(
        stage: RoutePickerStage,
        providers: Vec<kloop_protocol::ProviderDescriptor>,
        active: kloop_protocol::ActiveProviderRoute,
    ) -> AgentEvent {
        AgentEvent::ProviderPicker(kloop_core::provider_route::RoutePicker {
            stage,
            providers,
            declared_efforts: std::collections::BTreeMap::new(),
            active,
        })
    }

    /// The `/provider` entry point walks all three stages and leaves exactly one
    /// command behind — two would put two revisions on the route timeline for
    /// one decision.
    #[test]
    fn provider_picker_walks_provider_then_model_then_effort_into_one_command() {
        let mut app = App::new("s".into());
        app.apply(open_picker(
            RoutePickerStage::Provider,
            vec![descriptor("a", &["a1", "a2"], None)],
            active("a", "a1"),
        ));
        assert!(app.provider_picker.is_some());
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(app.on_key(80, key(KeyCode::Down)), Command::None);
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(
            app.provider_picker.as_ref().unwrap().stage,
            RoutePickerStage::Effort
        );
        // Row 4 of `unset, none, low, medium, high, xhigh, max` is `medium`.
        assert_eq!(
            app.on_key(80, key(KeyCode::Char('4'))),
            Command::Slash("/provider a a2 medium".into())
        );
        assert!(app.provider_picker.is_none());

        app.apply(AgentEvent::ProviderChanged {
            route: active("a", "a2"),
            context_window: None,
        });
        assert_eq!(
            app.selected_route
                .as_ref()
                .map(|route| route.model.as_str()),
            Some("a2")
        );
    }

    /// Esc walks back one stage at a time and closes at the stage the command
    /// opened — never below it.
    #[test]
    fn provider_picker_esc_backs_out_one_stage_and_closes_at_the_entry_stage() {
        let providers = vec![descriptor("a", &["a1", "a2"], None)];
        let mut app = App::new("s".into());
        app.apply(open_picker(
            RoutePickerStage::Provider,
            providers.clone(),
            active("a", "a1"),
        ));
        app.on_key(80, key(KeyCode::Enter));
        app.on_key(80, key(KeyCode::Enter));
        assert_eq!(
            app.provider_picker.as_ref().unwrap().stage,
            RoutePickerStage::Effort
        );
        app.on_key(80, key(KeyCode::Esc));
        assert_eq!(
            app.provider_picker.as_ref().unwrap().stage,
            RoutePickerStage::Model
        );
        app.on_key(80, key(KeyCode::Esc));
        assert_eq!(
            app.provider_picker.as_ref().unwrap().stage,
            RoutePickerStage::Provider
        );
        app.on_key(80, key(KeyCode::Esc));
        assert!(app.provider_picker.is_none());

        // `/model` never offered a provider list, so Esc on its first screen
        // closes instead of descending into one.
        app.apply(open_picker(
            RoutePickerStage::Model,
            providers.clone(),
            active("a", "a1"),
        ));
        assert_eq!(
            app.provider_picker.as_ref().unwrap().stage,
            RoutePickerStage::Model
        );
        app.on_key(80, key(KeyCode::Esc));
        assert!(app.provider_picker.is_none());

        // Same for `/effort`, one stage further in.
        app.apply(open_picker(
            RoutePickerStage::Effort,
            providers,
            active("a", "a2"),
        ));
        let picker = app.provider_picker.as_ref().unwrap();
        assert_eq!(picker.stage, RoutePickerStage::Effort);
        assert_eq!(picker.model(), "a2");
        app.on_key(80, key(KeyCode::Esc));
        assert!(app.provider_picker.is_none());
    }

    /// The effort stage lists `unset` plus exactly what the model declared, and
    /// everything when it declared nothing. `none` gets no exemption from the
    /// declaration — it is an ordinary wire value a model can refuse — while
    /// `unset` is on every list, because it sends no field for a list to gate.
    #[test]
    fn effort_stage_lists_unset_plus_what_the_model_declared() {
        use kloop_protocol::ReasoningEffort;

        let list = |declared: Vec<(&str, Vec<ReasoningEffort>)>, model: &str| {
            let mut app = App::new("s".into());
            app.apply(AgentEvent::ProviderPicker(
                kloop_core::provider_route::RoutePicker {
                    stage: RoutePickerStage::Effort,
                    providers: vec![descriptor("a", &["a1", "a2"], None)],
                    declared_efforts: declared
                        .into_iter()
                        .map(|(model, levels)| (model.to_string(), levels))
                        .collect(),
                    active: active("a", model),
                },
            ));
            app.provider_picker.as_ref().unwrap().efforts()
        };

        assert_eq!(
            list(
                vec![("a1", vec![ReasoningEffort::Low, ReasoningEffort::High])],
                "a1"
            ),
            vec![
                None,
                Some(ReasoningEffort::Low),
                Some(ReasoningEffort::High)
            ]
        );
        // Declared without `none`: it is out, like any other unlisted level.
        assert_eq!(
            list(vec![("a1", vec![ReasoningEffort::Max])], "a1"),
            vec![None, Some(ReasoningEffort::Max)]
        );
        // Declared nothing: no limit, so all six plus `unset`.
        assert_eq!(
            list(vec![("a1", vec![ReasoningEffort::Low])], "a2"),
            vec![
                None,
                Some(ReasoningEffort::None),
                Some(ReasoningEffort::Low),
                Some(ReasoningEffort::Medium),
                Some(ReasoningEffort::High),
                Some(ReasoningEffort::XHigh),
                Some(ReasoningEffort::Max),
            ]
        );
    }

    /// Every cursor opens on what the session uses now: the current effort, or
    /// the provider's configured one when this model does not declare it, or
    /// `unset` — which no declaration can exclude.
    #[test]
    fn effort_cursor_opens_on_the_current_level_then_the_providers_default() {
        use kloop_protocol::ReasoningEffort;

        let cursor = |current: Option<ReasoningEffort>, default_effort: Option<ReasoningEffort>| {
            let mut app = App::new("s".into());
            app.apply(AgentEvent::ProviderPicker(
                kloop_core::provider_route::RoutePicker {
                    stage: RoutePickerStage::Effort,
                    providers: vec![descriptor("a", &["a1"], default_effort)],
                    declared_efforts: std::collections::BTreeMap::from([(
                        "a1".to_string(),
                        vec![ReasoningEffort::Low, ReasoningEffort::High],
                    )]),
                    active: kloop_protocol::ActiveProviderRoute {
                        effort: current,
                        ..active("a", "a1")
                    },
                },
            ));
            app.provider_picker.as_ref().unwrap().effort_cursor
        };

        assert_eq!(cursor(Some(ReasoningEffort::High), None), 2);
        assert_eq!(cursor(None, Some(ReasoningEffort::Low)), 0);
        // `max` is not on this model's list, so the provider's own value stands.
        assert_eq!(
            cursor(Some(ReasoningEffort::Max), Some(ReasoningEffort::Low)),
            1
        );
        // Neither is listed: `unset`, row 0.
        assert_eq!(
            cursor(Some(ReasoningEffort::Max), Some(ReasoningEffort::Max)),
            0
        );
    }

    /// j/k move like ↑↓, and a `/provider` walk that never touches the model
    /// list lands on the model this session last used on that provider.
    #[test]
    fn provider_picker_remembers_successful_model_selection() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ProviderChanged {
            route: active("a", "a2"),
            context_window: None,
        });
        app.apply(open_picker(
            RoutePickerStage::Provider,
            vec![
                descriptor("a", &["a1", "a2"], None),
                descriptor("b", &["b1"], None),
            ],
            active("a", "a2"),
        ));

        // The provider cursor opens on the active provider, and j/k move it.
        assert_eq!(app.provider_picker.as_ref().unwrap().provider_cursor, 0);
        assert_eq!(app.on_key(80, key(KeyCode::Char('j'))), Command::None);
        assert_eq!(app.provider_picker.as_ref().unwrap().provider_cursor, 1);
        assert_eq!(app.on_key(80, key(KeyCode::Char('k'))), Command::None);
        assert_eq!(app.provider_picker.as_ref().unwrap().provider_cursor, 0);

        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        let picker = app.provider_picker.as_ref().unwrap();
        assert_eq!(picker.stage, RoutePickerStage::Model);
        assert_eq!(picker.model_cursor, 1);
    }

    /// A row number out of range is inert; one in range is "move there, then
    /// Enter", which at the model stage means advancing to the effort list.
    #[test]
    fn provider_picker_row_numbers_pick_within_the_current_stage() {
        let mut app = App::new("s".into());
        app.apply(open_picker(
            RoutePickerStage::Model,
            vec![descriptor("a", &["a1", "a2"], None)],
            active("a", "a1"),
        ));
        assert_eq!(app.on_key(80, key(KeyCode::Char('3'))), Command::None);
        let picker = app.provider_picker.as_ref().unwrap();
        assert_eq!(
            picker.stage,
            RoutePickerStage::Model,
            "row 3 does not exist"
        );
        assert_eq!(picker.model_cursor, 0);

        assert_eq!(app.on_key(80, key(KeyCode::Char('2'))), Command::None);
        let picker = app.provider_picker.as_ref().unwrap();
        assert_eq!(picker.stage, RoutePickerStage::Effort);
        assert_eq!(picker.model(), "a2");
    }

    #[test]
    fn selected_route_changes_while_running_without_rewriting_frozen_route() {
        let old = kloop_protocol::ActiveProviderRoute {
            revision: 1,
            provider_id: "old".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            model: "old-model".into(),
            continuity: kloop_protocol::ReasoningContinuity::Preserved,
            effort: None,
        };
        let new = kloop_protocol::ActiveProviderRoute {
            revision: 2,
            provider_id: "new".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            model: "new-model".into(),
            continuity: kloop_protocol::ReasoningContinuity::Preserved,
            effort: None,
        };
        let mut app = App::new("s".into()).with_route(old.clone());
        app.running = true;
        app.freeze_selected_route();
        app.apply(AgentEvent::ProviderChanged {
            route: new.clone(),
            context_window: None,
        });

        assert_eq!(app.selected_route, Some(new));
        assert_eq!(app.frozen_route, Some(old.clone()));
        assert_eq!(app.display_route(), Some(&old));

        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(app.frozen_route, None);
        assert_eq!(app.display_route(), app.selected_route.as_ref());
    }

    #[test]
    fn frozen_route_event_beats_late_selected_route_change_until_terminal() {
        let old = kloop_protocol::ActiveProviderRoute {
            revision: 3,
            provider_id: "a".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            model: "a1".into(),
            continuity: kloop_protocol::ReasoningContinuity::Preserved,
            effort: None,
        };
        let new = kloop_protocol::ActiveProviderRoute {
            revision: 4,
            provider_id: "b".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            model: "b1".into(),
            continuity: kloop_protocol::ReasoningContinuity::Preserved,
            effort: None,
        };
        let mut app = App::new("s".into()).with_route(old.clone());
        app.running = true;
        app.apply(AgentEvent::RouteFrozen {
            route: old.clone(),
            context_window: Some(1_000_000),
        });
        app.apply(AgentEvent::ProviderChanged {
            route: new.clone(),
            context_window: Some(258_400),
        });
        app.apply(usage(123));

        assert_eq!(app.selected_route, Some(new));
        assert_eq!(app.frozen_route, Some(old.clone()));
        assert_eq!(app.display_route(), Some(&old));
        assert_eq!(app.context_used, 123);
        assert_eq!(app.display_context_window(), Some(1_000_000));

        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(app.display_context_window(), Some(258_400));
    }

    #[test]
    fn stale_provider_change_cannot_replace_the_context_window() {
        let mut app = App::new("s".into())
            .with_context(Some(1_000_000), 222_648)
            .with_route(route(1));
        app.apply(AgentEvent::ProviderChanged {
            route: route(3),
            context_window: Some(258_400),
        });
        app.apply(AgentEvent::ProviderChanged {
            route: route(2),
            context_window: None,
        });

        assert_eq!(
            (
                app.selected_route.as_ref(),
                app.display_context_window(),
                app.context_used,
            ),
            (Some(&route(3)), Some(258_400), 222_648),
        );
    }
    fn fp(seq: u64, preview: &str) -> ForkPoint {
        ForkPoint {
            seq,
            preview: preview.into(),
        }
    }

    /// Ctrl+R asks for rewind targets only when idle; a running turn owns
    /// History, so it is ignored mid-turn.
    #[test]
    fn ctrl_r_requests_fork_points_only_when_idle() {
        let mut app = App::new("s".into());
        assert_eq!(app.on_key(80, ctrl('r')), Command::RequestForkPoints);
        app.running = true;
        assert_eq!(app.on_key(80, ctrl('r')), Command::None);
    }

    /// The picker opens on ForkPoints with the cursor on the newest turn; ↑
    /// moves it, other keys are swallowed (not typed into the input), and Enter
    /// forks at the selected seq and closes the picker.
    #[test]
    fn fork_picker_navigates_and_selects() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![fp(4, "two"), fp(6, "three")]));
        assert_eq!(app.fork_picker.as_ref().unwrap().cursor, 1, "starts newest");

        // A stray character is captured by the picker, not inserted as input.
        app.on_key(80, key(KeyCode::Char('x')));
        assert_eq!(app.composer.text(), "");

        app.on_key(80, key(KeyCode::Up));
        assert_eq!(app.fork_picker.as_ref().unwrap().cursor, 0);
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Fork {
                seq: 4,
                abandoned: AbandonedBranch::Drop,
            }
        );
        assert!(app.fork_picker.is_none(), "selecting closes the picker");
        assert!(!app.running, "a plain rewind is not a wait");
    }

    /// `s` rewinds with a summary: a full request before anything changes, so
    /// the app is busy and says what it is waiting on.
    #[test]
    fn fork_picker_s_summarizes_before_rewinding() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![fp(4, "two"), fp(6, "three")]));
        assert_eq!(
            app.on_key(80, key(KeyCode::Char('s'))),
            Command::Fork {
                seq: 6,
                abandoned: AbandonedBranch::Summarize,
            }
        );
        assert!(app.fork_picker.is_none());
        assert!(app.running);
        assert_eq!(
            app.cells,
            [Cell::Note(
                "summarizing the turns being rewound away — Esc cancels the rewind".into()
            )]
        );
    }

    /// While the summary runs, Enter keeps the draft: a steer would land in
    /// the session being left. Esc on an empty composer cancels, and once the
    /// wait ends the draft goes to the branch like any other turn.
    #[test]
    fn a_summarizing_rewind_holds_the_draft() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![fp(4, "two")]));
        app.on_key(80, key(KeyCode::Char('s')));
        type_str(&mut app, "try it another way");
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(app.composer.text(), "try it another way");

        let mut idle = App::new("s".into());
        idle.apply(AgentEvent::ForkPoints(vec![fp(4, "two")]));
        idle.on_key(80, key(KeyCode::Char('s')));
        assert_eq!(idle.on_key(80, key(KeyCode::Esc)), Command::Interrupt);

        app.apply(AgentEvent::Core(Event::TurnEnded(EndReason::Completed)));
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit("try it another way".into())
        );
    }

    /// The panel prints row numbers, so the numbers pick — here and in every
    /// other list. A number with no row is inert.
    #[test]
    fn fork_picker_rows_answer_to_their_numbers() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![fp(4, "two"), fp(6, "three")]));
        app.on_key(80, key(KeyCode::Char('9')));
        assert!(app.fork_picker.is_some(), "no ninth row to pick");
        assert_eq!(
            app.on_key(80, key(KeyCode::Char('1'))),
            Command::Fork {
                seq: 4,
                abandoned: AbandonedBranch::Drop,
            }
        );
        assert!(app.fork_picker.is_none());
    }

    /// Esc backs out of the picker without forking.
    #[test]
    fn fork_picker_esc_cancels() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![fp(4, "two")]));
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert!(app.fork_picker.is_none());
    }

    /// Nothing to rewind to surfaces as a System note, not an empty picker.
    #[test]
    fn empty_fork_points_note_instead_of_picker() {
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![]));
        assert!(app.fork_picker.is_none());
        assert_eq!(
            app.cells.last(),
            Some(&Cell::System("nothing to rewind to yet".into()))
        );
    }

    /// A completed rewind rebuilds the transcript from the fork's history and
    /// mirrors the new session it runs in.
    #[test]
    fn forked_rebuilds_transcript_and_adopts_the_new_session() {
        let mut app = App::new("old".into());
        app.cells.push(Cell::User("stale".into()));
        app.background_rows.live.insert("agent-old".into(), 0);
        app.background_rows.frozen.insert("program-old".into());
        app.todos = Some(todo_snapshot(7, "Old registry"));
        app.show_todos = false;
        // A queue can still be waiting when a rewind starts; the rewind itself
        // refuses new input, but the old session's queue must not vanish.
        app.pending_steers.push_back("lost with the rewind".into());
        app.apply(AgentEvent::Forked {
            session: switch("new", &["stopped 2 background task(s)"]),
            messages: vec![
                Message::user_text("one"),
                Message::assistant(vec![ContentBlock::Text {
                    text: "done".into(),
                }]),
            ],
        });
        assert_eq!(app.session_id, "new");
        assert_eq!(
            app.cells,
            vec![
                Cell::User("one".into()),
                Cell::Assistant("done".into()),
                Cell::Note("rewound — 2 message(s) kept".into()),
                Cell::System("stopped 2 background task(s)".into()),
                Cell::System(
                    "1 queued message(s) were not sent — the session changed:\n  ↳ lost with the rewind"
                        .into()
                ),
            ]
        );
        assert!(app.pending_steers.is_empty());
        assert!(app.fork_picker.is_none());
        assert!(app.background_rows.live.is_empty());
        assert!(app.background_rows.frozen.is_empty());
        assert_eq!(app.mode, Mode::Bypass);
        assert_eq!(app.todos.as_ref().unwrap().revision, 0);
        assert!(!app.show_todos);
    }

    /// The branch summary shows as what it is, and is not counted as kept.
    #[test]
    fn forked_with_a_summary_shows_it_and_counts_what_was_kept() {
        let mut app = App::new("old".into());
        app.apply(AgentEvent::Forked {
            session: switch("new", &[]),
            messages: vec![
                Message::user_text("one"),
                Message::assistant(vec![ContentBlock::Text {
                    text: "done".into(),
                }]),
                Message::injected(Injected::BranchSummary, "what was learned"),
            ],
        });
        assert_eq!(
            app.cells,
            vec![
                Cell::User("one".into()),
                Cell::Assistant("done".into()),
                Cell::Note("what the rewound-away turns learned".into()),
                Cell::Note("rewound — 2 message(s) kept".into()),
            ]
        );
    }

    #[test]
    fn empty_input_never_submits() {
        let mut app = App::new("s".into());
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        type_str(&mut app, "   ");
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert!(!app.running);
        assert!(app.cells.is_empty());
    }

    /// Ctrl+C is a two-tap quit (CC parity): the first press arms a hint and
    /// leaves the input alone, the second quits, any other key disarms. It no
    /// longer interrupts or clears the input — Esc does both.
    #[test]
    fn ctrl_c_two_tap_quits() {
        let mut app = App::new("s".into());
        type_str(&mut app, "draft");
        // First Ctrl+C arms (no quit, input untouched).
        assert_eq!(app.on_key(80, ctrl('c')), Command::None);
        assert!(app.ctrl_c_exit_armed);
        assert_eq!(app.composer.text(), "draft");
        // Second Ctrl+C quits.
        assert_eq!(app.on_key(80, ctrl('c')), Command::Quit);

        // Any other key between the taps disarms it.
        app.on_key(80, ctrl('c'));
        app.on_key(80, key(KeyCode::Char('x')));
        assert!(!app.ctrl_c_exit_armed, "a non-Ctrl+C key disarms");
        assert_eq!(
            app.on_key(80, ctrl('c')),
            Command::None,
            "back to the first tap"
        );

        // Works while running too (quit aborts the turn).
        app.on_key(80, key(KeyCode::Char('y'))); // disarm
        app.running = true;
        assert_eq!(app.on_key(80, ctrl('c')), Command::None);
        assert_eq!(app.on_key(80, ctrl('c')), Command::Quit);
        // Ctrl+D is disabled — the only quit path is the two-tap Ctrl+C.
        assert_eq!(app.on_key(80, ctrl('d')), Command::None);
    }

    /// Ctrl+V and Alt+V request an OS-clipboard image paste (the loop performs
    /// the read); the reserved terminal Cmd+V is unaffected.
    #[test]
    fn ctrl_or_alt_v_requests_clipboard_image() {
        let mut app = App::new("s".into());
        assert_eq!(app.on_key(80, ctrl('v')), Command::PasteClipboardImage);
        let alt_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
        assert_eq!(app.on_key(80, alt_v), Command::PasteClipboardImage);
        // A plain 'v' just types.
        app.on_key(80, key(KeyCode::Char('v')));
        assert_eq!(app.composer.text(), "v");
    }

    /// Alt (or Ctrl+Alt, AltGr on Windows) + an unbound letter types nothing:
    /// terminals that treat Option as Meta send such chords for word motion.
    #[test]
    fn alt_letter_does_not_type_the_letter() {
        let mut app = App::new("s".into());
        type_str(&mut app, "hello");
        assert_eq!(app.on_key(80, alt('q')), Command::None);
        let ctrl_alt_q = KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(app.on_key(80, ctrl_alt_q), Command::None);
        assert_eq!(app.composer.text(), "hello");
        assert_eq!(app.composer.cursor().get(), 5);
        app.on_key(80, key(KeyCode::Char('b')));
        assert_eq!(app.composer.text(), "hellob");
    }

    /// Esc is a two-tap clear while the composer holds anything (CC parity: the
    /// first press arms a hint, the second clears, any other key disarms), and a
    /// one-tap interrupt once it is empty — there is nothing left to confirm.
    #[test]
    fn esc_is_a_two_tap_clear_then_a_one_tap_interrupt() {
        let mut app = App::new("s".into());
        type_str(&mut app, "draft");
        // Idle with a draft: the first Esc only arms.
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert!(app.esc_clear_armed);
        assert_eq!(app.composer.text(), "draft", "still there after one tap");
        // Any other key disarms, so the next Esc is a first tap again.
        app.on_key(80, key(KeyCode::Char('x')));
        assert!(!app.esc_clear_armed, "a non-Esc key disarms");
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert_eq!(app.composer.text(), "draftx");
        // Second tap clears.
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert_eq!(app.composer.text(), "");
        assert!(!app.esc_clear_armed, "clearing disarms");

        // Empty composer: Esc interrupts on the first press, no hint in between.
        app.running = true;
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::Interrupt);
        // A draft over a running turn is still the composer's two taps; only
        // then does Esc reach the turn.
        type_str(&mut app, "next turn's message");
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert_eq!(app.composer.text(), "");
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::Interrupt);

        // An attached image is a draft too, so it is what the two taps drop.
        app.attach_image(png("one"));
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert!(app.composer.is_blank());
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::Interrupt);
    }

    /// The two arms are independent but both disarm on any key, so they can
    /// never be lit at once and neither swallows the other's first tap.
    #[test]
    fn the_esc_and_ctrl_c_arms_disarm_each_other() {
        let mut app = App::new("s".into());
        type_str(&mut app, "draft");
        app.on_key(80, key(KeyCode::Esc));
        assert!(app.esc_clear_armed);
        // Ctrl+C disarms Esc and arms itself; the draft is untouched.
        assert_eq!(app.on_key(80, ctrl('c')), Command::None);
        assert!(!app.esc_clear_armed);
        assert!(app.ctrl_c_exit_armed);
        assert_eq!(app.composer.text(), "draft");
        // And back: Esc disarms Ctrl+C rather than quitting, and only arms.
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert!(!app.ctrl_c_exit_armed);
        assert!(app.esc_clear_armed);
        assert_eq!(app.composer.text(), "draft");
    }

    /// A large paste is a `[Pasted #1: …]` label while it sits in the composer,
    /// but the transcript echoes what was actually sent — the same text a
    /// resumed session replays from history.
    #[test]
    fn a_pasted_block_is_echoed_in_full_not_as_its_placeholder() {
        let pasted = "line\n".repeat(20);
        let mut app = App::new("s".into());
        type_str(&mut app, "look at ");
        app.paste_text(&pasted);
        assert!(
            app.composer.text().contains("[Pasted #1:"),
            "the composer still shows the compact label: {:?}",
            app.composer.text()
        );

        let expanded = format!("look at {pasted}");
        assert_eq!(app.submit_draft(), Command::Submit(expanded.clone()));
        assert_eq!(app.cells, vec![Cell::User(expanded.trim().to_string())]);

        // Steering echoes it in full too — once the delivery event lands.
        app.paste_text(&pasted);
        assert_eq!(app.submit_draft(), Command::Steer(pasted.clone()));
        assert_eq!(app.pending_steers.back(), Some(&pasted.trim().to_string()));
    }

    /// A plan cell is written when the prompt is queued and stamped when it is
    /// answered. Two plans can be waiting at once — prompts queue — and each
    /// answer belongs to the oldest one still unanswered, so the marks cannot
    /// land on the wrong draft.
    #[tokio::test]
    async fn plan_cells_are_posted_on_arrival_and_stamped_in_queue_order() {
        let mut app = App::new("s".into());
        app.running = true;
        let post = |app: &mut App, plan: &str| {
            let (reply, rx) = oneshot::channel();
            app.apply(AgentEvent::Confirm {
                req: ConfirmRequest {
                    description: "Exit plan mode and start on this plan?".into(),
                    approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                    preview: Some(ConfirmPreview::Plan(plan.into())),
                    ..Default::default()
                },
                reply,
            });
            rx
        };

        // Both plans are in the transcript before either has been answered.
        let first = post(&mut app, "first draft");
        let second = post(&mut app, "second draft");
        assert_eq!(
            app.cells,
            vec![
                Cell::Plan {
                    text: "first draft".into(),
                    status: PlanStatus::Pending,
                },
                Cell::Plan {
                    text: "second draft".into(),
                    status: PlanStatus::Pending,
                },
            ]
        );

        // Esc declines the front prompt, which is the first plan; Enter takes
        // the cursor's default (Yes) on the second.
        app.on_key(80, key(KeyCode::Esc));
        assert_eq!(first.await.unwrap(), Decision::Stop);
        app.on_key(80, key(KeyCode::Enter));
        assert_eq!(
            second.await.unwrap(),
            Decision::Allow(kloop_core::permissions::ApprovalScope::Once)
        );

        assert_eq!(
            app.cells,
            vec![
                Cell::Plan {
                    text: "first draft".into(),
                    status: PlanStatus::Declined,
                },
                Cell::Plan {
                    text: "second draft".into(),
                    status: PlanStatus::Approved,
                },
            ],
            "each answer stamped its own plan"
        );
    }

    /// The plan stands where its `exit_plan_mode` row stood. Left above it, the
    /// Running row would hold every commit until the answer, and would end as ✓
    /// on a decline — which is not a tool error (plan 214).
    #[tokio::test]
    async fn a_plan_takes_the_place_of_its_running_row() {
        let mut app = App::new("s".into());
        app.running = true;
        app.apply(tool_start("", "t1", "read_file", r#"{"path":"a.rs"}"#));
        app.apply(tool_end("", "t1", true, ""));
        app.apply(tool_start(
            "",
            "t2",
            "exit_plan_mode",
            r#"{"plan":"- step"}"#,
        ));
        let (reply, rx) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "Exit plan mode and start on this plan?".into(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                preview: Some(ConfirmPreview::Plan("- step".into())),
                ..Default::default()
            },
            reply,
        });
        let read = Cell::Tool {
            name: "read_file".into(),
            input: r#"{"path":"a.rs"}"#.into(),
            status: ToolStatus::Ok,
            output: None,
        };
        let plan = |status| Cell::Plan {
            text: "- step".into(),
            status,
        };
        assert_eq!(app.cells, vec![read.clone(), plan(PlanStatus::Pending)]);

        app.on_key(80, key(KeyCode::Esc));
        assert_eq!(rx.await.unwrap(), Decision::Stop);
        app.apply(tool_end(
            "",
            "t2",
            true,
            "The user did not approve the plan",
        ));
        assert_eq!(
            app.cells,
            vec![read, plan(PlanStatus::Declined)],
            "the call's late end has no row to mark"
        );
    }

    /// A turn that dies with a plan still on the table drops the prompt, which
    /// core reads as a denial. The transcript has to say the same thing — an
    /// unstamped plan reads as one still waiting on an answer.
    #[tokio::test]
    async fn a_turn_ending_declines_the_plan_it_left_unanswered() {
        let mut app = App::new("s".into());
        app.running = true;
        let (reply, rx) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "Exit plan mode and start on this plan?".into(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                preview: Some(ConfirmPreview::Plan("a draft".into())),
                ..Default::default()
            },
            reply,
        });
        app.apply(turn_ended(EndReason::Aborted));
        assert!(rx.await.is_err(), "the dropped sender is core's deny");
        assert_eq!(
            app.cells.first(),
            Some(&Cell::Plan {
                text: "a draft".into(),
                status: PlanStatus::Declined,
            })
        );
    }

    /// Ctrl+C is the same two-tap quit inside a popup as in the main input —
    /// intercepted before routing, so the popup is untouched by the first tap
    /// (its own dismissal is Esc). Ctrl+D is not bound in a popup either.
    #[tokio::test]
    async fn ctrl_c_two_tap_quits_from_popups() {
        // Confirm prompt up.
        let mut app = App::new("s".into());
        app.running = true;
        let (reply, _rx) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "bash: rm x".into(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                remember_rules: None,
                preview: None,
                ..Default::default()
            },
            reply,
        });
        assert_eq!(app.on_key(80, ctrl('c')), Command::None, "first tap arms");
        assert!(app.ctrl_c_exit_armed);
        assert!(
            !app.interactions.is_empty(),
            "the prompt is untouched by the tap"
        );
        assert_eq!(app.on_key(80, ctrl('c')), Command::Quit, "second tap quits");

        // Rewind picker up.
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![fp(4, "one")]));
        assert_eq!(app.on_key(80, ctrl('c')), Command::None, "first tap arms");
        assert!(
            app.fork_picker.is_some(),
            "the picker is untouched by the tap"
        );
        assert_eq!(app.on_key(80, ctrl('c')), Command::Quit, "second tap quits");

        // Ctrl+D is disabled in popups too (inert Ctrl combo).
        let mut app = App::new("s".into());
        app.apply(AgentEvent::ForkPoints(vec![fp(4, "one")]));
        assert_eq!(app.on_key(80, ctrl('d')), Command::None);
    }

    #[tokio::test]
    async fn confirm_prompt_captures_keys_and_replies() {
        let mut app = App::new("s".into());
        app.running = true;
        let (reply, mut rx) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "bash: git push".into(),
                approval_scopes: vec![
                    kloop_core::permissions::ApprovalScope::Once,
                    kloop_core::permissions::ApprovalScope::WorkspaceSession,
                    kloop_core::permissions::ApprovalScope::Project,
                ],
                remember_rules: Some(vec!["bash(git push *)".into()]),
                preview: None,
                ..Default::default()
            },
            reply,
        });

        // Normal typing is captured by the prompt, not the input line.
        app.on_key(80, key(KeyCode::Char('x')));
        assert_eq!(app.composer.text(), "");
        assert!(rx.try_recv().is_err());

        app.on_key(80, key(KeyCode::Char('a')));
        assert_eq!(
            rx.try_recv().unwrap(),
            Decision::Allow(kloop_core::permissions::ApprovalScope::WorkspaceSession)
        );
        assert!(app.interactions.is_empty());
    }

    /// Arrows walk the option rows; paging scrolls the body. Answering one
    /// prompt leaves the next queued one on its own default, unscrolled.
    #[tokio::test]
    async fn panel_keys_move_the_cursor_page_scrolls_and_both_reset_on_advance() {
        let mut app = App::new("s".into());
        let (r1, _rx1) = oneshot::channel();
        let (r2, _rx2) = oneshot::channel();
        let req = |d: &str| ConfirmRequest {
            description: d.into(),
            approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
            remember_rules: None,
            preview: None,
            ..Default::default()
        };
        app.apply(AgentEvent::Confirm {
            req: req("first"),
            reply: r1,
        });
        app.apply(AgentEvent::Confirm {
            req: req("second"),
            reply: r2,
        });

        // Arrows (and j/k) walk the option rows — Yes, then the deny row.
        app.on_key(80, key(KeyCode::Down));
        assert_eq!(front_confirm_cursor(&app), 1);
        app.on_key(80, key(KeyCode::Char('j')));
        assert_eq!(front_confirm_cursor(&app), 1, "the last row is the floor");
        app.on_key(80, key(KeyCode::Char('k')));
        assert_eq!(front_confirm_cursor(&app), 0);
        assert_eq!(app.panel_scroll, 0, "moving the cursor never scrolls");

        // Paging scrolls the body (a tall diff or plan) instead.
        app.on_key(80, key(KeyCode::PageDown));
        assert_eq!(app.panel_scroll, 10);
        app.on_key(80, key(KeyCode::PageUp));
        assert_eq!(app.panel_scroll, 0);
        // Below zero saturates rather than wrapping.
        app.on_key(80, key(KeyCode::PageUp));
        assert_eq!(app.panel_scroll, 0);
        // None of that reached the input line.
        assert_eq!(app.composer.text(), "");

        // Move and scroll, then answer: the queued prompt starts fresh.
        app.on_key(80, key(KeyCode::PageDown));
        app.on_key(80, key(KeyCode::Down));
        app.on_key(80, key(KeyCode::Char('y')));
        assert_eq!(front_confirm_description(&app), "second");
        assert_eq!(app.panel_scroll, 0, "the next prompt is unscrolled");
        assert_eq!(
            front_confirm_cursor(&app),
            0,
            "and opens on its own safe default"
        );
    }

    /// A paste reserves its `[Image #N]` when the key is pressed: the label
    /// joins the draft immediately, so typing before it moves it and two pastes
    /// keep the order they were asked in instead of the order their reads
    /// finished in.
    #[test]
    fn a_paste_reserves_its_place_and_keeps_paste_order() {
        let mut app = App::new("paste-reserve".into());
        app.composer.paste("hello world");
        // Cursor back between "hello" and " world".
        for _ in 0..6 {
            app.composer.left();
        }
        let first = app.reserve_image();
        let second = app.reserve_image();
        assert_eq!(app.composer.text(), "hello[Image #1][Image #2] world");

        // Typing before the labels carries them along.
        for _ in 0..20 {
            app.composer.left();
        }
        app.composer.insert_char('>');
        assert_eq!(app.composer.text(), ">hello[Image #1][Image #2] world");

        // Filling in reverse order keeps #1 before #2 (the label order is what
        // decides, not the order the reads finished in).
        assert!(app.resolve_image(second, png("two")));
        assert!(app.resolve_image(first, png("one")));
        let submitted = app.submit_draft();
        assert_eq!(app.take_submit_images(), vec![png("one"), png("two")]);
        assert!(matches!(submitted, Command::Submit(_)));
    }

    /// Recalling an earlier input is a different draft: a submit held for the
    /// one that was in front must not send the recalled text, and a paste still
    /// loading still belongs to the draft it was asked for.
    #[test]
    fn history_recall_is_a_new_draft_for_held_work() {
        let mut app = App::new("recall-generation".into());
        app.composer.paste("old");
        assert!(matches!(app.submit_draft(), Command::Submit(_)));
        app.composer.paste("hello");
        let generation = app.draft_generation();
        let token = app.reserve_image();
        assert_eq!(app.composer.text(), "hello[Image #1]");

        app.on_key(80, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.composer.text(), "old");
        assert!(
            app.draft_generation() > generation,
            "the recalled document is not the held draft"
        );
        // The image still lands in the draft it was pasted into...
        assert!(app.resolve_image(token, png("one")));
        app.on_key(80, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.composer.text(), "hello[Image #1]");
        // ...and the next submit carries it (a steer, while the first turn is
        // still marked running).
        assert!(matches!(
            app.submit_draft(),
            Command::Submit(_) | Command::Steer(_)
        ));
        assert_eq!(app.take_submit_images(), vec![png("one")]);
    }

    /// Filling a reservation moves no text and no cursor, so a completion menu
    /// opened while the bytes loaded stays open — and keeps owning Enter.
    #[test]
    fn filling_an_image_keeps_a_menu_opened_meanwhile() {
        let mut app = App::new("paste-menu".into());
        let token = app.reserve_image();
        // The trigger token has to start after whitespace, as a typed one does.
        app.composer.paste(" @mai");
        let target = app.detect_trigger().expect("@ token");
        let generation = app.popup_generation();
        app.set_file_results(target, vec!["main.rs".into()]);
        assert!(app.popup.is_some());

        assert!(app.resolve_image(token, png("one")));
        assert!(app.popup.is_some(), "the menu did not change with the fill");
        assert_eq!(app.popup_generation(), generation);
    }

    /// A label whose read produced no image is dropped, and the paste's text
    /// takes exactly that place rather than wherever the cursor is by then.
    #[test]
    fn a_failed_image_paste_leaves_its_text_in_place() {
        let mut app = App::new("paste-text".into());
        app.composer.paste("a  b");
        // Between the two spaces: left twice from the end.
        app.composer.left();
        app.composer.left();
        let token = app.reserve_image();
        assert_eq!(app.composer.text(), "a [Image #1] b");

        // The user keeps typing at the cursor (after the label) while the read
        // runs; the fallback takes the label's place, exactly where a
        // synchronous paste would have put it, and the later typing follows.
        app.composer.insert_char('x');
        let pasted = app.paste_text_at_reservation(token, "note");
        assert!(matches!(pasted.command, Command::None));
        assert_eq!(pasted.landing, ReservationPaste::Visible);
        assert_eq!(app.composer.text(), "a notex b");
        // The reservation is gone, so a late result cannot land anywhere.
        assert!(!app.abandon_image(token));
    }

    /// A submitted or cleared draft is a new draft: a paste still loading for the
    /// old one must be able to tell, or it would land in the next message.
    #[test]
    fn sending_or_clearing_the_draft_starts_a_new_generation() {
        let mut app = App::new("paste-generation".into());
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.on_key(80, key(KeyCode::Char('h')));
        app.on_key(80, key(KeyCode::Char('i')));
        let before = app.draft_generation();
        assert!(matches!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit(_)
        ));
        let after_send = app.draft_generation();
        assert!(after_send > before, "a sent draft is not the same draft");

        // Typing into the next draft keeps the generation...
        app.on_key(80, key(KeyCode::Char('x')));
        assert_eq!(app.draft_generation(), after_send);
        // ...and an empty-composer Esc is the interrupt/clear; the two-tap clear
        // that actually empties the draft moves on.
        app.on_key(80, key(KeyCode::Esc));
        app.on_key(80, key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "");
        assert!(
            app.draft_generation() > after_send,
            "a cleared draft is not the same draft"
        );
    }

    /// Esc on an open completion menu closes it and bumps the popup generation,
    /// which is what invalidates a file search still walking the tree (the token
    /// itself is untouched, so the target check alone would let it reopen).
    #[test]
    fn dismissing_the_menu_invalidates_a_search_in_flight() {
        let mut app = App::new("popup-generation".into());
        app.composer.paste("@mai");
        let target = app.detect_trigger().expect("an @ token is at the cursor");
        let generation = app.popup_generation();
        app.set_file_results(target.clone(), vec!["main.rs".into()]);
        assert!(app.popup.is_some());
        assert_eq!(
            app.popup_generation(),
            generation,
            "results opening the menu are not a dismissal"
        );

        app.on_key(80, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.popup.is_none());
        assert!(
            app.popup_generation() > generation,
            "closing the menu must invalidate its searches"
        );
        // The trigger is still there: only the generation stops a late result.
        assert_eq!(app.detect_trigger(), Some(target));
    }

    /// Every numbered list panel navigates through one helper, so the row
    /// arithmetic (clamping, 1-based numbers, page size) is stated once here.
    #[test]
    fn list_navigation_is_the_same_in_every_panel() {
        use KeyCode::Char;
        use KeyCode::Down;
        use KeyCode::Enter;
        use KeyCode::PageDown;
        use KeyCode::PageUp;
        use KeyCode::Up;

        assert_eq!(list_key(Up, 2, 5), Some(ListKey::Moved(1)));
        assert_eq!(list_key(Char('k'), 0, 5), Some(ListKey::Moved(0)));
        assert_eq!(list_key(Down, 1, 5), Some(ListKey::Moved(2)));
        assert_eq!(list_key(Char('j'), 4, 5), Some(ListKey::Moved(4)));
        assert_eq!(list_key(Down, 0, 0), Some(ListKey::Moved(0)));
        // Row numbers are the 1-based ones the panel prints.
        assert_eq!(list_key(Char('1'), 3, 5), Some(ListKey::Pick(0)));
        assert_eq!(list_key(Char('5'), 0, 5), Some(ListKey::Pick(4)));
        assert_eq!(list_key(Char('6'), 0, 5), None);
        assert_eq!(list_key(Char('0'), 0, 5), None);
        assert_eq!(list_key(PageDown, 0, 5), Some(ListKey::Page(1)));
        assert_eq!(list_key(PageUp, 0, 5), Some(ListKey::Page(-1)));
        assert_eq!(list_key(Enter, 0, 5), None);
    }

    /// The panel's row numbers, Enter on the cursor row, and Esc all answer;
    /// a number past the last row is inert rather than answering something else.
    #[tokio::test]
    async fn approval_answers_by_number_enter_and_esc() {
        let scopes = vec![
            kloop_core::permissions::ApprovalScope::Once,
            kloop_core::permissions::ApprovalScope::WorkspaceSession,
            kloop_core::permissions::ApprovalScope::Project,
        ];
        let confirm = |app: &mut App, scopes: &[kloop_core::permissions::ApprovalScope]| {
            let (reply, rx) = oneshot::channel();
            app.apply(AgentEvent::Confirm {
                req: ConfirmRequest {
                    description: "bash: git push".into(),
                    approval_scopes: scopes.to_vec(),
                    remember_rules: Some(vec!["bash(git push *)".into()]),
                    ..Default::default()
                },
                reply,
            });
            rx
        };

        // Four rows: three scopes, then deny. "3" is the project row.
        let mut app = App::new("s".into());
        let rx = confirm(&mut app, &scopes);
        app.on_key(80, key(KeyCode::Char('3')));
        assert_eq!(
            rx.await,
            Ok(Decision::Allow(
                kloop_core::permissions::ApprovalScope::Project
            ))
        );

        // Enter answers whatever the cursor is on.
        let rx = confirm(&mut app, &scopes);
        app.on_key(80, key(KeyCode::Down));
        app.on_key(80, key(KeyCode::Enter));
        assert_eq!(
            rx.await,
            Ok(Decision::Allow(
                kloop_core::permissions::ApprovalScope::WorkspaceSession
            ))
        );

        // Esc is the No row, wherever the cursor happens to be — and a No
        // stops the turn (plan 216).
        let rx = confirm(&mut app, &scopes);
        app.on_key(80, key(KeyCode::Down));
        app.on_key(80, key(KeyCode::Esc));
        assert_eq!(rx.await, Ok(Decision::Stop));

        // A number with no row is inert — the prompt is still waiting.
        let rx = confirm(&mut app, &[kloop_core::permissions::ApprovalScope::Once]);
        app.on_key(80, key(KeyCode::Char('9')));
        assert_eq!(front_confirm_description(&app), "bash: git push");
        app.on_key(80, key(KeyCode::Char('2')));
        assert_eq!(rx.await, Ok(Decision::Stop), "row 2 of two is No");
    }

    #[tokio::test]
    async fn queued_confirms_answer_in_order() {
        let mut app = App::new("s".into());
        let (r1, mut rx1) = oneshot::channel();
        let (r2, mut rx2) = oneshot::channel();
        let req = |d: &str| ConfirmRequest {
            description: d.into(),
            approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
            remember_rules: None,
            preview: None,
            ..Default::default()
        };
        app.apply(AgentEvent::Confirm {
            req: req("first"),
            reply: r1,
        });
        app.apply(AgentEvent::Confirm {
            req: req("second"),
            reply: r2,
        });

        app.on_key(80, key(KeyCode::Char('a')));
        assert!(rx1.try_recv().is_err());
        assert_eq!(front_confirm_description(&app), "first");
        app.on_key(80, key(KeyCode::Char('y')));
        assert_eq!(
            rx1.try_recv().unwrap(),
            Decision::Allow(kloop_core::permissions::ApprovalScope::Once)
        );
        assert_eq!(front_confirm_description(&app), "second");
        app.on_key(80, key(KeyCode::Char('n')));
        assert_eq!(rx2.try_recv().unwrap(), Decision::Stop);
    }

    /// A No stops the turn tree that asked (plan 216), and core withdraws that
    /// tree's other waiting approvals by dropping their receivers. The queue
    /// lets them go at the next event — here the withdrawn call's own
    /// completion — instead of putting a question to the user whose answer
    /// would go nowhere. One from elsewhere (a background agent) stays.
    #[tokio::test]
    async fn withdrawn_confirms_leave_the_queue() {
        let mut app = App::new("s".into());
        let req = |d: &str| ConfirmRequest {
            description: d.into(),
            approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
            ..Default::default()
        };
        let (r1, mut rx1) = oneshot::channel();
        let (r2, rx2) = oneshot::channel();
        let (r3, _rx3) = oneshot::channel();
        for (description, reply) in [("first", r1), ("sibling", r2), ("background", r3)] {
            app.apply(AgentEvent::Confirm {
                req: req(description),
                reply,
            });
        }

        app.on_key(80, key(KeyCode::Char('n')));
        assert_eq!(rx1.try_recv().unwrap(), Decision::Stop);
        assert_eq!(front_confirm_description(&app), "sibling");

        drop(rx2);
        app.apply(tool_end(
            "",
            "t2",
            false,
            "Not run: the user stopped the turn before this call ran.",
        ));
        assert_eq!(app.interactions.len(), 1);
        assert_eq!(front_confirm_description(&app), "background");
    }

    /// Enter on an option with a preview answers it; there is no notes step to
    /// pass through first (plan 214).
    #[tokio::test]
    async fn question_single_preview_answers_on_enter_and_esc_cancels() {
        let mut app = App::new("s".into());
        let (reply, mut rx) = oneshot::channel();
        app.apply(AgentEvent::Question {
            req: question_request(false, Some("preview A")),
            reply,
        });

        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(
            rx.try_recv().unwrap(),
            QuestionOutcome::Answered(vec![QuestionAnswer {
                question_index: 0,
                selected: vec![0],
                other: None,
            }])
        );
        assert!(app.interactions.is_empty());

        let (reply, mut rx) = oneshot::channel();
        app.apply(AgentEvent::Question {
            req: question_request(false, None),
            reply,
        });
        app.on_key(80, key(KeyCode::Esc));
        assert_eq!(rx.try_recv().unwrap(), QuestionOutcome::Cancelled);
    }

    /// 单选问答的 body 跟随光标，换项或推进到下一题都把滚动归零。
    #[tokio::test]
    async fn question_panel_scroll_resets_when_moving_or_advancing() {
        let mut app = App::new("s".into());
        let question = |header: &str, preview: Option<&str>| kloop_core::interaction::Question {
            question: "Which option?".into(),
            header: header.into(),
            options: vec![
                kloop_core::interaction::QuestionOption {
                    label: "A".into(),
                    description: "first".into(),
                    preview: preview.map(str::to_string),
                },
                kloop_core::interaction::QuestionOption {
                    label: "B".into(),
                    description: "second".into(),
                    preview: None,
                },
            ],
            multi_select: false,
        };
        let (reply, _rx) = oneshot::channel();
        app.apply(AgentEvent::Question {
            req: QuestionRequest {
                questions: vec![
                    question("First", Some("preview A")),
                    question("Second", None),
                ],
                metadata: None,
            },
            reply,
        });

        app.on_key(80, key(KeyCode::PageDown));
        assert_eq!(app.panel_scroll, 10);
        app.on_key(80, key(KeyCode::Down));
        assert_eq!(app.panel_scroll, 0, "moving to another option unscrolls");

        app.on_key(80, key(KeyCode::PageDown));
        assert_eq!(app.panel_scroll, 10);
        app.on_key(80, key(KeyCode::Enter));
        assert_eq!(app.panel_scroll, 0, "the next question opens unscrolled");
        let Some(PendingInteraction::Question(question)) = app.interactions.front() else {
            panic!("the second question should be up");
        };
        assert_eq!(question.question_index, 1);
        assert_eq!(question.cursor, 0);
    }

    #[tokio::test]
    async fn question_multi_other_and_mixed_interactions_share_fifo() {
        let mut app = App::new("s".into());
        let (confirm_reply, mut confirm_rx) = oneshot::channel();
        let (question_reply, mut question_rx) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "first approval".into(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                remember_rules: None,
                preview: None,
                ..Default::default()
            },
            reply: confirm_reply,
        });
        app.apply(AgentEvent::Question {
            req: question_request(true, None),
            reply: question_reply,
        });

        app.on_key(80, key(KeyCode::Char('y')));
        assert_eq!(
            confirm_rx.try_recv().unwrap(),
            Decision::Allow(kloop_core::permissions::ApprovalScope::Once)
        );
        assert!(matches!(
            app.interactions.front(),
            Some(PendingInteraction::Question(_))
        ));

        // Toggle A, move to Other, enter free text, then submit both.
        app.on_key(80, key(KeyCode::Char(' ')));
        app.on_key(80, key(KeyCode::Down));
        app.on_key(80, key(KeyCode::Down));
        app.on_key(80, key(KeyCode::Enter));
        assert!(app.question_editor_active());
        app.paste_text("custom");
        assert_eq!(app.composer.text(), "", "paste stays in the modal editor");
        app.on_key(80, key(KeyCode::Enter));
        assert_eq!(
            question_rx.try_recv().unwrap(),
            QuestionOutcome::Answered(vec![QuestionAnswer {
                question_index: 0,
                selected: vec![0],
                other: Some("custom".into()),
            }])
        );
    }

    #[tokio::test]
    async fn question_other_edits_at_the_cursor_and_keeps_graphemes_whole() {
        let mut app = App::new("s".into());
        let (reply, mut rx) = oneshot::channel();
        app.apply(AgentEvent::Question {
            req: question_request(false, None),
            reply,
        });
        app.on_key(80, key(KeyCode::Char('3')));
        app.paste_text("Ae\u{301}界👩🏽‍💻Z");
        app.on_key(80, key(KeyCode::Left));
        app.on_key(80, key(KeyCode::Backspace));
        app.on_key(80, key(KeyCode::Left));
        app.on_key(80, key(KeyCode::Delete));
        app.paste_text("中");
        app.on_key(80, key(KeyCode::Backspace));
        app.on_key(80, key(KeyCode::Backspace));
        app.on_key(80, KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.on_key(80, key(KeyCode::Char('X')));
        app.on_key(80, KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        app.on_key(80, key(KeyCode::Char('!')));
        app.on_key(80, key(KeyCode::Enter));
        assert_eq!(
            rx.try_recv().unwrap(),
            QuestionOutcome::Answered(vec![QuestionAnswer {
                question_index: 0,
                selected: vec![],
                other: Some("XAZ!".into()),
            }])
        );
        assert_eq!(app.composer.text(), "");
    }

    #[tokio::test]
    async fn question_other_supports_word_motion_newlines_and_resets_for_the_next_question() {
        let mut app = App::new("s".into());
        let (reply, mut rx) = oneshot::channel();
        let mut req = question_request(false, None);
        req.questions.push(req.questions[0].clone());
        app.apply(AgentEvent::Question { req, reply });
        app.on_key(80, key(KeyCode::Char('3')));
        app.paste_text("one two");
        app.on_key(80, KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
        app.paste_text("new ");
        app.on_key(80, KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT));
        app.on_key(80, KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.on_key(80, KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        app.on_key(80, KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        app.on_key(80, key(KeyCode::Enter));
        let Some(PendingInteraction::Question(question)) = app.interactions.front() else {
            panic!("下一题仍待回答");
        };
        assert_eq!(
            (
                question.question_index,
                question.editor.text(),
                question.editor.cursor().get()
            ),
            (1, "", 0)
        );
        app.on_key(80, key(KeyCode::Char('3')));
        app.paste_text(&"界".repeat(450));
        app.on_key(80, key(KeyCode::Home));
        app.on_key(80, key(KeyCode::Right));
        app.on_key(80, key(KeyCode::Delete));
        app.on_key(80, key(KeyCode::Char('中')));
        app.on_key(80, key(KeyCode::End));
        app.on_key(80, key(KeyCode::Char('!')));
        app.on_key(80, key(KeyCode::Enter));
        assert_eq!(
            rx.try_recv().unwrap(),
            QuestionOutcome::Answered(vec![
                QuestionAnswer {
                    question_index: 0,
                    selected: vec![],
                    other: Some("one new \n\ntwo".into()),
                },
                QuestionAnswer {
                    question_index: 1,
                    selected: vec![],
                    other: Some(format!("界中{}!", "界".repeat(448))),
                },
            ])
        );
    }

    #[test]
    fn history_replays_into_cells_with_tool_status_pairing() {
        use serde_json::json;
        let messages = vec![
            Message::user_text("do two things"),
            Message::assistant(vec![
                ContentBlock::Thinking {
                    thinking: "planning".into(),
                    signature: "sig".into(),
                },
                // display=omitted models: block present, no text to show.
                ContentBlock::Thinking {
                    thinking: String::new(),
                    signature: "sig2".into(),
                },
                ContentBlock::Text {
                    text: "on it".into(),
                },
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "bash".into(),
                    input: json!({"command": "ls"}),
                },
                ContentBlock::ToolUse {
                    id: "t2".into(),
                    name: "write_file".into(),
                    input: json!({"path": "x"}),
                },
            ]),
            Message::tool_results(vec![
                ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "big output not shown".into(),
                    is_error: false,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "t2".into(),
                    content: "declined".into(),
                    is_error: true,
                },
            ]),
            Message::assistant(vec![
                ContentBlock::Text {
                    text: "done".into(),
                },
                // Orphaned call (no result recorded): renders as failed.
                ContentBlock::ToolUse {
                    id: "t3".into(),
                    name: "bash".into(),
                    input: json!({"command": "true"}),
                },
            ]),
        ];
        assert_eq!(
            cells_from_history(&messages),
            vec![
                Cell::User("do two things".into()),
                Cell::Thinking {
                    text: "planning".into(),
                    seconds: None
                },
                Cell::Assistant("on it".into()),
                Cell::Tool {
                    name: "bash".into(),
                    input: r#"{"command":"ls"}"#.into(),
                    status: ToolStatus::Ok,
                    output: Some("big output not shown".into()),
                },
                Cell::Tool {
                    name: "write_file".into(),
                    input: r#"{"path":"x"}"#.into(),
                    status: ToolStatus::Failed,
                    output: Some("declined".into()),
                },
                Cell::Assistant("done".into()),
                Cell::Tool {
                    name: "bash".into(),
                    input: r#"{"command":"true"}"#.into(),
                    status: ToolStatus::Failed,
                    output: None,
                },
                Cell::Note("resumed session — 4 message(s)".into()),
            ],
            "a resumed tool call pairs back its status and result preview; an orphan is failed with no output"
        );

        assert_eq!(
            cells_from_history(&[]),
            vec![],
            "fresh session: no cells, no note"
        );
    }

    /// A resumed user turn carrying an image replays as a placeholder line
    /// (media type, not the base64), alongside its text.
    #[test]
    fn cells_from_history_shows_image_placeholder() {
        let messages = vec![Message::user_with_blocks(
            "what is this",
            vec![ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "aGk=".into(),
                },
            }],
        )];
        assert_eq!(
            cells_from_history(&messages),
            vec![
                Cell::User("what is this".into()),
                Cell::User("[image: image/png]".into()),
                Cell::Note("resumed session — 1 message(s)".into()),
            ]
        );
    }

    /// A replayed transcript shows the conversation, not the plumbing: an inbox
    /// reinjection collapses to one note naming which one it was (the sub-agent
    /// summary it carries runs past twenty thousand characters and was never
    /// addressed to the reader), steering gives back the user's own words (its
    /// images named by their placeholders in them), and a
    /// run of untimed thinking blocks folds into the single `∗ Thought` row that
    /// says everything each of them would.
    #[test]
    fn replay_collapses_injections_and_thinking_runs() {
        let reinjected = kloop_core::inbox::InboxItem::SubAgentResult {
            label: "agent-1".into(),
            summary: "P1: the silent path skips validation".into(),
        }
        .into_user_message();
        let steered = kloop_core::inbox::InboxItem::Steer {
            text: "also check [Image #1]".into(),
            images: vec![png("one")],
        }
        .into_user_message();
        let messages = vec![
            Message::user_text("review these commits"),
            Message::assistant(vec![
                ContentBlock::Thinking {
                    thinking: "first".into(),
                    signature: String::new(),
                },
                ContentBlock::Thinking {
                    thinking: "second".into(),
                    signature: String::new(),
                },
            ]),
            reinjected,
            steered,
            Message::assistant(vec![ContentBlock::Text {
                text: "done".into(),
            }]),
        ];
        assert_eq!(
            cells_from_history(&messages),
            vec![
                Cell::User("review these commits".into()),
                Cell::Thinking {
                    text: "first\n\nsecond".into(),
                    seconds: None,
                },
                Cell::Note("sub-agent result · agent-1".into()),
                Cell::User("also check [Image #1]".into()),
                Cell::Assistant("done".into()),
                Cell::Note("resumed session — 5 message(s)".into()),
            ]
        );
    }

    #[test]
    fn agent_message_lifecycle_is_separate_and_upserts_by_message_id() {
        let mut app = App::new("s".into());
        let update = |status| {
            Event::AgentMessageUpdated(AgentMessageUpdate {
                id: "message-8".parse().unwrap(),
                from: "agent-2".parse().unwrap(),
                to: "main".parse().unwrap(),
                summary: "inspect close".into(),
                status,
            })
        };
        app.apply_core(update(AgentMessageStatus::Queued));
        assert_eq!(app.cells.len(), 1);
        assert_eq!(app.agent_message_rows.live.get("message-8"), Some(&0));
        assert!(app.background_rows.live.is_empty());

        app.apply_core(update(AgentMessageStatus::Delivered));
        assert_eq!(app.cells.len(), 1);
        assert!(matches!(
            &app.cells[0],
            Cell::AgentMessage(message) if message.status == AgentMessageStatus::Delivered
        ));
        assert!(app.agent_message_rows.live.is_empty());
        assert!(app.background_rows.live.is_empty());
    }

    #[test]
    fn frozen_agent_message_gets_one_linked_terminal_row() {
        let mut app = App::new("s".into());
        let message = |status| {
            Event::AgentMessageUpdated(AgentMessageUpdate {
                id: "message-9".parse().unwrap(),
                from: "agent-3".parse().unwrap(),
                to: "main".parse().unwrap(),
                summary: "check ordering".into(),
                status,
            })
        };
        app.apply_core(message(AgentMessageStatus::Queued));
        app.drain_committed(1);
        assert!(app.cells.is_empty());
        assert!(app.agent_message_rows.frozen.contains("message-9"));
        app.apply_core(message(AgentMessageStatus::Undeliverable));
        assert_eq!(app.cells.len(), 1);
        assert!(!app.agent_message_rows.frozen.contains("message-9"));
    }

    #[tokio::test]
    async fn turn_end_clears_running_state_and_notes_failures() {
        let mut app = App::new("s".into());
        app.running = true;
        let (reply, mut rx) = oneshot::channel::<Decision>();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "x".into(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                remember_rules: None,
                preview: None,
                ..Default::default()
            },
            reply,
        });
        app.apply(turn_ended(EndReason::Aborted));

        assert!(!app.running);
        assert!(app.interactions.is_empty());
        // The dropped sender resolves the agent-side future as Deny.
        assert!(rx.try_recv().is_err());
        assert_eq!(app.cells, vec![Cell::Note("interrupted".into())]);

        app.apply(turn_ended(EndReason::Error("boom".into())));
        assert_eq!(app.cells[1], Cell::Note("error: boom".into()));
        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(app.cells.len(), 2, "completed turns add no note");
        // A turn a No stopped says whose move it is (plan 216).
        app.apply(turn_ended(EndReason::Stopped));
        assert_eq!(
            app.cells[2],
            Cell::Note("stopped — tell kloop what to do differently".into())
        );
    }

    // --- completion popups (plan 38 slice 4) ---------------------------------

    fn app_with_commands() -> App {
        let commands = ["help", "cost", "compact", "clear", "exit"]
            .iter()
            .map(|n| menu::CommandInfo {
                name: n.to_string(),
                description: format!("the {n} command"),
            })
            .collect();
        App::new("s".into()).with_commands(commands)
    }

    /// Typing `/` then a prefix opens a filtered slash menu; Enter completes the
    /// highlighted command into the composer (with a trailing space) and closes
    /// the menu without submitting.
    #[test]
    fn slash_menu_opens_filters_and_enter_completes_without_submitting() {
        let mut app = app_with_commands();
        type_str(&mut app, "/co");
        let popup = app.popup.as_ref().expect("slash menu open");
        assert_eq!(popup.target.kind, menu::PopupKind::Slash);
        let labels: Vec<&str> = popup.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["/cost", "/compact"]);

        // Down highlights the second, and is captured (no submit, no history).
        assert_eq!(app.on_key(80, key(KeyCode::Down)), Command::None);
        assert_eq!(app.popup.as_ref().unwrap().cursor, 1);

        // Enter completes it into the composer and closes the menu — it does not
        // start a turn (that is a second Enter).
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert!(app.popup.is_none(), "menu closed after accept");
        assert_eq!(app.composer.text(), "/compact ");
        assert!(!app.running, "accept did not submit");
    }

    /// Shift+Enter is a composer edit even while completion is open; it must not
    /// accept the highlighted entry. Bare Enter remains the completion key.
    #[test]
    fn shift_enter_in_an_open_menu_inserts_newline_without_accepting() {
        let mut app = app_with_commands();
        type_str(&mut app, "/co");
        assert!(app.popup.is_some());

        assert_eq!(
            app.on_key(80, KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),),
            Command::None
        );
        assert_eq!(app.composer.text(), "/co\n");
        assert!(app.popup.is_none(), "newline ends the completion token");
        assert!(!app.running);
    }

    /// Esc closes an open menu but leaves the composer text alone (a running
    /// interrupt / idle clear is the next Esc, once the menu is gone).
    #[test]
    fn esc_closes_the_menu_without_clearing_the_composer() {
        let mut app = app_with_commands();
        type_str(&mut app, "/he");
        assert!(app.popup.is_some());
        assert_eq!(app.on_key(80, key(KeyCode::Esc)), Command::None);
        assert!(app.popup.is_none());
        assert_eq!(app.composer.text(), "/he", "composer untouched");
    }

    /// An unknown `/name` shows no menu, so Enter still runs it (and gets the
    /// unknown-command reply from the worker).
    #[test]
    fn no_menu_for_an_unmatched_slash_prefix() {
        let mut app = app_with_commands();
        type_str(&mut app, "/zzz");
        assert!(app.popup.is_none());
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Slash("/zzz".into())
        );
    }

    /// The slash menu is suppressed while a turn runs — a `/` line is steering.
    #[test]
    fn slash_menu_suppressed_while_running() {
        let mut app = app_with_commands();
        app.running = true;
        type_str(&mut app, "/co");
        assert!(app.popup.is_none());
    }

    /// Typing an `@`-token asks the loop to search; feeding results opens a file
    /// menu, and Enter completes the chosen path (prefix included).
    #[test]
    fn at_token_requests_search_then_completes_a_file() {
        let mut app = app_with_commands();
        // Each keystroke of the token re-issues the search with the new target.
        type_str(&mut app, "see @sr");
        let target = match app.on_key(80, key(KeyCode::Char('c'))) {
            Command::SearchFiles(target) => {
                assert_eq!(target.query, "src");
                target
            }
            other => panic!("expected file search, got {other:?}"),
        };

        app.set_file_results(target, vec!["src/main.rs".into(), "src/lib.rs".into()]);
        let popup = app.popup.as_ref().expect("file menu open");
        assert_eq!(popup.target.kind, menu::PopupKind::File);
        assert_eq!(popup.items[0].label, "src/main.rs");

        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert!(app.popup.is_none());
        assert_eq!(app.composer.text(), "see @src/main.rs ");
    }

    #[test]
    fn at_token_after_cjk_completes_only_the_mention() {
        let mut app = app_with_commands();
        let target = match app.paste_text("请看@sr") {
            Command::SearchFiles(target) => target,
            other => panic!("expected file search, got {other:?}"),
        };
        assert_eq!(target.query, "sr");
        assert_eq!(target.range.start().get(), "请看".len());

        app.set_file_results(target, vec!["src/main.rs".into()]);
        assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
        assert_eq!(app.composer.text(), "请看@src/main.rs ");
    }

    /// Closing a bracketed or quoted mention closes the menu, so the next Enter
    /// submits instead of being consumed by a stale target.
    #[test]
    fn closing_a_mention_releases_enter() {
        for (opening, closing) in [
            ('（', '）'),
            ('(', ')'),
            ('[', ']'),
            ('{', '}'),
            ('<', '>'),
            ('"', '"'),
            ('\'', '\''),
        ] {
            let mut app = app_with_commands();
            type_str(&mut app, &format!("{opening}@a.rs"));
            let target = app.detect_trigger().expect("@ token");
            app.set_file_results(target, vec!["a.rs".into()]);
            assert!(app.popup.is_some(), "{opening:?}");

            type_str(&mut app, &closing.to_string());
            assert!(app.popup.is_none(), "{opening:?}{closing:?}");
            assert!(
                matches!(app.on_key(80, key(KeyCode::Enter)), Command::Submit(_)),
                "{opening:?}{closing:?}"
            );
        }

        // A bracket separated from the `@` by prose, and sentence punctuation,
        // also end the mention.
        for (text, closing) in [
            ("（请看@a.rs", "）"),
            ("请看@a.rs", "。"),
            ("请看@a.rs和（@b.rs", "）"),
        ] {
            let mut app = app_with_commands();
            type_str(&mut app, text);
            let target = app.detect_trigger().expect("@ token");
            app.set_file_results(target, vec!["a.rs".into()]);
            assert!(app.popup.is_some(), "{text:?}");

            type_str(&mut app, closing);
            assert!(app.popup.is_none(), "{text:?}{closing:?}");
            assert!(
                matches!(app.on_key(80, key(KeyCode::Enter)), Command::Submit(_)),
                "{text:?}{closing:?}"
            );
        }
    }

    #[test]
    fn sentence_mark_and_following_path_leave_enter_available() {
        let mut app = app_with_commands();
        let Command::SearchFiles(target) = app.paste_text("请看@a.rs") else {
            panic!("应发起文件搜索");
        };
        app.set_file_results(target, vec!["a.rs".into()]);
        assert!(app.popup.is_some());

        assert_eq!(app.paste_text("，对比src/b.rs"), Command::None);
        assert!(app.popup.is_none());
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit("请看@a.rs，对比src/b.rs".into())
        );
    }

    #[test]
    fn at_inside_a_path_completes_the_whole_token_once() {
        for (query, path) in [
            ("packages/@scope/p", "packages/@scope/pkg/README.md"),
            ("logo-图标@2x", "logo-图标@2x.png"),
            ("docs/你好世界", "docs/你好世界.md"),
        ] {
            let mut app = app_with_commands();
            let target = match app.paste_text(&format!("@{query}")) {
                Command::SearchFiles(target) => target,
                other => panic!("expected file search, got {other:?}"),
            };
            assert_eq!(target.query, query);
            assert_eq!(target.range.start().get(), 0);

            app.set_file_results(target, vec![path.into()]);
            assert_eq!(app.on_key(80, key(KeyCode::Enter)), Command::None);
            assert_eq!(app.composer.text(), format!("@{path} "));
        }
    }

    #[test]
    fn consecutive_completions_submit_both_paths_in_full() {
        let mut app = app_with_commands();
        let paths = ["docs/README中文", "assets/logo.图标@2x.png"];
        assert_eq!(app.paste_text("1.请看"), Command::None);
        for path in paths {
            let Command::SearchFiles(target) = app.paste_text("@") else {
                panic!("expected file search for {path}");
            };
            app.set_file_results(target, vec![path.into()]);
            assert_eq!(app.on_key(80, key(KeyCode::Tab)), Command::None);
        }

        let Command::Submit(text) = app.on_key(80, key(KeyCode::Enter)) else {
            panic!("expected submit after accepting both files");
        };
        let read_back: Vec<_> = kloop_core::mention::mention_ranges(&text)
            .map(|range| &text[range.start + 1..range.end])
            .collect();
        assert_eq!(read_back, paths);
    }

    #[test]
    fn quote_context_drops_paths_the_injector_cannot_read_back() {
        let mut app = app_with_commands();
        let Command::SearchFiles(target) = app.paste_text("'@docs/O") else {
            panic!("expected file search");
        };
        app.set_file_results(target, vec!["docs/O'Brien.md".into()]);
        assert!(
            app.popup.is_none(),
            "a single-quoted mention ends at the apostrophe"
        );

        let mut app = app_with_commands();
        let Command::SearchFiles(target) = app.paste_text("\"@docs/O") else {
            panic!("expected file search");
        };
        app.set_file_results(target, vec!["docs/O'Brien.md".into()]);
        assert!(app.popup.is_some(), "a double quote does not close on '");
    }

    #[test]
    fn bracketed_paste_at_token_requests_file_search() {
        let mut app = app_with_commands();
        let target = match app.paste_text("see @src") {
            Command::SearchFiles(target) => target,
            other => panic!("expected file search, got {other:?}"),
        };
        assert_eq!(target.kind, menu::PopupKind::File);
        assert_eq!(target.query, "src");
        assert_eq!(target.range.start().get(), "see ".len());
        assert_eq!(target.range.end().get(), "see @src".len());
    }

    /// A late result is matched by the whole target, not only its query, and an
    /// empty result closes the menu.
    #[test]
    fn file_results_ignore_stale_targets_and_close_on_empty() {
        let mut app = app_with_commands();
        type_str(&mut app, "@ab");
        let first = menu::detect_trigger(app.composer.text(), app.composer.cursor(), true).unwrap();

        app.composer.clear();
        type_str(&mut app, "see @ab");
        let second =
            menu::detect_trigger(app.composer.text(), app.composer.cursor(), true).unwrap();
        assert_eq!(first.query, second.query);
        assert_ne!(first.range, second.range);

        app.set_file_results(first, vec!["stale.rs".into()]);
        assert!(app.popup.is_none(), "same-query stale range ignored");
        app.set_file_results(second.clone(), vec![]);
        assert!(app.popup.is_none());
        app.set_file_results(second, vec!["abc.rs".into()]);
        assert!(app.popup.is_some());
    }

    /// While the menu is open, Up/Down drive the cursor instead of the composer's
    /// history, and a printable key still edits the composer and refilters.
    #[test]
    fn menu_captures_navigation_but_typing_still_edits_and_refilters() {
        let mut app = app_with_commands();
        type_str(&mut app, "/c");
        assert_eq!(app.popup.as_ref().unwrap().items.len(), 3); // cost, compact, clear
        // A printable key falls through: edits the composer, refilters the menu.
        type_str(&mut app, "o");
        assert_eq!(app.composer.text(), "/co");
        let labels: Vec<&str> = app
            .popup
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(|i| i.label.as_str())
            .collect();
        assert_eq!(labels, vec!["/cost", "/compact"]);
    }

    // --- HUD state (plan 38 slice 5) -----------------------------------------

    /// `Usage` 只刷新占用，不改选中路由及其配置窗口。
    #[test]
    fn usage_event_updates_context_estimate() {
        let mut app = App::new("s".into())
            .with_context(Some(1000), 100)
            .with_route(route(1));
        assert_eq!(app.context_used, 100);
        app.apply(usage(250));
        assert_eq!(app.context_used, 250);
        assert_eq!(app.context_window, Some(1000));
        assert_eq!(app.selected_route, Some(route(1)));
    }

    /// A live thinking block is the streaming last cell; sealing it stamps the
    /// elapsed into that cell so the frozen render shows the final time.
    #[test]
    fn thinking_streams_then_seals_with_elapsed() {
        let mut app = App::new("s".into());
        app.apply(thinking_delta("pon"));
        app.apply(thinking_delta("dering"));
        assert!(
            app.streaming_thinking(),
            "the open block is the streaming last cell"
        );

        // A text delta closes the block; the loop seals it with its elapsed.
        app.apply(text_delta("answer"));
        assert!(!app.streaming_thinking());
        app.seal_thinking(9);
        assert_eq!(
            app.cells[0],
            Cell::Thinking {
                text: "pondering".into(),
                seconds: Some(9),
            }
        );
    }

    #[test]
    fn cwd_event_updates_current_projection_and_note() {
        let mut app =
            App::new("s".into()).with_working_directory("/repo".into(), Some("main".into()));
        app.apply(AgentEvent::Core(Event::CwdChanged {
            cwd: "/repo/.kloop/worktrees/feature".into(),
            branch: Some("kloop-worktree-feature".into()),
        }));
        assert_eq!(app.cwd, "/repo/.kloop/worktrees/feature");
        assert_eq!(app.branch.as_deref(), Some("kloop-worktree-feature"));
        assert_eq!(
            app.last_note.as_deref(),
            Some(
                "working directory → /repo/.kloop/worktrees/feature (branch kloop-worktree-feature)"
            )
        );

        app.apply(AgentEvent::Core(Event::CwdChanged {
            cwd: "/repo".into(),
            branch: None,
        }));
        assert_eq!(app.cwd, "/repo");
        assert_eq!(app.branch, None);
    }

    /// Interrupted before the model said anything, the turn is in neither
    /// history nor the session file — so the transcript drops what it echoed
    /// and the text comes back to be fixed.
    #[test]
    fn a_returned_input_undoes_its_echo_and_refills_the_composer() {
        let mut app = App::new("s".into());
        type_str(&mut app, "teh quick brown fox");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit("teh quick brown fox".into())
        );
        assert_eq!(app.cells, vec![Cell::User("teh quick brown fox".into())]);

        app.apply(AgentEvent::InputReturned {
            text: "teh quick brown fox".into(),
            images: Vec::new(),
        });

        assert!(app.cells.is_empty(), "the turn left no transcript behind");
        assert_eq!(app.composer.text(), "teh quick brown fox");
    }

    /// A returned turn puts its draft back with the images where they were,
    /// and drops the image echo lines with the text. An `--image` block that
    /// rode the turn comes back after them and is attached at the end.
    #[test]
    fn a_returned_input_restores_its_images_in_place() {
        let mut app = App::new("s".into());
        type_str(&mut app, "a");
        app.attach_image(png("one"));
        type_str(&mut app, "b");
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit("a[Image #1]b".into())
        );

        app.apply(AgentEvent::InputReturned {
            text: "a[Image #1]b".into(),
            images: vec![png("one"), png("cli")],
        });

        assert!(app.cells.is_empty(), "the turn left no transcript behind");
        assert_eq!(app.composer.text(), "a[Image #1]b[Image #2]");
        app.apply(AgentEvent::Core(Event::TurnEnded(EndReason::Aborted)));
        assert_eq!(
            app.on_key(80, key(KeyCode::Enter)),
            Command::Submit("a[Image #1]b[Image #2]".into())
        );
        assert_eq!(app.take_submit_images(), vec![png("one"), png("cli")]);
    }

    /// The gap between the interrupt and the worker handing the input back is
    /// long enough to start typing in. A new draft wins — splicing the old text
    /// into it would be worse than losing it.
    #[test]
    fn a_returned_input_leaves_a_started_draft_alone() {
        let mut app = App::new("s".into());
        type_str(&mut app, "first try");
        app.on_key(80, key(KeyCode::Enter));
        type_str(&mut app, "second try");

        app.apply(AgentEvent::InputReturned {
            text: "first try".into(),
            images: Vec::new(),
        });

        assert_eq!(app.composer.text(), "second try");
        assert_eq!(app.cells, vec![Cell::User("first try".into())]);
    }

    /// Only the echo is dropped, and only when the tail still *is* the echo.
    /// Anything the turn managed to print after it means the transcript is not
    /// ours to rewrite.
    #[test]
    fn a_returned_input_keeps_an_echo_something_else_landed_on() {
        let mut app = App::new("s".into());
        type_str(&mut app, "a question");
        app.on_key(80, key(KeyCode::Enter));
        app.apply(AgentEvent::System("provider: switched".into()));

        app.apply(AgentEvent::InputReturned {
            text: "a question".into(),
            images: Vec::new(),
        });

        assert_eq!(
            app.cells,
            vec![
                Cell::User("a question".into()),
                Cell::System("provider: switched".into()),
            ]
        );
        assert_eq!(app.composer.text(), "a question");
    }

    /// The whole key table, asserted through the pure mapper so a terminal is
    /// not needed: Ctrl and Alt are told apart, AltGr (Ctrl+Alt) and unbound
    /// Meta chords map to nothing, and only motions are bound — Ctrl+W/U/K,
    /// Alt+D, and the Meta Backspace/Delete chords delete nothing.
    #[test]
    fn composer_key_table_is_exhaustive_about_modifiers() {
        let shift_char = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT);
        let ctrl_alt =
            |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT);
        let cases = vec![
            (key(KeyCode::Char('a')), Some(ComposerAction::Insert('a'))),
            (shift_char, Some(ComposerAction::Insert('A'))),
            (alt('q'), None),
            (ctrl_alt('b'), None),
            (ctrl_alt('q'), None),
            (ctrl('a'), Some(ComposerAction::MoveLineStart)),
            (ctrl('e'), Some(ComposerAction::MoveLineEnd)),
            (ctrl('b'), Some(ComposerAction::MoveLeft)),
            (ctrl('f'), Some(ComposerAction::MoveRight)),
            (alt('b'), Some(ComposerAction::MoveWordLeft)),
            (alt('f'), Some(ComposerAction::MoveWordRight)),
            (
                KeyEvent::new(KeyCode::Left, KeyModifiers::ALT),
                Some(ComposerAction::MoveWordLeft),
            ),
            (
                KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
                Some(ComposerAction::MoveWordRight),
            ),
            (
                KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL),
                Some(ComposerAction::MoveWordLeft),
            ),
            (key(KeyCode::Left), Some(ComposerAction::MoveLeft)),
            (key(KeyCode::Right), Some(ComposerAction::MoveRight)),
            (key(KeyCode::Up), Some(ComposerAction::MoveUp)),
            (key(KeyCode::Down), Some(ComposerAction::MoveDown)),
            (key(KeyCode::Home), Some(ComposerAction::MoveLineStart)),
            (key(KeyCode::End), Some(ComposerAction::MoveLineEnd)),
            (
                key(KeyCode::Backspace),
                Some(ComposerAction::DeleteBackward),
            ),
            (key(KeyCode::Delete), Some(ComposerAction::DeleteForward)),
            // Unbound on purpose: no key deletes more than Backspace/Delete while
            // there is no undo, and the reserved Ctrl keys are handled (or
            // ignored) elsewhere.
            (ctrl('w'), None),
            (ctrl('u'), None),
            (ctrl('k'), None),
            (alt('d'), None),
            (KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT), None),
            (
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
                None,
            ),
            (KeyEvent::new(KeyCode::Delete, KeyModifiers::ALT), None),
            (ctrl('d'), None),
            (ctrl('h'), None),
            (ctrl('j'), None),
            (ctrl('n'), None),
            (ctrl('p'), None),
            (ctrl('v'), None),
            (ctrl('r'), None),
            (ctrl('c'), None),
            (key(KeyCode::Tab), None),
            (key(KeyCode::Esc), None),
            (key(KeyCode::Enter), None),
        ];
        for (event, expected) in cases {
            assert_eq!(composer_action(&event), expected, "{event:?}");
        }
    }

    /// The surviving chords move the composer cursor through `on_key`.
    #[test]
    fn word_motion_chords_move_the_composer_cursor() {
        let mut app = App::new("s".into());
        type_str(&mut app, "foo  bar.baz");
        assert_eq!(app.on_key(80, ctrl('a')), Command::None);
        assert_eq!(app.composer.cursor().get(), 0);
        assert_eq!(app.on_key(80, alt('f')), Command::None);
        assert_eq!(app.composer.cursor().get(), 3);
        assert_eq!(app.on_key(80, alt('f')), Command::None);
        assert_eq!(app.composer.cursor().get(), 8);
        assert_eq!(app.on_key(80, ctrl('e')), Command::None);
        assert_eq!(app.composer.cursor().get(), 12);
        assert_eq!(app.on_key(80, alt('b')), Command::None);
        assert_eq!(app.composer.cursor().get(), 9);
        assert_eq!(
            app.on_key(80, KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL)),
            Command::None
        );
        assert_eq!(app.composer.cursor().get(), 8);
        assert_eq!(app.composer.text(), "foo  bar.baz");
    }

    fn approval_alert(
        app: &mut App,
        title: Option<&str>,
        description: &str,
    ) -> oneshot::Receiver<Decision> {
        let (reply, rx) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                title: title.map(str::to_string),
                description: description.to_string(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                preview: None,
                ..Default::default()
            },
            reply,
        });
        rx
    }

    #[test]
    fn waiting_alert_names_the_panel_category_not_the_command() {
        let mut app = App::new("s".into());
        app.running = true;
        let _reply = approval_alert(&mut app, Some("Bash command"), "bash: rm -rf /secret");
        let alert = app
            .take_notification(None)
            .expect("unfocused terminal alerts");
        assert_eq!(
            alert,
            Notification::Approval {
                title: Some("Bash command".into())
            }
        );
        assert!(!alert.message().contains("rm -rf"));
        assert!(app.take_notification(None).is_none());
    }

    #[test]
    fn a_focused_terminal_gets_no_alert_and_unknown_focus_does() {
        let mut focused = App::new("s".into());
        let _reply = approval_alert(&mut focused, None, "bash: ls");
        assert!(focused.take_notification(Some(true)).is_none());

        let mut unfocused = App::new("s".into());
        let _reply = approval_alert(&mut unfocused, None, "bash: ls");
        assert_eq!(
            unfocused.take_notification(Some(false)),
            Some(Notification::Approval { title: None })
        );

        // A terminal that never reports focus is treated as unfocused.
        let mut unknown = App::new("s".into());
        let _reply = approval_alert(&mut unknown, None, "bash: ls");
        assert_eq!(
            unknown.take_notification(None),
            Some(Notification::Approval { title: None })
        );
    }

    #[test]
    fn only_the_panel_that_opens_gets_an_alert() {
        let mut app = App::new("s".into());
        let (first, _rx1) = oneshot::channel();
        let (second, _rx2) = oneshot::channel();
        for reply in [first, second] {
            app.apply(AgentEvent::Confirm {
                req: ConfirmRequest {
                    description: "bash: ls".into(),
                    approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                    remember_rules: None,
                    preview: None,
                    ..Default::default()
                },
                reply,
            });
        }
        assert!(app.take_notification(None).is_some());
        assert!(app.take_notification(None).is_none());

        let (reply, _rx) = oneshot::channel();
        app.apply(AgentEvent::Question {
            req: question_request(false, None),
            reply,
        });
        assert_eq!(
            app.take_notification(None),
            None,
            "a queued question stays quiet"
        );
    }

    #[test]
    fn turn_end_alerts_name_the_outcome_and_skip_user_ended_turns() {
        let mut app = App::new("s".into());
        app.apply(turn_ended(EndReason::Aborted));
        assert!(app.take_notification(None).is_none());
        app.apply(turn_ended(EndReason::Stopped));
        assert!(app.take_notification(None).is_none());

        type_str(&mut app, "hello");
        assert!(matches!(app.submit_draft(), Command::Submit(_)));
        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(
            app.take_notification(None),
            Some(Notification::TurnCompleted)
        );
        app.apply(turn_ended(EndReason::Error("boom".into())));
        assert_eq!(app.take_notification(None), Some(Notification::TurnFailed));
        app.apply(turn_ended(EndReason::MaxRounds));
        assert_eq!(app.take_notification(None), Some(Notification::MaxRounds));
    }

    fn goal_updated(update: GoalUpdate) -> AgentEvent {
        AgentEvent::Core(Event::GoalUpdated(update))
    }

    fn active_goal(turn: u32) -> GoalUpdate {
        GoalUpdate::Active {
            goal: "fix it".into(),
            turn,
            max_turns: None,
        }
    }

    fn paused_goal(by: PausedBy) -> GoalUpdate {
        GoalUpdate::Paused {
            goal: "fix it".into(),
            turns: 2,
            by,
        }
    }

    /// A goal's turns follow each other: only what ends the run of them is worth
    /// an alert, and not when the user did it.
    #[test]
    fn a_goal_alerts_when_it_stops_not_after_every_turn() {
        for (last, alert, status) in [
            (
                GoalUpdate::Ended(GoalEnd::Met),
                Some(Notification::GoalMet),
                ProgramStatus::Done,
            ),
            (
                GoalUpdate::Ended(GoalEnd::Dropped),
                Some(Notification::GoalDropped),
                ProgramStatus::Done,
            ),
            (
                paused_goal(PausedBy::Kloop),
                Some(Notification::GoalPaused),
                ProgramStatus::Done,
            ),
            (paused_goal(PausedBy::User), None, ProgramStatus::Idle),
        ] {
            let mut app = App::new("s".into());
            app.apply(goal_updated(active_goal(1)));
            app.apply(goal_updated(active_goal(2)));
            app.apply(turn_ended(EndReason::Completed));
            assert_eq!(app.take_notification(None), None);
            assert_eq!(app.program_status(), ProgramStatus::Working);

            app.apply(goal_updated(last.clone()));
            app.apply(turn_ended(EndReason::Completed));
            assert_eq!(app.take_notification(None), alert, "{last:?}");
            assert_eq!(app.take_notification(None), None, "{last:?}");
            assert_eq!(app.program_status(), status, "{last:?}");

            // Whatever became of the goal, an ordinary turn after it is one.
            app.apply(turn_ended(EndReason::Completed));
            assert_eq!(
                app.take_notification(None),
                Some(Notification::TurnCompleted),
                "{last:?}"
            );
        }
    }

    #[test]
    fn a_goal_settled_outside_a_turn_or_by_a_failed_one_alerts_once() {
        // `/goal resume` ran the check and it passed.
        let mut app = App::new("s".into());
        app.apply(goal_updated(GoalUpdate::Ended(GoalEnd::Met)));
        app.apply(AgentEvent::OperationFinished);
        assert_eq!(app.take_notification(None), Some(Notification::GoalMet));

        // `/goal clear` is the user's own doing.
        app.apply(goal_updated(active_goal(1)));
        app.apply(AgentEvent::OperationFinished);
        app.apply(goal_updated(GoalUpdate::Ended(GoalEnd::Cleared)));
        app.apply(AgentEvent::OperationFinished);
        assert_eq!(app.take_notification(None), None);
        assert_eq!(app.goal, None);
        assert_eq!(app.program_status(), ProgramStatus::Idle);

        // The failure says more than the pause it caused.
        app.apply(goal_updated(paused_goal(PausedBy::Kloop)));
        app.apply(turn_ended(EndReason::Error("boom".into())));
        assert_eq!(app.take_notification(None), Some(Notification::TurnFailed));
        assert_eq!(app.take_notification(None), None);
    }

    #[test]
    fn tab_status_follows_turns_panels_and_outcomes() {
        let mut app = App::new("s".into());
        assert_eq!(app.program_status(), ProgramStatus::Idle);
        type_str(&mut app, "hello");
        assert!(matches!(app.submit_draft(), Command::Submit(_)));
        assert_eq!(app.program_status(), ProgramStatus::Working);

        let (reply, _rx) = oneshot::channel();
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "bash: ls".into(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                remember_rules: None,
                preview: None,
                ..Default::default()
            },
            reply,
        });
        assert_eq!(
            app.program_status(),
            ProgramStatus::Waiting(WaitingKind::Approval)
        );

        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(app.program_status(), ProgramStatus::Done);
        app.apply(turn_ended(EndReason::Error("boom".into())));
        assert_eq!(app.program_status(), ProgramStatus::Error);
        app.apply(turn_ended(EndReason::Aborted));
        assert_eq!(app.program_status(), ProgramStatus::Idle);
    }

    #[test]
    fn a_focus_loss_after_the_panel_opens_releases_exactly_one_alert() {
        let mut app = App::new("s".into());
        app.running = true;
        let _reply = approval_alert(&mut app, Some("Bash command"), "bash: ls");
        assert!(
            app.take_notification(Some(true)).is_none(),
            "the focused user saw the panel"
        );
        assert_eq!(
            app.take_notification(None),
            Some(Notification::Approval {
                title: Some("Bash command".into())
            })
        );
        assert!(app.take_notification(None).is_none());
    }

    #[test]
    fn waiting_alert_uses_the_live_front_panel_after_an_answer() {
        let mut app = App::new("s".into());
        let mut first = approval_alert(&mut app, Some("First"), "first approval");
        let (reply, _rx) = oneshot::channel();
        app.apply(AgentEvent::Question {
            req: question_request(false, None),
            reply,
        });
        assert_eq!(app.take_notification(Some(true)), None);
        app.on_key(80, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert_eq!(first.try_recv(), Ok(Decision::Allow(ApprovalScope::Once)));
        assert_eq!(
            app.take_notification(Some(false)),
            Some(Notification::Question)
        );
        assert_eq!(app.take_notification(Some(false)), None);
    }

    #[test]
    fn a_prompt_withdrawn_before_focus_loss_never_alerts() {
        let mut app = App::new("s".into());
        let reply = approval_alert(&mut app, Some("First"), "first approval");
        assert_eq!(app.take_notification(Some(true)), None);
        drop(reply);
        assert_eq!(app.take_notification(Some(false)), None);
        assert_eq!(app.program_status(), ProgramStatus::Idle);
    }

    #[test]
    fn turn_alert_uses_focus_at_delivery() {
        let mut app = App::new("s".into());
        assert_eq!(app.take_notification(Some(true)), None);
        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(
            app.take_notification(Some(false)),
            Some(Notification::TurnCompleted)
        );

        app.apply(turn_ended(EndReason::Completed));
        assert_eq!(app.take_notification(Some(true)), None);
        assert_eq!(app.take_notification(Some(false)), None);
    }

    #[test]
    fn model_turn_completion_also_alerts_for_autowake_and_slash_skills() {
        let mut wake = App::new("s".into());
        wake.running = true;
        let mut skill = App::new("s".into());
        type_str(&mut skill, "/skill");
        assert!(matches!(skill.submit_draft(), Command::Slash(_)));

        for app in [&mut wake, &mut skill] {
            app.apply(turn_ended(EndReason::Completed));
            assert_eq!(app.program_status(), ProgramStatus::Done);
            assert_eq!(
                app.take_notification(None),
                Some(Notification::TurnCompleted)
            );
        }
    }

    #[test]
    fn completed_without_a_model_turn_is_not_reported_done() {
        let mut slash = App::new("s".into());
        type_str(&mut slash, "/help");
        assert!(matches!(slash.submit_draft(), Command::Slash(_)));
        slash.apply(AgentEvent::OperationFinished);
        assert_eq!(slash.program_status(), ProgramStatus::Idle);
        assert!(slash.take_notification(None).is_none());

        // An autowake that found the inbox already drained runs no turn either.
        let mut wake = App::new("s".into());
        wake.running = true;
        wake.apply(AgentEvent::OperationFinished);
        assert_eq!(wake.program_status(), ProgramStatus::Idle);
        assert!(wake.take_notification(None).is_none());
    }

    #[test]
    fn a_prompt_whose_reply_already_closed_never_alerts() {
        let mut app = App::new("s".into());
        let (reply, receiver) = oneshot::channel();
        drop(receiver);
        app.apply(AgentEvent::Confirm {
            req: ConfirmRequest {
                description: "bash: ls".into(),
                approval_scopes: vec![kloop_core::permissions::ApprovalScope::Once],
                remember_rules: None,
                preview: None,
                ..Default::default()
            },
            reply,
        });
        assert!(app.interactions.is_empty());
        assert!(app.take_notification(None).is_none());
    }

    /// Movement chords run through `after_edit` like any other edit, so an open
    /// completion menu re-syncs with the moved cursor.
    #[test]
    fn movement_keys_resync_the_completion_menu() {
        let mut app = app_with_commands();
        type_str(&mut app, "/co");
        assert!(app.popup.is_some());
        // Ctrl+A jumps to the line start, away from the token, so it closes.
        assert_eq!(app.on_key(80, ctrl('a')), Command::None);
        assert_eq!(app.composer.cursor().get(), 0);
        assert!(app.popup.is_none());
        // Alt+F walks forward over the punctuation run and the menu returns.
        assert_eq!(app.on_key(80, alt('f')), Command::None);
        assert_eq!(app.composer.cursor().get(), 1);
        assert!(app.popup.is_some());
    }
}
