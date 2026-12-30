//! Attention and lifecycle signals the TUI sends to the terminal itself.
//!
//! Two independent surfaces:
//!
//! - **Desktop notifications** when a turn ends or an approval/question panel
//!   opens while the terminal is unfocused. `[tui] notification` picks the
//!   method (`auto`, `bell`, `osc9`, `osc99`, `osc777`, `off`); `auto` chooses
//!   from the terminal program and falls back to BEL, which every terminal
//!   accepts.
//!   Inside tmux the OSC forms are wrapped in DCS passthrough.
//! - **Tab status** (plan 304): iTerm2 3.7+ renders OSC 21337 as a colored dot
//!   and subtitle on the tab; OSC 7501 carries the same lifecycle to terminals
//!   that opt into it (`state=working:app=kloop`, `blocked:kind=…`, `done`,
//!   `error`, `clear`). Both are ignored by terminals that do not know them.
//!
//! Nothing here reads the transcript: the caller passes a short category, never
//! a command line, path, or file content.

use std::io::IsTerminal;
use std::io::Write as _;

/// What the user configured under `[tui] notification`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationMethod {
    /// Pick by terminal program, falling back to BEL.
    #[default]
    Auto,
    /// `\x07` only: the terminal decides what a bell means.
    Bell,
    /// `OSC 9 ; text BEL`: iTerm2, WezTerm, Ghostty, kitty, Warp.
    Osc9,
    /// `OSC 99 ; … ST`: kitty's notification protocol, with a title chunk, a
    /// body chunk, and an activation/focus close.
    Osc99,
    /// `OSC 777 ; notify ; title ; text ST`: foot, urxvt, Ghostty.
    Osc777,
    /// No desktop attention signal at all.
    Off,
}

impl NotificationMethod {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "bell" => Some(Self::Bell),
            "osc9" => Some(Self::Osc9),
            "osc99" => Some(Self::Osc99),
            "osc777" => Some(Self::Osc777),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The `[tui]` table, resolved once by the CLI and handed to [`crate::run`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TuiSettings {
    pub notification: NotificationMethod,
    /// Emit OSC 7501 / iTerm2 OSC 21337 tab status. On by default; harmless on
    /// terminals that ignore the sequences.
    pub tab_status: bool,
}

impl Default for TuiSettings {
    fn default() -> Self {
        Self {
            notification: NotificationMethod::Auto,
            tab_status: true,
        }
    }
}

/// A short, content-free reason to get the user's attention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notification {
    /// `title` is the panel's category ("Bash command"), never its subject.
    Approval {
        title: Option<String>,
    },
    Question,
    TurnCompleted,
    TurnFailed,
    MaxRounds,
    GoalMet,
    GoalPaused,
    GoalDropped,
}

impl Notification {
    pub fn message(&self) -> String {
        match self {
            Self::Approval { title } => match title {
                Some(title) => format!("Waiting for approval: {title}"),
                None => "Waiting for approval".to_string(),
            },
            Self::Question => "Waiting for your answer".to_string(),
            Self::TurnCompleted => "Turn completed".to_string(),
            Self::TurnFailed => "Turn failed".to_string(),
            Self::MaxRounds => "Stopped: max rounds reached".to_string(),
            Self::GoalMet => "Goal met".to_string(),
            Self::GoalPaused => "Goal paused".to_string(),
            Self::GoalDropped => "Goal dropped: it cannot be met".to_string(),
        }
    }
}

/// What the tab should say right now, derived from [`crate::app::App`] state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramStatus {
    Idle,
    Working,
    Waiting(WaitingKind),
    Done,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitingKind {
    Approval,
    Question,
}

/// The terminal facts both surfaces key off. Tests build one directly; the
/// process reads it from the environment once at startup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TerminalEnv {
    term_program: Option<String>,
    /// Claude Code and codewhale both treat `LC_TERMINAL` as a fallback for
    /// terminals that do not set `TERM_PROGRAM`.
    lc_terminal: Option<String>,
    term: Option<String>,
    tmux: bool,
    tmux_passthrough_all: bool,
    screen: bool,
    vte_version: Option<u32>,
}

impl TerminalEnv {
    pub(crate) async fn capture(notification: NotificationMethod) -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let term = var("TERM");
        let tmux = var("TMUX").is_some();
        let tmux_passthrough_all = if tmux && notification == NotificationMethod::Auto {
            match var("TMUX_PANE") {
                Some(pane) => tmux_allows_hidden_passthrough(&pane).await,
                None => false,
            }
        } else {
            false
        };
        Self {
            term_program: var("TERM_PROGRAM"),
            lc_terminal: var("LC_TERMINAL"),
            tmux,
            tmux_passthrough_all,
            screen: var("STY").is_some()
                || term
                    .as_deref()
                    .is_some_and(|term| term.starts_with("screen")),
            vte_version: var("VTE_VERSION").and_then(|version| version.parse().ok()),
            term,
        }
    }

    fn name(&self) -> TerminalName {
        // tmux sets TERM_PROGRAM to itself while LC_TERMINAL still names the
        // outer terminal; treat the multiplexer's value as "no program".
        let program = match self.term_program.as_deref() {
            Some("tmux" | "screen") | None => self.lc_terminal.as_deref(),
            Some(program) => Some(program),
        };
        match program {
            Some("iTerm.app" | "iTerm2") => TerminalName::Iterm2,
            Some("WezTerm") => TerminalName::WezTerm,
            Some("ghostty" | "Ghostty") => TerminalName::Ghostty,
            Some("kitty") => TerminalName::Kitty,
            Some("WarpTerminal") => TerminalName::Warp,
            Some("Apple_Terminal") => TerminalName::AppleTerminal,
            Some("vscode") => TerminalName::VsCode,
            _ => match self.term.as_deref() {
                Some(term) if term.contains("foot") => TerminalName::Foot,
                Some(term) if term.contains("rxvt") => TerminalName::Rxvt,
                Some(term) if term.contains("kitty") => TerminalName::Kitty,
                Some(term) if term.contains("ghostty") => TerminalName::Ghostty,
                _ => TerminalName::Unknown,
            },
        }
    }

    fn multiplexed(&self) -> bool {
        self.tmux || self.screen
    }

    /// Terminals known to implement CSI 1004. kloop was launched from one of
    /// them, so it starts focused; without this assumption the first finished
    /// turn would alert a user who never left the window (focus reporting has
    /// no initial "gained" event). Unknown terminals stay `None`, which the app
    /// treats as unfocused.
    pub(crate) fn reports_focus(&self) -> bool {
        // tmux only forwards focus events with `focus-events on`; without that
        // the assumption would suppress every alert, so a multiplexed session
        // stays unknown (the app's notify-on-unknown default).
        !self.multiplexed()
            && matches!(
                self.name(),
                TerminalName::Iterm2
                    | TerminalName::WezTerm
                    | TerminalName::Kitty
                    | TerminalName::Ghostty
            )
    }

    /// VTE below 0.54 printed unknown OSC sequences instead of ignoring them.
    fn vte_accepts_unknown_osc(&self) -> bool {
        self.vte_version.is_none_or(|version| version >= 5400)
    }
}

async fn tmux_allows_hidden_passthrough(pane: &str) -> bool {
    // Query the pane's effective option, including inherited settings. Only
    // `all` works when the user has switched to another tmux window.
    let mut command = tokio::process::Command::new("tmux");
    command
        .args(["show-options", "-Apv", "-t", pane, "allow-passthrough"])
        .kill_on_drop(true);
    matches!(
        tokio::time::timeout(std::time::Duration::from_millis(250), command.output()).await,
        Ok(Ok(output)) if output.status.success() && output.stdout.trim_ascii() == b"all"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalName {
    Iterm2,
    WezTerm,
    Ghostty,
    Kitty,
    Warp,
    Foot,
    Rxvt,
    AppleTerminal,
    VsCode,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Bell,
    Osc9,
    Osc99,
    Osc777,
    Off,
}

fn resolve_method(method: NotificationMethod, env: &TerminalEnv) -> Method {
    match method {
        NotificationMethod::Auto if env.tmux && !env.tmux_passthrough_all => Method::Bell,
        NotificationMethod::Auto => match env.name() {
            TerminalName::Iterm2 | TerminalName::WezTerm | TerminalName::Warp => Method::Osc9,
            TerminalName::Kitty => Method::Osc99,
            TerminalName::Ghostty | TerminalName::Foot | TerminalName::Rxvt => Method::Osc777,
            TerminalName::AppleTerminal | TerminalName::VsCode | TerminalName::Unknown => {
                Method::Bell
            }
        },
        NotificationMethod::Bell => Method::Bell,
        NotificationMethod::Osc9 => Method::Osc9,
        NotificationMethod::Osc99 => Method::Osc99,
        NotificationMethod::Osc777 => Method::Osc777,
        NotificationMethod::Off => Method::Off,
    }
}

/// Writes the attention signal. A closed or failed stdout is ignored: the UI
/// loop is the only writer and a terminal that cannot take a notification has
/// not made the turn any less finished.
pub(crate) struct Notifier {
    method: Method,
    tmux: bool,
    /// Kitty groups one notification's chunks by id and replaces a notification
    /// with the same id across panes, so two kloop sessions must not share one.
    id: u32,
}

impl Notifier {
    pub(crate) fn new(method: NotificationMethod, env: &TerminalEnv) -> Self {
        Self {
            method: resolve_method(method, env),
            tmux: env.tmux,
            id: std::process::id(),
        }
    }

    pub(crate) fn notify(&self, notification: &Notification) {
        let sequence =
            encode_notification(self.method, &notification.message(), self.tmux, self.id);
        if !sequence.is_empty() {
            write_stdout(&sequence);
        }
    }
}

/// The exact bytes for one notification, including the tmux wrapper. Kept
/// separate from the writer so the wire format is testable.
fn encode_notification(method: Method, message: &str, tmux: bool, id: u32) -> String {
    let sequence = match method {
        Method::Off => return String::new(),
        Method::Bell => "\x07".to_string(),
        Method::Osc9 => format!("\x1b]9;{}\x07", sanitize(message, /*osc777*/ false)),
        // Kitty splits one notification into chunks sharing an id; `d=0`
        // opens the title, `d=1:a=focus` closes the group and focuses on click.
        Method::Osc99 => format!(
            "\x1b]99;i={id}:d=0:p=title;kloop\x1b\\\
             \x1b]99;i={id}:p=body;{}\x1b\\\
             \x1b]99;i={id}:d=1:a=focus;\x1b\\",
            sanitize(message, /*osc777*/ false)
        ),
        Method::Osc777 => format!(
            "\x1b]777;notify;kloop;{}\x1b\\",
            sanitize(message, /*osc777*/ true)
        ),
    };
    if tmux && method != Method::Bell {
        // tmux requires doubled ESC bytes inside DCS passthrough.
        format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
    } else {
        sequence
    }
}

/// OSC 777 delimit fields with `;`, and both protocols end on control bytes.
fn sanitize(message: &str, osc777: bool) -> String {
    message
        .chars()
        .map(|character| match character {
            ';' if osc777 => '；',
            character if character.is_control() => ' ',
            character => character,
        })
        .collect()
}

/// Emits tab status and remembers what it last sent, so a redraw-only loop
/// iteration writes nothing.
pub(crate) struct ProgramStatusWriter<W: std::io::Write = std::io::Stdout> {
    out: W,
    enabled: bool,
    iterm: bool,
    osc7501: bool,
    last: Option<ProgramStatus>,
}

impl ProgramStatusWriter {
    pub(crate) fn from_env(enabled: bool, env: &TerminalEnv) -> Self {
        Self::new(
            std::io::stdout(),
            enabled,
            env,
            std::io::stdout().is_terminal(),
        )
    }
}

impl<W: std::io::Write> ProgramStatusWriter<W> {
    fn new(out: W, enabled: bool, env: &TerminalEnv, is_terminal: bool) -> Self {
        // iTerm2 renders 21337 itself, but only on a direct session: through a
        // multiplexer it would paint the wrong tab on the outer terminal. 7501
        // is the cross-terminal shape and is sent even through a multiplexer,
        // which may implement or forward it.
        let iterm = env.name() == TerminalName::Iterm2 && !env.multiplexed();
        let osc7501 = env.vte_accepts_unknown_osc();
        Self {
            out,
            enabled: enabled && is_terminal && (iterm || osc7501),
            iterm,
            osc7501,
            last: None,
        }
    }

    pub(crate) fn set(&mut self, status: ProgramStatus) {
        if !self.enabled || self.last == Some(status) {
            return;
        }
        let sequence = if status == ProgramStatus::Idle {
            if self.last.is_none() {
                return;
            }
            self.last = None;
            encode_clear_status(self.iterm, self.osc7501)
        } else {
            self.last = Some(status);
            encode_status(status, self.iterm, self.osc7501)
        };
        let _ = self.out.write_all(sequence.as_bytes());
        let _ = self.out.flush();
    }

    pub(crate) fn clear(&mut self) {
        self.set(ProgramStatus::Idle);
    }
}

fn encode_status(status: ProgramStatus, iterm: bool, osc7501: bool) -> String {
    let (label, color, state, kind) = match status {
        ProgramStatus::Idle => return encode_clear_status(iterm, osc7501),
        ProgramStatus::Working => ("Working", "#ff9500", "working", None),
        ProgramStatus::Waiting(WaitingKind::Approval) => {
            ("Waiting", "#5f87ff", "blocked", Some("permission"))
        }
        ProgramStatus::Waiting(WaitingKind::Question) => {
            ("Waiting", "#5f87ff", "blocked", Some("question"))
        }
        ProgramStatus::Done => ("Done", "#00d75f", "done", None),
        ProgramStatus::Error => ("Error", "#ff5f5f", "error", None),
    };
    let mut sequence = String::new();
    if iterm {
        sequence.push_str(&format!(
            "\x1b]21337;status={label};indicator={color};status-color=;detail=\x07"
        ));
    }
    if osc7501 {
        sequence.push_str(&format!("\x1b]7501;state={state}:app=kloop"));
        if let Some(kind) = kind {
            sequence.push_str(&format!(":kind={kind}"));
        }
        sequence.push_str("\x1b\\");
    }
    sequence
}

fn encode_clear_status(iterm: bool, osc7501: bool) -> String {
    let mut sequence = String::new();
    if iterm {
        sequence.push_str("\x1b]21337;status=;indicator=;status-color=;detail=\x07");
    }
    if osc7501 {
        sequence.push_str("\x1b]7501;state=clear\x1b\\");
    }
    sequence
}

fn write_stdout(sequence: &str) {
    let mut out = std::io::stdout();
    let _ = out.write_all(sequence.as_bytes());
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(term_program: Option<&str>, term: Option<&str>) -> TerminalEnv {
        TerminalEnv {
            term_program: term_program.map(str::to_string),
            term: term.map(str::to_string),
            ..TerminalEnv::default()
        }
    }

    #[test]
    fn auto_picks_osc9_for_terminal_programs_that_show_it() {
        for program in ["iTerm.app", "WezTerm", "WarpTerminal"] {
            assert_eq!(
                resolve_method(NotificationMethod::Auto, &env(Some(program), None)),
                Method::Osc9,
                "{program}"
            );
        }
    }

    #[test]
    fn auto_picks_osc99_for_kitty_and_osc777_for_ghostty_foot_and_urxvt() {
        assert_eq!(
            resolve_method(NotificationMethod::Auto, &env(Some("kitty"), None)),
            Method::Osc99
        );
        assert_eq!(
            resolve_method(NotificationMethod::Auto, &env(None, Some("xterm-kitty"))),
            Method::Osc99
        );
        for (program, term) in [
            (Some("ghostty"), None),
            (None, Some("xterm-ghostty")),
            (None, Some("foot")),
            (None, Some("rxvt-unicode-256color")),
        ] {
            assert_eq!(
                resolve_method(NotificationMethod::Auto, &env(program, term)),
                Method::Osc777
            );
        }
    }

    #[test]
    fn known_focus_reporting_terminals_start_focused() {
        for program in ["iTerm.app", "WezTerm", "kitty", "ghostty"] {
            assert!(env(Some(program), None).reports_focus(), "{program}");
        }
        for program in ["Apple_Terminal", "vscode"] {
            assert!(!env(Some(program), None).reports_focus(), "{program}");
        }
        assert!(!env(None, Some("xterm-256color")).reports_focus());
        let mut multiplexed = env(Some("iTerm.app"), None);
        multiplexed.tmux = true;
        assert!(!multiplexed.reports_focus());
    }

    #[test]
    fn auto_uses_lc_terminal_when_term_program_is_absent_and_bells_otherwise() {
        let lc_iterm = TerminalEnv {
            lc_terminal: Some("iTerm.app".into()),
            ..TerminalEnv::default()
        };
        assert_eq!(
            resolve_method(NotificationMethod::Auto, &lc_iterm),
            Method::Osc9
        );
        for (program, term) in [
            (Some("Apple_Terminal"), None),
            (Some("vscode"), None),
            (None, Some("xterm-256color")),
            (None, None),
        ] {
            assert_eq!(
                resolve_method(NotificationMethod::Auto, &env(program, term)),
                Method::Bell
            );
        }
    }

    #[test]
    fn tmux_auto_uses_bell_until_hidden_panes_can_pass_osc() {
        let mut env = TerminalEnv {
            term_program: Some("tmux".into()),
            lc_terminal: Some("iTerm.app".into()),
            tmux: true,
            ..TerminalEnv::default()
        };
        assert_eq!(resolve_method(NotificationMethod::Auto, &env), Method::Bell);
        assert_eq!(resolve_method(NotificationMethod::Osc9, &env), Method::Osc9);
        env.tmux_passthrough_all = true;
        assert_eq!(resolve_method(NotificationMethod::Auto, &env), Method::Osc9);
    }

    #[test]
    fn explicit_methods_win_over_detection_and_off_emits_nothing() {
        let iterm = env(Some("iTerm.app"), None);
        assert_eq!(
            resolve_method(NotificationMethod::Bell, &iterm),
            Method::Bell
        );
        assert_eq!(
            resolve_method(NotificationMethod::Osc777, &iterm),
            Method::Osc777
        );
        assert_eq!(encode_notification(Method::Off, "done", false, 1), "");
    }

    #[test]
    fn osc_sequences_match_the_wire_format_and_tmux_wraps_the_esc() {
        assert_eq!(
            encode_notification(Method::Osc9, "Turn completed", false, 1),
            "\x1b]9;Turn completed\x07"
        );
        assert_eq!(
            encode_notification(Method::Osc99, "Turn completed", false, 1),
            "\x1b]99;i=1:d=0:p=title;kloop\x1b\\\
             \x1b]99;i=1:p=body;Turn completed\x1b\\\
             \x1b]99;i=1:d=1:a=focus;\x1b\\"
        );
        assert!(
            encode_notification(Method::Osc99, "x", false, 4242).contains("i=4242:"),
            "kitty id comes from the caller, not a constant"
        );
        assert_eq!(
            encode_notification(Method::Osc777, "Turn completed", false, 1),
            "\x1b]777;notify;kloop;Turn completed\x1b\\"
        );
        assert_eq!(
            encode_notification(Method::Osc9, "Turn completed", true, 1),
            "\x1bPtmux;\x1b\x1b]9;Turn completed\x07\x1b\\"
        );
        assert_eq!(
            encode_notification(Method::Osc777, "Turn completed", true, 1),
            "\x1bPtmux;\x1b\x1b]777;notify;kloop;Turn completed\x1b\x1b\\\x1b\\"
        );
        // BEL is a single control byte the multiplexer forwards by itself.
        assert_eq!(
            encode_notification(Method::Bell, "ignored", true, 1),
            "\x07"
        );
    }

    #[test]
    fn notification_text_keeps_control_bytes_out() {
        assert_eq!(
            encode_notification(Method::Osc9, "done\x07\x1b[31m", false, 1),
            "\x1b]9;done  [31m\x07"
        );
        assert_eq!(
            encode_notification(Method::Osc777, "a;b", false, 1),
            "\x1b]777;notify;kloop;a；b\x1b\\"
        );
    }

    #[test]
    fn notification_messages_name_the_category_not_the_subject() {
        assert_eq!(
            Notification::Approval {
                title: Some("Bash command".into())
            }
            .message(),
            "Waiting for approval: Bash command"
        );
        assert_eq!(
            Notification::Approval { title: None }.message(),
            "Waiting for approval"
        );
        assert_eq!(Notification::Question.message(), "Waiting for your answer");
        assert_eq!(Notification::TurnCompleted.message(), "Turn completed");
        assert_eq!(Notification::TurnFailed.message(), "Turn failed");
        assert_eq!(
            Notification::MaxRounds.message(),
            "Stopped: max rounds reached"
        );
    }

    fn writer(iterm: bool, osc7501: bool) -> ProgramStatusWriter<Vec<u8>> {
        let env = if iterm {
            env(Some("iTerm.app"), None)
        } else {
            env(None, Some("xterm-256color"))
        };
        let mut writer = ProgramStatusWriter::new(Vec::new(), true, &env, true);
        writer.iterm = iterm;
        writer.osc7501 = osc7501;
        writer.enabled = iterm || osc7501;
        writer
    }

    #[test]
    fn status_sequences_carry_label_color_and_blocking_kind() {
        assert_eq!(
            encode_status(ProgramStatus::Working, true, true),
            "\x1b]21337;status=Working;indicator=#ff9500;status-color=;detail=\x07\
             \x1b]7501;state=working:app=kloop\x1b\\"
        );
        assert_eq!(
            encode_status(ProgramStatus::Waiting(WaitingKind::Approval), true, true),
            "\x1b]21337;status=Waiting;indicator=#5f87ff;status-color=;detail=\x07\
             \x1b]7501;state=blocked:app=kloop:kind=permission\x1b\\"
        );
        assert_eq!(
            encode_status(ProgramStatus::Waiting(WaitingKind::Question), false, true),
            "\x1b]7501;state=blocked:app=kloop:kind=question\x1b\\"
        );
        assert_eq!(
            encode_status(ProgramStatus::Done, true, false),
            "\x1b]21337;status=Done;indicator=#00d75f;status-color=;detail=\x07"
        );
        assert_eq!(
            encode_status(ProgramStatus::Error, false, true),
            "\x1b]7501;state=error:app=kloop\x1b\\"
        );
    }

    #[test]
    fn clear_clears_both_surfaces() {
        assert_eq!(
            encode_clear_status(true, true),
            "\x1b]21337;status=;indicator=;status-color=;detail=\x07\
             \x1b]7501;state=clear\x1b\\"
        );
        assert_eq!(
            encode_clear_status(false, true),
            "\x1b]7501;state=clear\x1b\\"
        );
    }

    #[test]
    fn iterm_status_is_direct_only_while_7501_survives_a_multiplexer() {
        let mut multiplexed = env(Some("iTerm.app"), None);
        multiplexed.tmux = true;
        let mut writer = ProgramStatusWriter::new(Vec::new(), true, &multiplexed, true);
        writer.set(ProgramStatus::Working);
        let text = String::from_utf8(writer.out).unwrap();
        assert!(!text.contains("21337"), "21337 would paint the outer tab");
        assert!(text.contains("\x1b]7501;state=working:app=kloop\x1b\\"));
    }

    #[test]
    fn writer_emits_only_on_change_and_clears_once() {
        let mut writer = writer(true, true);
        writer.set(ProgramStatus::Working);
        let working = writer.out.clone();
        writer.set(ProgramStatus::Working);
        assert_eq!(writer.out, working, "a repeat status writes nothing");

        writer.set(ProgramStatus::Done);
        assert!(writer.out.ends_with(b"state=done:app=kloop\x1b\\"));

        writer.clear();
        let cleared = writer.out.clone();
        assert!(cleared.ends_with(b"state=clear\x1b\\"));
        writer.clear();
        assert_eq!(writer.out, cleared, "already cleared writes nothing again");
    }

    #[test]
    fn idle_at_startup_writes_nothing() {
        let mut writer = writer(true, true);
        writer.set(ProgramStatus::Idle);
        assert!(writer.out.is_empty());
    }
}
