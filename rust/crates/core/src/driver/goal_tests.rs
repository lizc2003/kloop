//! `/goal` through the driver: real check commands in a temp directory, a
//! scripted model, and the same wake loop a front-end runs.

use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::Injected;
use kloop_protocol::Role;
use kloop_protocol::Usage;
use kloop_provider::MockRequest;
use kloop_provider::MockTurn;
use kloop_provider::Provider;
use kloop_provider::ProviderFailure;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent::EndReason;
use crate::agent::Ui;
use crate::config::Config;
use crate::driver::CommandReport;
use crate::driver::Input;
use crate::driver::Report;
use crate::driver::SessionDriver;
use crate::event::Event;
use crate::event::GoalEnd;
use crate::event::GoalUpdate;
use crate::event::PausedBy;
use crate::history::History;
use crate::inbox::InboxItem;
use crate::permissions::ApprovalScope;
use crate::permissions::Approver;
use crate::permissions::ConfirmRequest;
use crate::permissions::Decision;
use crate::permissions::Mode;
use crate::permissions::PermissionRules;
use crate::permissions::Permissions;
use crate::tools::testutil::TestConfig;
use crate::usage::UsageOperation;

/// Fails until it has run `$1` times; `runs` holds one line per run.
const COUNTING_CHECK: &str = "echo x >> runs; [ $(wc -l < runs) -ge";

#[derive(Default)]
struct Notes(Mutex<Vec<String>>, Mutex<Vec<GoalUpdate>>);

impl Ui for Notes {
    fn emit(&self, event: &Event) {
        if let Event::Note(note) = event {
            self.0.lock().unwrap().push(note.clone());
        }
        if let Event::GoalUpdated(update) = event {
            self.1.lock().unwrap().push(update.clone());
        }
    }
}

struct Session {
    driver: SessionDriver,
    notes: Arc<Notes>,
    ui: Arc<dyn Ui>,
    seen: Arc<Mutex<Vec<MockRequest>>>,
    dir: PathBuf,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Session {
    fn new(turns: Vec<MockTurn>) -> Self {
        Self::with(turns, |_, _| {})
    }

    fn with(turns: Vec<MockTurn>, adjust: impl FnOnce(&mut Config, &Path)) -> Self {
        let dir = std::env::temp_dir().join(crate::resource_id::fresh("kloop-goal-").unwrap());
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let (provider, seen) = Provider::mock_recording(turns);
        let base = TestConfig::new("goal")
            .provider(provider)
            .dirs(&dir)
            .build();
        let mut cfg = (*base).clone();
        cfg.cwd = dir.clone();
        adjust(&mut cfg, &dir);
        let history = History::new(cfg.offload_dir.clone());
        let notes = Arc::new(Notes::default());
        Self {
            driver: SessionDriver::new(Arc::new(cfg), history, Vec::new()).unwrap(),
            ui: notes.clone(),
            notes,
            seen,
            dir,
        }
    }

    /// One that writes a session file, for [`Self::reopen`].
    fn saved(turns: Vec<MockTurn>, adjust: impl FnOnce(&mut Config, &Path)) -> Self {
        const ID: &str = "20260101-000000";
        let mut session = Self::with(turns, |cfg, dir| {
            adjust(cfg, dir);
            cfg.bind_session(ID.into()).unwrap();
        });
        let route = &session.driver.cfg.provider_route;
        let rollout = crate::rollout::Rollout::new_with_initial_route(
            crate::rollout::session_path(&session.dir, ID),
            route,
        )
        .unwrap();
        session.driver.history.attach_rollout(rollout);
        session
    }

    fn file(&self) -> PathBuf {
        self.driver.history.rollout_path().unwrap().to_path_buf()
    }

    /// What quitting and `--resume` do to the driver: the file is all that is left.
    fn reopen(&mut self) {
        let file = self.file();
        let mut cfg = (*self.driver.cfg).clone();
        cfg.inbox = Arc::default();
        let offload = cfg.offload_dir.clone();
        // Dropping the old history gives up its lease on the file.
        self.driver.history = History::new(offload.clone());
        let resumed = crate::rollout::resume_session(&file).unwrap();
        let history = History::resume(offload, resumed);
        self.driver = SessionDriver::new(Arc::new(cfg), history, Vec::new()).unwrap();
    }

    async fn dispatch(&mut self, input: Input) -> Report {
        let cancel = CancellationToken::new();
        tokio::time::timeout(
            Duration::from_secs(20),
            self.driver.dispatch(input, &self.ui, &cancel),
        )
        .await
        .expect("the operation hung")
    }

    async fn command(&mut self, line: &str) -> CommandReport {
        match self.dispatch(Input::Command { line: line.into() }).await {
            Report::Command(command) => command,
            Report::Turn(_) => panic!("a command input reports a command"),
        }
    }

    async fn say(&mut self, text: &str) -> Report {
        self.dispatch(Input::Message {
            text: text.into(),
            images: Vec::new(),
        })
        .await
    }

    /// What an idle front-end does: a delivery turn for as long as one is owed.
    async fn wake_until_idle(&mut self) -> usize {
        let mut wakes = 0;
        while !self.driver.cfg().inbox.is_empty() {
            wakes += 1;
            assert!(wakes < 20, "the goal never settled: {:?}", self.notes());
            self.dispatch(Input::Wake).await;
        }
        wakes
    }

    fn notes(&self) -> Vec<String> {
        self.notes.0.lock().unwrap().clone()
    }

    /// What front-ends were told about the goal since this was last asked.
    fn updates(&self) -> Vec<GoalUpdate> {
        std::mem::take(&mut self.notes.1.lock().unwrap())
    }

    fn last_note(&self) -> String {
        self.notes().last().cloned().unwrap_or_default()
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// How often a check that appends to `runs` has run.
    fn runs(&self) -> usize {
        std::fs::read_to_string(self.dir.join("runs")).map_or(0, |text| text.lines().count())
    }

    fn continuations(&self) -> Vec<u32> {
        self.driver
            .history()
            .messages()
            .iter()
            .filter_map(|message| match message.injected {
                Some(Injected::Goal { turn }) => Some(turn),
                _ => None,
            })
            .collect()
    }

    async fn assert_paused(&mut self, why: &str) {
        let note = self.last_note();
        assert!(
            note.starts_with("goal paused") && note.contains(why),
            "{note}"
        );
        assert!(self.driver.cfg().inbox.is_empty(), "nothing may restart it");
        let status = self.command("/goal").await.output;
        assert!(status.contains("state: paused"), "{status}");
    }
}

fn active(goal: &str, turn: u32) -> GoalUpdate {
    GoalUpdate::Active {
        goal: goal.into(),
        turn,
        max_turns: None,
    }
}

fn paused(goal: &str, turns: u32, by: PausedBy) -> GoalUpdate {
    GoalUpdate::Paused {
        goal: goal.into(),
        turns,
        by,
    }
}

fn says(text: &str) -> MockTurn {
    MockTurn::Blocks(vec![AssistantBlock::Text { text: text.into() }])
}

fn calls(name: &str, input: serde_json::Value) -> MockTurn {
    MockTurn::Blocks(vec![AssistantBlock::ToolUse {
        id: crate::resource_id::fresh("call-").unwrap(),
        name: name.into(),
        input,
    }])
}

fn bash(command: &str) -> MockTurn {
    calls("bash", json!({ "command": command }))
}

/// `count` turns that each use a tool and then stop.
fn working_turns(count: usize) -> Vec<MockTurn> {
    (0..count)
        .flat_map(|_| [bash("ls"), says("done")])
        .collect()
}

/// What the judge answers. Its request takes the next scripted turn.
fn verdict(verdict: &str, reason: &str) -> MockTurn {
    says(&json!({ "verdict": verdict, "reason": reason }).to_string())
}

fn request_text(request: &MockRequest) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .map(|block| match block {
            ContentBlock::Text { text } => format!("{text}\n"),
            other => format!("{other:?}\n"),
        })
        .collect()
}

async fn wait_for(path: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never appeared", path.display()));
}

/// Answers from a script and records every question.
struct Asked {
    answers: Mutex<Vec<Decision>>,
    /// Description and grant of each.
    questions: Mutex<Vec<(String, String)>>,
}

impl Asked {
    fn new(answers: Vec<Decision>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            questions: Mutex::default(),
        })
    }

    fn count(&self) -> usize {
        self.questions.lock().unwrap().len()
    }
}

impl Approver for Asked {
    fn confirm(
        &self,
        request: ConfirmRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send + '_>> {
        Box::pin(async move {
            self.questions
                .lock()
                .unwrap()
                .push((request.description.clone(), format!("{:?}", request.grant)));
            let mut answers = self.answers.lock().unwrap();
            assert!(!answers.is_empty(), "unexpected question: {request:?}");
            answers.remove(0)
        })
    }
}

fn manual(dir: &Path, asked: &Arc<Asked>, deny: &[&str]) -> Arc<Permissions> {
    let rules = PermissionRules {
        deny: deny.iter().map(ToString::to_string).collect(),
        ..Default::default()
    };
    Arc::new(
        Permissions::new(Mode::Manual, &rules, dir.to_path_buf(), Some(asked.clone())).unwrap(),
    )
}

#[tokio::test]
async fn a_failing_check_starts_turns_until_it_passes() {
    let mut session = Session::new(working_turns(3));
    // Run 1 is the one that sets the goal; runs 2 and 3 fail, run 4 passes.
    let report = session
        .command(&format!("/goal --check '{COUNTING_CHECK} 4 ]' fix it"))
        .await;
    assert_eq!(report.output, "");
    assert_eq!(report.turn.unwrap().outcome.reason, EndReason::Completed);

    assert_eq!(session.wake_until_idle().await, 2);
    assert_eq!(session.runs(), 4);
    assert_eq!(session.continuations(), [2, 3]);
    assert_eq!(
        session.updates(),
        [
            active("fix it", 1),
            active("fix it", 2),
            active("fix it", 3),
            GoalUpdate::Ended(GoalEnd::Met),
        ]
    );
    assert_eq!(
        session.driver.history().messages()[0],
        kloop_protocol::Message::user_text("fix it"),
        "the goal opens the first turn as the user's own message"
    );
    let notes = session.notes();
    assert_eq!(notes.len(), 4, "{notes:?}");
    assert!(notes[0].starts_with("goal set: "), "{notes:?}");
    assert!(
        notes[1].starts_with("goal not met after 1 turn, continuing: "),
        "{notes:?}"
    );
    assert!(
        notes[2].starts_with("goal not met after 2 turns, continuing: "),
        "{notes:?}"
    );
    assert!(
        notes[3].starts_with("goal met after 3 turns: "),
        "{notes:?}"
    );
    assert!(
        session
            .command("/goal")
            .await
            .output
            .starts_with("no goal is set")
    );
}

#[tokio::test]
async fn a_continuation_carries_the_goal_and_the_end_of_the_output() {
    let mut session = Session::new(working_turns(2));
    session
        .command(
            "/goal --max-turns 2 --check 'seq 1 9000; echo FIRST-ERROR >&2; exit 3' keep all assertions",
        )
        .await;
    let [InboxItem::Goal { turn: 2, text }] = &session.driver.cfg().inbox.drain()[..] else {
        panic!("one continuation is queued");
    };
    for part in [
        "[goal turn 2 of at most 2]",
        "Goal:\nkeep all assertions\n",
        "Check command: seq 1 9000;",
        "Result: exit status 3.",
        "[... earlier output omitted ...]",
        "8999\n9000\nFIRST-ERROR\n</check_output>",
    ] {
        assert!(text.contains(part), "missing {part:?} in {text}");
    }
    assert!(!text.contains("\n1\n2\n3\n"), "the head is dropped");
    assert!(text.len() < 10_000, "{}", text.len());
}

#[tokio::test]
async fn a_check_that_cannot_judge_sets_nothing() {
    let asked = Asked::new(vec![Decision::Deny, Decision::Stop]);
    for (check, manual_mode, expected) in [
        ("true", false, "already passes"),
        ("no-such-command-here", false, "exit status 127"),
        ("sh check.sh", true, "could not run"),
        ("sh check.sh", true, "you did not allow it"),
    ] {
        let mut session = Session::with(Vec::new(), |cfg, dir| {
            if manual_mode {
                cfg.permissions = manual(dir, &asked, &[]);
            }
        });
        let report = session
            .command(&format!("/goal --check '{check}' go"))
            .await;
        assert!(
            report.output.starts_with("goal not set: ") && report.output.contains(expected),
            "{check}: {}",
            report.output
        );
        assert!(report.turn.is_none(), "{check}");
        assert_eq!(session.requests(), 0, "{check}");
        assert!(
            session
                .command("/goal")
                .await
                .output
                .starts_with("no goal is set")
        );
    }
    assert_eq!(asked.count(), 2);
}

#[tokio::test]
async fn a_turn_that_does_not_complete_pauses_the_goal_without_checking() {
    let stop = Asked::new(vec![Decision::Allow(ApprovalScope::Once), Decision::Stop]);
    let script = "/goal --check 'sh check.sh' go";
    let write_check = |dir: &Path| {
        std::fs::write(dir.join("check.sh"), "echo x >> runs; exit 1\n").unwrap();
    };

    let mut stopped = Session::with(vec![bash("touch elsewhere")], |cfg, dir| {
        write_check(dir);
        cfg.permissions = manual(dir, &stop, &[]);
    });
    stopped.command(script).await;
    assert_eq!(stopped.runs(), 1);
    stopped.assert_paused("you answered No").await;
    assert_eq!(
        stopped.updates(),
        [active("go", 1), paused("go", 0, PausedBy::User)]
    );

    let mut limited = Session::with(vec![bash("ls")], |cfg, dir| {
        write_check(dir);
        cfg.max_rounds = Some(1);
    });
    limited.command(script).await;
    assert_eq!(limited.runs(), 1);
    limited.assert_paused("round limit").await;
    assert_eq!(
        limited.updates(),
        [active("go", 1), paused("go", 0, PausedBy::Kloop)]
    );

    let mut failed = Session::with(
        vec![MockTurn::Failure(ProviderFailure::protocol("bad frame"))],
        |_, dir| write_check(dir),
    );
    failed.command(script).await;
    assert_eq!(failed.runs(), 1);
    failed.assert_paused("bad frame").await;

    // A paused goal leaves an ordinary message alone.
    failed.say("just this").await;
    assert_eq!(failed.runs(), 1);
    failed.assert_paused("bad frame").await;
}

/// Interrupting a turn that a continuation started must not leave that
/// continuation, or a new one, to start the next turn by itself.
#[tokio::test]
async fn an_interrupted_goal_turn_stays_interrupted() {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (_release_tx, release_rx) = tokio::sync::oneshot::channel();
    let mut turns = working_turns(1);
    turns.push(MockTurn::Gate {
        started: started_tx,
        release: release_rx,
        blocks: Vec::new(),
    });
    let mut session = Session::new(turns);
    session.command("/goal --check false go").await;
    let cancel = CancellationToken::new();
    let ui = Arc::clone(&session.ui);
    let (report, ()) = tokio::join!(session.driver.dispatch(Input::Wake, &ui, &cancel), async {
        started_rx.await.unwrap();
        cancel.cancel();
    });
    assert_eq!(report.reason(), EndReason::Aborted);
    session.assert_paused("interrupted").await;

    // Interrupted before the turn even read its continuation.
    let mut session = Session::new(working_turns(1));
    session.command("/goal --check false go").await;
    assert!(!session.driver.cfg().inbox.is_empty());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let ui = Arc::clone(&session.ui);
    session.driver.dispatch(Input::Wake, &ui, &cancel).await;
    assert_eq!(session.continuations(), [0; 0]);
    session.assert_paused("interrupted").await;
}

#[tokio::test]
async fn interrupting_the_check_kills_it_and_pauses() {
    let mut session = Session::new(vec![bash("touch slow"), says("done")]);
    let cancel = CancellationToken::new();
    let ui = Arc::clone(&session.ui);
    let pid_file = session.dir.join("pid");
    let (report, ()) = tokio::join!(
        session.driver.dispatch(
            Input::Command {
                line: "/goal --check '[ -e slow ] || exit 1; echo $$ > pid.tmp; mv pid.tmp pid; sleep 60' go"
                    .into(),
            },
            &ui,
            &cancel,
        ),
        async {
            wait_for(&pid_file).await;
            cancel.cancel();
        }
    );
    // The turn itself had completed; only the goal is paused.
    assert_eq!(report.reason(), EndReason::Completed);
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only asks whether the process exists.
    let alive = || unsafe { libc::kill(pid, 0) } == 0;
    tokio::time::timeout(Duration::from_secs(5), async {
        while alive() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the check outlived the interrupt");
    session.assert_paused("the check was interrupted").await;
    assert_eq!(
        session.updates(),
        [active("go", 1), paused("go", 1, PausedBy::User)]
    );
}

/// The command has exited, but a process that left its group holds the output
/// open, so the check is still collecting it when the interrupt arrives.
#[tokio::test]
async fn an_interrupt_after_the_check_exited_starts_no_turn() {
    let mut session = Session::new(vec![bash("touch slow"), says("done")]);
    let cancel = CancellationToken::new();
    let ui = Arc::clone(&session.ui);
    let exiting = session.dir.join("exiting");
    // macOS has no `setsid` command.
    let holder =
        r#"python3 -c "import os, time; os.setsid(); open(\"held\", \"w\"); time.sleep(5)" &"#;
    let line = format!(
        "/goal --check '[ -e slow ] || exit 1; {holder} until [ -e held ]; do sleep 0.02; done; \
         touch exiting; exit 1' go"
    );
    tokio::join!(
        session
            .driver
            .dispatch(Input::Command { line }, &ui, &cancel),
        async {
            wait_for(&exiting).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        }
    );
    session.assert_paused("before its next turn").await;
    assert_eq!(
        session.updates(),
        [active("go", 1), paused("go", 1, PausedBy::User)]
    );
}

/// The user may quit right after this, so the next turn is too late to say it.
#[tokio::test]
async fn a_goal_that_could_not_be_saved_says_so_at_once() {
    let mut session = Session::saved(
        vec![bash("ls"), says("half"), verdict("not_met", "more to do")],
        |_, _| {},
    );
    session.command("/goal go").await;
    session.driver.history.inject_append_failure();
    assert_eq!(session.command("/goal clear").await.output, "goal cleared");
    let note = session.last_note();
    assert!(note.contains("session persistence failed"), "{note}");
}

/// A background program that ends once `go` exists.
fn background_program() -> MockTurn {
    calls(
        "run_program",
        json!({
            "source": "return await tools.bash({ command: 'until [ -e go ]; do sleep 0.02; done' });",
            "description": "wait",
            "background": true
        }),
    )
}

/// Every turn could start another background job, and each result would start
/// another turn of the goal. At the limit the goal pauses instead; the result
/// still gets the one ordinary turn it gets in any session.
#[tokio::test]
async fn background_work_does_not_outrun_the_turn_limit() {
    let mut session = Session::new(vec![
        background_program(),
        says("waiting for it"),
        says("it is done"),
    ]);
    session
        .command("/goal --check false --max-turns 1 go")
        .await;
    session.assert_paused("--max-turns limit").await;

    std::fs::write(session.dir.join("go"), "").unwrap();
    let mut activity = session.driver.cfg().inbox.subscribe_activity();
    tokio::time::timeout(Duration::from_secs(10), async {
        while session.driver.cfg().inbox.is_empty() {
            activity.changed().await.unwrap();
        }
    })
    .await
    .expect("the program never delivered");
    session.updates();
    assert_eq!(session.wake_until_idle().await, 1);
    assert_eq!(session.requests(), 3);
    assert_eq!(session.updates(), [], "that turn is not the goal's");
    assert_eq!(
        session.driver.goal(),
        Some(paused("go", 1, PausedBy::Kloop))
    );
}

/// The turn itself had completed, and background work would start the next one.
#[tokio::test]
async fn an_interrupt_during_the_post_turn_hook_pauses_a_waiting_goal() {
    let mut session = Session::with(
        vec![background_program(), says("waiting for it")],
        |cfg, dir| {
            let dir = dir.display();
            let script =
                format!("touch '{dir}/hooked'; until [ -e '{dir}/release' ]; do sleep 0.02; done");
            cfg.hooks = Arc::new(crate::hooks::Hooks {
                defs: vec![crate::hooks::HookDef {
                    event: crate::hooks::HookEvent::PostTurn,
                    command: crate::hooks::test_shell_command(&script),
                    matcher: None,
                    timeout_ms: crate::hooks::DEFAULT_TIMEOUT_MS,
                }],
            });
        },
    );
    let cancel = CancellationToken::new();
    let ui = Arc::clone(&session.ui);
    let (hooked, release) = (session.dir.join("hooked"), session.dir.join("release"));
    let (report, ()) = tokio::join!(
        session.driver.dispatch(
            Input::Command {
                line: "/goal --check false go".into(),
            },
            &ui,
            &cancel,
        ),
        async {
            wait_for(&hooked).await;
            cancel.cancel();
            std::fs::write(&release, "").unwrap();
        }
    );
    assert_eq!(report.reason(), EndReason::Completed);
    session.assert_paused("the check was interrupted").await;
    assert_eq!(
        session.updates(),
        [active("go", 1), paused("go", 1, PausedBy::User)]
    );
    session
        .driver
        .cfg()
        .shutdown_background_work(&session.ui)
        .await;
}

#[tokio::test]
async fn limits_pause_the_goal_and_resume_starts_them_over() {
    let mut turns = working_turns(4);
    turns.extend([says("thinking"), says("still thinking")]);
    let mut session = Session::new(turns);
    session
        .command(&format!(
            "/goal --max-turns 2 --check '{COUNTING_CHECK} 99 ]' go"
        ))
        .await;
    assert_eq!(session.wake_until_idle().await, 1);
    session.assert_paused("--max-turns limit").await;
    assert_eq!(session.runs(), 3);

    // Resume asks the check first, then runs two more turns.
    let report = session.command("/goal resume").await;
    assert!(
        report.output.starts_with("goal not met"),
        "{}",
        report.output
    );
    assert_eq!(session.runs(), 4);
    assert_eq!(session.wake_until_idle().await, 2);
    session.assert_paused("--max-turns limit").await;

    let mut talking = Session::new(vec![says("I will"), says("I really will")]);
    talking.command("/goal --check false go").await;
    assert_eq!(talking.wake_until_idle().await, 1);
    talking.assert_paused("used no tools").await;
    assert_eq!(talking.requests(), 2);
}

#[tokio::test]
async fn resume_notices_a_goal_the_user_finished_by_hand() {
    let mut session = Session::new(vec![says("a"), says("b")]);
    session.command("/goal --check '[ -e done ]' go").await;
    session.wake_until_idle().await;
    session.assert_paused("used no tools").await;
    std::fs::write(session.dir.join("done"), "").unwrap();
    let report = session.command("/goal resume").await;
    assert!(report.output.starts_with("goal met"), "{}", report.output);
    assert!(session.driver.cfg().inbox.is_empty());
    assert_eq!(session.requests(), 2);
}

#[tokio::test]
async fn words_queued_during_the_check_come_before_the_continuation() {
    let mut session = Session::new(vec![bash("touch slow"), says("done")]);
    let ui = Arc::clone(&session.ui);
    let cancel = CancellationToken::new();
    let inbox = Arc::clone(&session.driver.cfg().inbox);
    let dir = session.dir.clone();
    tokio::join!(
        session.driver.dispatch(
            Input::Command {
                line: "/goal --check '[ -e slow ] || exit 1; touch checking; until [ -e go ]; do sleep 0.02; done; exit 1' go"
                    .into(),
            },
            &ui,
            &cancel,
        ),
        async {
            wait_for(&dir.join("checking")).await;
            inbox.push(InboxItem::steer("also the docs"));
            std::fs::write(dir.join("go"), "").unwrap();
        }
    );
    let queued = inbox.drain();
    assert!(
        matches!(
            &queued[..],
            [InboxItem::Steer { text, .. }, InboxItem::Goal { turn: 2, .. }] if text == "also the docs"
        ),
        "{queued:?}"
    );
}

/// The result of background work starts a turn of its own; checking before it
/// arrives would judge half-finished work.
#[tokio::test]
async fn a_background_program_defers_the_check_and_a_background_shell_does_not() {
    let mut session = Session::new(vec![
        calls(
            "run_program",
            json!({
                "source": "return await tools.bash({ command: 'until [ -e go ]; do sleep 0.02; done' });",
                "description": "wait",
                "background": true
            }),
        ),
        says("waiting for it"),
        bash("ls"),
        says("done"),
    ]);
    session
        .command(&format!("/goal --check '{COUNTING_CHECK} 2 ]' go"))
        .await;
    assert_eq!(session.runs(), 1, "only the check that set the goal ran");
    assert_eq!(session.updates(), [active("go", 1), active("go", 2)]);
    assert!(session.driver.cfg().inbox.is_empty());
    std::fs::write(session.dir.join("go"), "").unwrap();
    let mut activity = session.driver.cfg().inbox.subscribe_activity();
    tokio::time::timeout(Duration::from_secs(10), async {
        while session.driver.cfg().inbox.is_empty() {
            activity.changed().await.unwrap();
        }
    })
    .await
    .expect("the program never delivered");
    // `is_empty` flips before the registry lets go of the finished program.
    while session.driver.cfg().background_executions.running_count() > 0 {
        tokio::task::yield_now().await;
    }
    assert_eq!(session.wake_until_idle().await, 1);
    assert_eq!(session.runs(), 2);
    assert!(session.last_note().starts_with("goal met"));

    let mut serving = Session::new(vec![
        calls("bash", json!({ "command": "sleep 30", "background": true })),
        says("serving"),
    ]);
    serving.command("/goal --check false go").await;
    let queued = serving.driver.cfg().inbox.drain();
    let [InboxItem::Goal { text, .. }] = &queued[..] else {
        panic!("the shell must not defer the check: {queued:?}");
    };
    assert!(
        text.contains("Background commands still running: "),
        "{text}"
    );
    serving
        .driver
        .cfg()
        .shutdown_background_work(&serving.ui)
        .await;
}

#[tokio::test]
async fn one_answer_covers_the_check_for_that_goal_only_and_never_a_deny_rule() {
    let once = || Decision::Allow(ApprovalScope::Once);
    let asked = Asked::new(vec![once(), once(), once()]);
    let line = "/goal --check 'sh check.sh' go";
    let mut session = Session::with(working_turns(6), |cfg, dir| {
        std::fs::write(dir.join("check.sh"), "echo x >> runs; exit 1\n").unwrap();
        cfg.permissions = manual(dir, &asked, &[]);
    });
    session.command(line).await;
    session.dispatch(Input::Wake).await;
    assert_eq!((session.runs(), asked.count()), (3, 1));

    session.updates();
    assert_eq!(session.command("/goal clear").await.output, "goal cleared");
    assert_eq!(session.updates(), [GoalUpdate::Ended(GoalEnd::Cleared)]);
    assert!(
        session.driver.cfg().inbox.is_empty(),
        "its next turn goes too"
    );
    session.command(line).await;
    assert_eq!(
        (session.runs(), asked.count()),
        (5, 2),
        "a new goal asks again"
    );

    // The same text in another directory may run another script, even within
    // the same workspace.
    let elsewhere = session.dir.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("check.sh"), "echo x >> ../runs; exit 1\n").unwrap();
    let mut cfg = (**session.driver.cfg()).clone();
    cfg.cwd = elsewhere;
    session.driver.cfg = Arc::new(cfg);
    session.dispatch(Input::Wake).await;
    assert_eq!((session.runs(), asked.count()), (6, 3));

    // The consent answers questions; a deny rule never gets as far as one.
    let mut cfg = (**session.driver.cfg()).clone();
    cfg.permissions = manual(&session.dir, &asked, &["bash(sh *)"]);
    session.driver.cfg = Arc::new(cfg);
    session.dispatch(Input::Wake).await;
    assert_eq!((session.runs(), asked.count()), (6, 3));
    session.assert_paused("deny permission rule").await;
}

/// "Always confirm this" is the user's own rule, and a goal does not lift it.
#[tokio::test]
async fn an_ask_rule_asks_about_every_check() {
    assert_every_check_asks("bash(sh *)", "sh check.sh").await;
}

/// A command that is also a hazard is asked about as one, and the rule still
/// holds.
#[tokio::test]
async fn an_ask_rule_on_a_dangerous_check_asks_about_every_one() {
    assert_every_check_asks("bash(rm *)", "rm -rf scratch; sh check.sh").await;
}

async fn assert_every_check_asks(rule: &str, check: &str) {
    let once = Decision::Allow(ApprovalScope::Once);
    let asked = Asked::new(vec![once, once, Decision::Deny]);
    let mut session = Session::with(working_turns(2), |cfg, dir| {
        std::fs::write(dir.join("check.sh"), "echo x >> runs; exit 1\n").unwrap();
        let rules = PermissionRules {
            ask: vec![rule.into()],
            ..Default::default()
        };
        cfg.permissions = Arc::new(
            Permissions::new(Mode::Manual, &rules, dir.to_path_buf(), Some(asked.clone())).unwrap(),
        );
    });
    session
        .command(&format!("/goal --check '{check}' go"))
        .await;
    assert_eq!((session.runs(), asked.count()), (2, 2));
    assert_eq!(session.wake_until_idle().await, 1);
    assert_eq!((session.runs(), asked.count()), (2, 3));
    session.assert_paused("could not run").await;
}

#[tokio::test]
async fn a_new_goal_replaces_the_old_one_and_clear_starts_without_any() {
    let mut session = Session::new(working_turns(2));
    session.command("/goal --check false first").await;
    // Refused: the goal in force stays, with its next turn still queued.
    session.command("/goal --check true second").await;
    assert!(
        session
            .command("/goal")
            .await
            .output
            .starts_with("goal: first\n")
    );
    session.command("/goal --check false third").await;
    assert_eq!(
        session.continuations(),
        [0; 0],
        "the new goal's first turn must not read the old one's continuation"
    );
    let queued = session.driver.cfg().inbox.drain();
    let [InboxItem::Goal { text, .. }] = &queued[..] else {
        panic!("only the new goal continues: {queued:?}");
    };
    assert!(text.contains("Goal:\nthird\n"), "{text}");

    let ui = Arc::clone(&session.ui);
    session.updates();
    session.driver.start_fresh_session(&ui).await.unwrap();
    assert_eq!(session.updates(), [GoalUpdate::Ended(GoalEnd::Cleared)]);
    assert!(
        session
            .command("/goal")
            .await
            .output
            .starts_with("no goal is set")
    );
}

#[tokio::test]
async fn rewinding_pauses_the_goal_and_forgets_what_was_allowed() {
    let once = || Decision::Allow(ApprovalScope::Once);
    let asked = Asked::new(vec![once(), Decision::Deny, once()]);
    let mut session = Session::saved(working_turns(5), |cfg, dir| {
        std::fs::write(dir.join("check.sh"), "exit 1\n").unwrap();
        cfg.permissions = manual(dir, &asked, &[]);
    });
    let path = session.file();
    session.say("first").await;
    session.say("second").await;
    session.say("third").await;
    session.command("/goal --check 'sh check.sh' go").await;
    assert_eq!(asked.count(), 1);

    let cut = crate::rollout::fork_points(&path).unwrap()[1].seq;
    let ui = Arc::clone(&session.ui);
    session.updates();
    let report = session
        .driver
        .rewind(
            cut,
            crate::rewind::AbandonedBranch::Drop,
            &CancellationToken::new(),
            &ui,
        )
        .await
        .unwrap();
    let crate::driver::RewindReport::Rewound { notes, .. } = report else {
        panic!("the rewind was not cancelled");
    };
    assert!(
        notes
            .iter()
            .any(|note| note.contains("the session was rewound")),
        "{notes:?}"
    );
    assert!(session.driver.cfg().inbox.is_empty());
    assert_eq!(session.updates(), [paused("go", 1, PausedBy::User)]);
    assert_ne!(session.file(), path);
    session.reopen();
    assert_eq!(session.driver.goal(), Some(paused("go", 1, PausedBy::User)));
    let status = session.command("/goal").await.output;
    assert!(
        status.contains("last check: not run since the goal was set"),
        "what the abandoned turns showed does not count here: {status}"
    );
    // Rewinding a goal that is paused already is no news, but is saved too.
    let cut = crate::rollout::fork_points(&session.file()).unwrap()[0].seq;
    session.updates();
    session
        .driver
        .rewind(
            cut,
            crate::rewind::AbandonedBranch::Drop,
            &CancellationToken::new(),
            &ui,
        )
        .await
        .unwrap();
    assert_eq!(session.updates(), []);
    session.reopen();
    assert_eq!(session.driver.goal(), Some(paused("go", 1, PausedBy::User)));
    let refused = session.command("/goal resume").await.output;
    assert!(refused.contains("could not run"), "{refused}");
    assert_eq!(asked.count(), 2, "the branch is a fresh session");
    let resumed = session.command("/goal resume").await.output;
    assert!(resumed.starts_with("goal not met"), "{resumed}");
    assert_eq!(asked.count(), 3, "a No is not remembered as an answer");
}

/// A refusal by the sandbox is not a verdict on the goal; allowing it holds
/// for the goal's later checks like any other answer.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_check_the_sandbox_blocks_needs_an_answer_once() {
    if crate::sandbox::skip_nested_seatbelt_test() {
        return;
    }
    let outside = std::env::temp_dir().join(crate::resource_id::fresh("kloop-goal-out-").unwrap());
    std::fs::create_dir_all(&outside).unwrap();
    let outside = std::fs::canonicalize(outside).unwrap();
    let line = format!(
        "/goal --check 'echo x >> {}/runs || exit 1; exit 2' go",
        outside.display()
    );
    let build = |asked: &Arc<Asked>| {
        Session::with(working_turns(2), |cfg, dir| {
            cfg.permissions = manual(dir, asked, &[]);
            let policy = crate::sandbox::SandboxPolicy {
                credential_home: None,
                writable_roots: vec![crate::sandbox::WritableRoot {
                    root: dir.to_path_buf(),
                    origins: vec![crate::sandbox::WritableRootOrigin::Workspace],
                    read_only_subpaths: Vec::new(),
                }],
                denied_read_paths: Vec::new(),
                allowed_read_paths: Vec::new(),
                denied_write_paths: Vec::new(),
                allow_network: false,
                auto_allow: true,
            };
            cfg.sandbox = Some(Arc::new(policy));
        })
    };

    let refused = Asked::new(vec![Decision::Deny]);
    let mut session = build(&refused);
    let output = session.command(&line).await.output;
    assert!(
        output.starts_with("goal not set: ") && output.contains("the sandbox blocked part of it"),
        "{output}"
    );
    assert!(!outside.join("runs").exists());

    let allowed = Asked::new(vec![Decision::Allow(ApprovalScope::Once); 3]);
    let mut session = build(&allowed);
    session.command(&line).await;
    session.dispatch(Input::Wake).await;
    let note = session.last_note();
    assert!(
        note.contains("after 2 turns") && note.contains("exit status 2"),
        "{note}"
    );
    let runs = std::fs::read_to_string(outside.join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 3);
    // On a busy machine the kernel's report of what was denied can come too
    // late. The question is then a wider one, which the first answer does not
    // cover; what must not happen is the same question twice.
    let mut questions = allowed.questions.lock().unwrap().clone();
    let asked = questions.len();
    questions.sort();
    questions.dedup();
    assert!(asked >= 1 && asked == questions.len(), "{questions:?}");
    std::fs::remove_dir_all(outside).unwrap();
}

/// The judge is a request beside the conversation: it reads what is new, has no
/// tools, and leaves nothing behind but its cost and its reason.
#[tokio::test]
async fn a_goal_without_a_check_is_judged_by_a_separate_request() {
    let paid = Usage {
        input_tokens: 7,
        output_tokens: 3,
        ..Default::default()
    };
    let mut session = Session::new(vec![
        says("earlier answer"),
        bash("echo first-evidence"),
        says("half done"),
        MockTurn::Response {
            blocks: vec![AssistantBlock::Text {
                text: r#"{"verdict":"not_met","reason":"b.md is missing"}"#.into(),
            }],
            outcome: AssistantOutcome::EndTurn,
            usage: paid,
        },
        bash("echo second-evidence"),
        says("all done"),
        verdict("met", "both files are there"),
    ]);
    session.say("an earlier question").await;
    session.command("/goal write a.md and b.md").await;
    assert_eq!(session.wake_until_idle().await, 1);

    let notes = session.notes();
    assert_eq!(
        notes[1..],
        [
            "goal not met after 1 turn, continuing: b.md is missing",
            "goal met after 2 turns: both files are there",
        ]
    );
    assert!(
        session
            .command("/goal")
            .await
            .output
            .starts_with("no goal is set")
    );
    assert_eq!(session.continuations(), [2]);

    let seen = session.seen.lock().unwrap();
    let judges: Vec<_> = seen
        .iter()
        .filter(|request| request.system.starts_with("You judge whether"))
        .collect();
    assert_eq!((seen.len(), judges.len()), (7, 2));
    assert!(judges.iter().all(|request| request.tools.is_empty()));
    let (first, second) = (request_text(judges[0]), request_text(judges[1]));
    for part in [
        "first-evidence",
        "<goal>\nwrite a.md and b.md\n</goal>",
        "resumed: 1.",
    ] {
        assert!(first.contains(part), "missing {part:?} in {first}");
    }
    assert!(!first.contains("an earlier question"), "{first}");
    assert!(!first.contains("<previous>"), "{first}");
    for part in [
        "second-evidence",
        "resumed: 2.",
        "<previous>\nb.md is missing\n</previous>",
    ] {
        assert!(second.contains(part), "missing {part:?} in {second}");
    }
    assert!(!second.contains("first-evidence"), "{second}");

    let history = session.driver.history();
    let conversation = format!("{:?}", history.messages());
    assert!(!conversation.contains("verdict"), "{conversation}");
    assert!(
        conversation.contains("<judgement>\\nb.md is missing\\n</judgement>"),
        "{conversation}"
    );
    let costs: Vec<_> = history
        .provider_usage()
        .records()
        .iter()
        .filter(|record| record.operation == UsageOperation::GoalJudgement)
        .map(|record| record.usage)
        .collect();
    assert_eq!(costs, [paid]);
}

#[tokio::test]
async fn a_judge_can_end_the_goal_or_stop_at_the_limit_it_names() {
    let mut turns = working_turns(1);
    turns.push(verdict("impossible", "that API was removed"));
    let mut session = Session::new(turns);
    session.command("/goal call the old API").await;
    assert_eq!(
        session.last_note(),
        "goal dropped after 1 turn, it cannot be met: that API was removed"
    );
    assert_eq!(
        session.updates().last(),
        Some(&GoalUpdate::Ended(GoalEnd::Dropped))
    );
    assert_eq!(session.wake_until_idle().await, 0);
    assert!(
        session
            .command("/goal")
            .await
            .output
            .starts_with("no goal is set")
    );

    let mut turns = working_turns(1);
    turns.push(verdict("limit_reached", "one turn was allowed"));
    let mut session = Session::new(turns);
    session.command("/goal tidy up, or stop after 1 turn").await;
    session
        .assert_paused("the limit in the goal was reached: one turn was allowed")
        .await;
}

/// Whatever keeps a verdict from arriving, the goal is not met by it.
#[tokio::test]
async fn an_answer_that_is_no_verdict_pauses_the_goal() {
    let mut turns = working_turns(2);
    turns.insert(2, says("I think it is met"));
    turns.insert(3, verdict("not_met", "x"));
    turns.push(says("met"));
    turns.push(says("{}"));
    let mut session = Session::new(turns);
    session.command("/goal go").await;
    assert_eq!(session.wake_until_idle().await, 1, "the second try counted");
    session.assert_paused("was not a verdict").await;
    assert_eq!(session.requests(), 8);

    let mut turns = working_turns(1);
    turns.push(MockTurn::Failure(ProviderFailure::protocol("bad frame")));
    let mut session = Session::new(turns);
    session.command("/goal go").await;
    session
        .assert_paused("goal judgement request failed: provider protocol error: bad frame")
        .await;

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (_release_tx, release_rx) = tokio::sync::oneshot::channel();
    let mut turns = working_turns(1);
    turns.push(MockTurn::Gate {
        started: started_tx,
        release: release_rx,
        blocks: Vec::new(),
    });
    let mut session = Session::new(turns);
    let cancel = CancellationToken::new();
    let ui = Arc::clone(&session.ui);
    let line = "/goal go".into();
    let (report, ()) = tokio::join!(
        session
            .driver
            .dispatch(Input::Command { line }, &ui, &cancel),
        async {
            started_rx.await.unwrap();
            cancel.cancel();
        }
    );
    assert_eq!(report.reason(), EndReason::Completed);
    session.assert_paused("the judgement was interrupted").await;
}

/// Resuming asks nobody: the conversation says no more than when it paused. The
/// next judgement still reads everything since the last one that gave a verdict.
#[tokio::test]
async fn resuming_a_judged_goal_goes_straight_to_the_next_turn() {
    let mut session = Session::new(vec![
        says("I will"),
        verdict("not_met", "nothing was done"),
        says("I really will"),
        verdict("not_met", "still nothing"),
        says("the user asked something else"),
        says("one more promise"),
        verdict("not_met", "no work yet"),
        bash("echo work"),
        says("done"),
        verdict("met", "done"),
    ]);
    session.command("/goal go").await;
    assert_eq!(session.wake_until_idle().await, 1);
    session.assert_paused("used no tools").await;
    session.say("while paused").await;
    assert_eq!(session.requests(), 5, "a paused goal is not judged");

    assert_eq!(session.command("/goal resume").await.output, "goal resumed");
    assert_eq!(session.updates().last(), Some(&active("go", 1)));
    assert_eq!(session.requests(), 5);
    assert_eq!(
        session.wake_until_idle().await,
        2,
        "one idle turn after a resume is not two"
    );
    assert!(session.last_note().starts_with("goal met after 2 turns"));
    let seen = session.seen.lock().unwrap();
    let resumed = request_text(&seen[5]);
    assert!(
        resumed.contains("<judgement>\nstill nothing\n</judgement>"),
        "{resumed}"
    );
    let judge = request_text(&seen[6]);
    assert!(judge.contains("while paused"), "{judge}");
    assert!(!judge.contains("I really will"), "{judge}");
}

/// Judging is paid for after every turn, so a long one is cut to its end.
#[tokio::test]
async fn a_long_turn_is_judged_by_its_newest_part() {
    let filler = |marker: &str| {
        MockTurn::Blocks(vec![
            AssistantBlock::Text {
                text: format!("{marker} {}", "word ".repeat(20_000)),
            },
            AssistantBlock::ToolUse {
                id: crate::resource_id::fresh("call-").unwrap(),
                name: "bash".into(),
                input: json!({ "command": "ls" }),
            },
        ])
    };
    let mut session = Session::new(vec![
        filler("OLDEST"),
        filler("NEWER"),
        says("the end"),
        verdict("met", "ok"),
    ]);
    session.command("/goal go").await;
    assert!(session.last_note().starts_with("goal met"));
    let seen = session.seen.lock().unwrap();
    let judge = request_text(seen.last().unwrap());
    assert!(judge.starts_with("[The messages below are the newest part"));
    assert!(judge.contains("NEWER") && judge.contains("the end"));
    assert!(!judge.contains("OLDEST"));
    assert_eq!(
        seen.last().unwrap().messages[1].role,
        Role::Assistant,
        "a result whose call was cut goes with it"
    );
    assert!(judge.contains("<goal>\ngo\n</goal>"));
}

/// Opening an old session must not start work, and must not lose what the goal
/// had learned either.
#[tokio::test]
async fn a_reopened_session_has_its_goal_paused() {
    let goal = "write a.md and b.md";
    let mut session = Session::saved(
        vec![
            bash("echo first-evidence"),
            says("half done"),
            verdict("not_met", "b.md is missing"),
            says("just talking"),
            bash("echo second-evidence"),
            says("all done"),
            verdict("met", "both files are there"),
        ],
        |_, _| {},
    );
    session.command(&format!("/goal {goal}")).await;
    assert_eq!(session.driver.goal(), Some(active(goal, 2)));

    session.reopen();
    assert_eq!(session.driver.goal(), Some(paused(goal, 1, PausedBy::User)));
    assert_eq!(
        session.driver.restored_goal_note().unwrap(),
        "this session has a goal, paused after 1 turn (the session was closed while it was \
         running): write a.md and b.md — /goal resume continues, /goal clear drops it"
    );
    assert!(session.driver.cfg().inbox.is_empty());
    session.say("how is it going?").await;
    assert_eq!(session.requests(), 4, "a paused goal is not judged");

    assert_eq!(session.command("/goal resume").await.output, "goal resumed");
    assert_eq!(session.wake_until_idle().await, 1);
    assert_eq!(
        session.last_note(),
        "goal met after 1 turn: both files are there"
    );
    {
        let seen = session.seen.lock().unwrap();
        assert!(request_text(&seen[4]).contains("<judgement>\nb.md is missing\n</judgement>"));
        let judged = request_text(&seen[6]);
        for part in [
            "how is it going?",
            "second-evidence",
            "<previous>\nb.md is missing\n</previous>",
        ] {
            assert!(judged.contains(part), "missing {part:?} in {judged}");
        }
        assert!(
            !judged.contains("first-evidence"),
            "judged before the session was closed: {judged}"
        );
    }

    session.reopen();
    assert_eq!(session.driver.goal(), None, "a goal that was met is over");
    assert_eq!(session.driver.restored_goal_note(), None);
}

/// The turn that failed was never judged, so what it did is still news to the
/// judge after a restart.
#[tokio::test]
async fn work_that_was_not_judged_is_judged_after_reopening() {
    let mut session = Session::saved(
        vec![
            bash("echo unjudged-evidence"),
            MockTurn::Failure(ProviderFailure::protocol("bad frame")),
            says("all done"),
            verdict("met", "it is there"),
        ],
        |_, _| {},
    );
    session.command("/goal go").await;
    session.assert_paused("the turn failed").await;
    session.reopen();
    session.command("/goal resume").await;
    assert_eq!(session.wake_until_idle().await, 1);
    assert_eq!(session.driver.goal(), None);
    let seen = session.seen.lock().unwrap();
    let judged = request_text(seen.last().unwrap());
    assert!(judged.contains("unjudged-evidence"), "{judged}");
}

#[tokio::test]
async fn a_reopened_check_runs_only_on_resume_and_asks_again() {
    let once = || Decision::Allow(ApprovalScope::Once);
    let asked = Asked::new(vec![once(), once()]);
    let mut session = Session::saved(working_turns(1), |cfg, dir| {
        std::fs::write(dir.join("check.sh"), "echo x >> runs; exit 3\n").unwrap();
        cfg.permissions = manual(dir, &asked, &[]);
    });
    session
        .command("/goal --check 'sh check.sh' --max-turns 1 go")
        .await;
    assert_eq!((session.runs(), asked.count()), (2, 1));
    let before = session.command("/goal").await.output;
    assert!(before.contains("--max-turns limit"), "{before}");

    session.reopen();
    assert_eq!(session.command("/goal").await.output, before);
    assert_eq!((session.runs(), asked.count()), (2, 1));

    let resumed = session.command("/goal resume").await.output;
    assert!(resumed.starts_with("goal not met"), "{resumed}");
    assert_eq!((session.runs(), asked.count()), (3, 2));

    session.command("/goal clear").await;
    session.reopen();
    assert_eq!(session.driver.goal(), None);
}

#[tokio::test]
async fn clear_leaves_the_goal_with_the_session_it_was_set_in() {
    let mut session = Session::saved(
        vec![bash("ls"), says("half"), verdict("not_met", "more to do")],
        |_, _| {},
    );
    session.command("/goal go").await;
    let left = session.file();
    let ui = Arc::clone(&session.ui);
    session.driver.start_fresh_session(&ui).await.unwrap();
    assert_eq!(session.driver.goal(), None);
    let kept = crate::rollout::resume_session(&left).unwrap().goal.unwrap();
    assert_eq!((kept.spec.objective.as_str(), kept.turns), ("go", 1));
}
