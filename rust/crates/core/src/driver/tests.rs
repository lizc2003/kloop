//! The driver's own rules: what is staged, what comes back, and how one
//! operation decides the idle-inbox debt. The front-end projections are tested
//! where they live.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kloop_protocol::Message;
use kloop_protocol::ProviderAvailabilityCode;
use kloop_protocol::ReasoningEffort;
use tokio_util::sync::CancellationToken;

use crate::agent::EndReason;
use crate::agent::Ui;
use crate::config::Config;
use crate::driver::Input;
use crate::driver::Report;
use crate::driver::SessionDriver;
use crate::event::Event;
use crate::history::History;
use crate::history::ProviderSwitchError;
use crate::inbox::InboxItem;
use crate::provider_route::ModelKnowledge;
use crate::provider_route::ProviderCatalog;
use crate::provider_route::ProviderCatalogEntry;
use crate::provider_route::SwitchError;
use crate::skills::Skill;
use crate::skills::SkillContext;
use crate::skills::SkillSource;
use kloop_protocol::AssistantBlock;
use kloop_protocol::ContentBlock;
use kloop_protocol::ImageSource;
use kloop_provider::MockTurn;
use kloop_provider::Provider;

struct NoUi;

impl Ui for NoUi {
    fn emit(&self, _event: &Event) {}
}

fn text_block(text: &str) -> AssistantBlock {
    AssistantBlock::Text { text: text.into() }
}

fn mock_config(provider: Provider) -> Config {
    mock_config_with_knowledge(provider, BTreeMap::new())
}

fn mock_config_with_knowledge(
    provider: Provider,
    knowledge: BTreeMap<String, ModelKnowledge>,
) -> Config {
    let (provider_catalog, provider_route) =
        ProviderCatalog::from_provider("mock", provider, "mock", vec!["mock".into()]).unwrap();
    let provider_catalog = if knowledge.is_empty() {
        provider_catalog
    } else {
        // The factory just built it, so this Arc is unshared.
        Arc::new(
            Arc::try_unwrap(provider_catalog)
                .expect("fresh catalog")
                .with_model_knowledge(knowledge),
        )
    };
    let inbox = Arc::new(crate::inbox::Inbox::default());
    Config {
        provider_catalog,
        provider_route,
        context_budget: crate::config::ContextBudgetSource::Pinned,
        system: "test".into(),
        project_instructions: None,
        project_memory: None,
        max_rounds: Some(10),
        cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        offload_dir: std::env::temp_dir().join("kloop-driver-offload"),
        // Empty: these sessions are ephemeral, so no rollout file is created.
        sessions_dir: std::path::PathBuf::new(),
        context_window: None,
        permissions: Arc::new(crate::permissions::Permissions::allow_all()),
        questioner: None,
        file_state: Default::default(),
        tool_sources: Vec::new(),
        session_id: "driver".into(),
        local_agent: crate::agent_mailbox::LocalAgentContext::root(Arc::clone(&inbox)),
        hooks: Arc::new(crate::hooks::Hooks::none()),
        background_shells: crate::tools::BackgroundShells::new(),
        shell_programs: Arc::new(crate::shell_programs::ShellPrograms::test_fixture()),
        shell_login_env: Arc::new(crate::shell_env::ShellLoginEnv::none()),
        powershell_execution_gate: Default::default(),
        background_executions: crate::tools::BackgroundExecutions::new(),
        sandbox: None,
        agent_types: Arc::new(Vec::new()),
        tool_allowlist: None,
        defer_threshold: 30,
        unlocked_tools: Default::default(),
        todos: Default::default(),
        inbox: Arc::clone(&inbox),
        scheduler: crate::scheduler::Scheduler::in_memory(inbox),
        cleanup_tasks: Default::default(),
        program_limits: Default::default(),
        request_reduction: true,
        skills: Default::default(),
        active_worktree: Arc::new(crate::worktree::ActiveWorktreeState::default()),
        surface: Default::default(),
    }
}

fn driver(provider: Provider) -> SessionDriver {
    let cfg = Arc::new(mock_config(provider));
    SessionDriver::new(
        cfg,
        History::new(std::env::temp_dir().join("kloop-driver-offload")),
        Vec::new(),
    )
    .expect("a fresh history starts from the config's route")
}

fn test_skill(name: &str, body: &str) -> Skill {
    Skill {
        name: name.into(),
        description: "test skill".into(),
        body: body.into(),
        dir: String::new(),
        context: SkillContext::Inline,
        model: None,
        allowed_tools: None,
        source: SkillSource::Skill,
    }
}

/// An interrupt before the model produced anything is a turn that never
/// happened: the input comes back, and neither history nor a session file
/// learned about it.
#[tokio::test]
async fn an_interrupted_message_comes_back_and_leaves_no_trace() {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (_release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (provider, _seen) = Provider::mock_recording(vec![MockTurn::Gate {
        started: started_tx,
        release: release_rx,
        blocks: vec![text_block("too late")],
    }]);
    let cfg = Arc::new(mock_config(provider));
    let cancel = CancellationToken::new();
    let child_cancel = cancel.clone();
    let handle = tokio::spawn(async move {
        let ui: Arc<dyn Ui> = Arc::new(NoUi);
        let mut driver = SessionDriver::new(
            Arc::clone(&cfg),
            History::new(cfg.offload_dir.clone()),
            Vec::new(),
        )
        .unwrap();
        let report = driver
            .dispatch(
                Input::Message {
                    text: "teh quick brown fox".into(),
                    images: Vec::new(),
                },
                &ui,
                &child_cancel,
            )
            .await;
        (report, driver)
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .expect("sampling did not start")
        .expect("sampling gate dropped");
    cancel.cancel();
    let (report, driver) = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("the turn ignored cancellation")
        .expect("the turn panicked");

    let Report::Turn(Some(turn)) = report else {
        panic!("a message input must report a turn");
    };
    assert_eq!(turn.outcome.reason, EndReason::Aborted);
    assert_eq!(
        turn.returned,
        Some(Message::user_text("teh quick brown fox"))
    );
    assert_eq!(driver.history().messages(), &[]);
}

/// A skill's expanded prompt is the turn's staged input too: interrupted
/// before the first reply, it comes back instead of being committed up front.
#[tokio::test]
async fn an_interrupted_skill_expansion_comes_back_staged() {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (_release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (provider, seen) = Provider::mock_recording(vec![
        MockTurn::Gate {
            started: started_tx,
            release: release_rx,
            blocks: vec![text_block("too late")],
        },
        MockTurn::Blocks(vec![text_block("answered")]),
    ]);
    let mut cfg = mock_config(provider);
    cfg.skills = Arc::new(vec![test_skill("review", "review the diff")]);
    let cfg = Arc::new(cfg);
    let cancel = CancellationToken::new();
    let child_cancel = cancel.clone();
    let image = ContentBlock::Image {
        source: ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "AA==".into(),
        },
    };
    let launch_image = image.clone();
    let handle = tokio::spawn(async move {
        let ui: Arc<dyn Ui> = Arc::new(NoUi);
        let mut driver = SessionDriver::new(
            Arc::clone(&cfg),
            History::new(cfg.offload_dir.clone()),
            vec![launch_image],
        )
        .unwrap();
        let report = driver
            .dispatch(
                Input::Command {
                    line: "/review".into(),
                },
                &ui,
                &child_cancel,
            )
            .await;
        (report, driver)
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .expect("sampling did not start")
        .expect("sampling gate dropped");
    cancel.cancel();
    let (report, mut driver) = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("the turn ignored cancellation")
        .expect("the turn panicked");

    let Report::Command(command) = report else {
        panic!("a command input must report a command");
    };
    assert!(command.output.is_empty());
    let turn = command.turn.expect("the skill expanded into a turn");
    assert_eq!(turn.outcome.reason, EndReason::Aborted);
    assert_eq!(
        turn.returned,
        Some(Message::user_text("/review")),
        "the command line comes back, not the skill's expanded prompt"
    );
    assert_eq!(driver.history().messages(), &[]);

    // The `--image` blocks stayed with the driver: a retried command has no
    // composer text to put them in, so whichever input comes next carries them.
    let ui: Arc<dyn Ui> = Arc::new(NoUi);
    let report = driver
        .dispatch(
            Input::Message {
                text: "next".into(),
                images: Vec::new(),
            },
            &ui,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(
        report,
        Report::Turn(Some(turn)) if turn.outcome.reason == EndReason::Completed
    ));
    let requests = seen.lock().unwrap();
    let next = requests.last().expect("the next message sampled");
    assert!(
        next.messages.iter().any(|message| message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Image { .. }))),
        "the launch image rides the next input: {:?}",
        next.messages
    );
}

/// An interrupt during a slow expansion cancels the turn the expansion would
/// have started. Starting it with an already-cancelled token would still run the
/// pre-turn hook, after the front-end has given up waiting.
#[tokio::test]
async fn a_cancelled_expansion_does_not_start_its_turn() {
    for body in ["review the diff", "!`echo review`"] {
        assert_cancelled_expansion(body).await;
    }
}

async fn assert_cancelled_expansion(body: &str) {
    let ui: Arc<dyn Ui> = Arc::new(NoUi);
    let mut cfg = mock_config(Provider::mock(Vec::new()));
    cfg.skills = Arc::new(vec![test_skill("review", body)]);
    let cfg = Arc::new(cfg);
    let mut driver = SessionDriver::new(
        Arc::clone(&cfg),
        History::new(cfg.offload_dir.clone()),
        Vec::new(),
    )
    .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let report = driver
        .dispatch(
            Input::Command {
                line: "/review".into(),
            },
            &ui,
            &cancel,
        )
        .await;
    let Report::Command(command) = report else {
        panic!("a command input must report a command");
    };
    let turn = command
        .turn
        .expect("the cancelled expansion reports an aborted turn");
    assert_eq!(turn.outcome.reason, EndReason::Aborted);
    assert_eq!(turn.outcome.rounds, 0);
    assert_eq!(turn.returned, Some(Message::user_text("/review")));
    assert!(!turn.entered_loop);
    assert!(command.output.is_empty());
    assert_eq!(driver.history().messages(), &[]);
}

/// A wake that finds the inbox empty is not a turn: it reports `None` and
/// hands the busy state straight back to the front-end.
#[tokio::test]
async fn a_wake_on_an_empty_inbox_runs_no_turn() {
    let ui: Arc<dyn Ui> = Arc::new(NoUi);
    let mut driver = driver(Provider::mock(Vec::new()));
    let report = driver
        .dispatch(Input::Wake, &ui, &CancellationToken::new())
        .await;
    assert!(matches!(report, Report::Turn(None)));
    assert_eq!(driver.history().messages(), &[]);
}

/// A command never drains the inbox, so it always owes a re-announcement. A
/// model turn drains its own batch, and only work that arrived during it is
/// new — otherwise a turn that failed before its first request would be
/// retried forever.
#[tokio::test]
async fn reannouncement_distinguishes_a_command_from_a_drained_turn() {
    let ui: Arc<dyn Ui> = Arc::new(NoUi);
    let mut driver = driver(Provider::mock(Vec::new()));
    driver.cfg().inbox.push(InboxItem::Steer {
        text: "steer".into(),
        images: Vec::new(),
    });
    let activity = driver.cfg().inbox.subscribe_activity();
    let report = driver
        .dispatch(
            Input::Command {
                line: "/help".into(),
            },
            &ui,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(report, Report::Command(_)));
    assert!(!driver.cfg().inbox.is_empty());

    // Nothing arrived during the operation, so a model turn owes nothing.
    driver.reannounce_if_owed(true);
    assert!(!activity.has_changed().unwrap());
    // The command itself never drained the queue, so it does.
    driver.reannounce_if_owed(false);
    assert!(activity.has_changed().unwrap());
}

/// A delivery turn that aborts before draining still owns its queue. Dispatch
/// consumed the activity that started it, so the abort must re-arm the signal or
/// the server never starts another delivery turn.
#[tokio::test]
async fn an_interrupted_delivery_turn_rearms_the_inbox_activity() {
    let ui: Arc<dyn Ui> = Arc::new(NoUi);
    let mut cfg = mock_config(Provider::mock(vec![vec![text_block("summary")]]));
    cfg.context_window = Some(30_000);
    let cfg = Arc::new(cfg);
    let mut history = History::new(cfg.offload_dir.clone());
    history.record(Message::user_text("earlier"));
    history.record(Message::assistant(vec![ContentBlock::Text {
        text: "ok".into(),
    }]));
    let mut driver = SessionDriver::new(Arc::clone(&cfg), history, Vec::new()).unwrap();
    // Enough pending text to make the predictive check run, so the turn can be
    // interrupted before the drain.
    driver
        .cfg()
        .inbox
        .push(InboxItem::steer("x".repeat(40_000)));
    let activity = driver.cfg().inbox.subscribe_activity();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let report = driver.dispatch(Input::Wake, &ui, &cancel).await;

    assert!(matches!(report, Report::Turn(Some(_))));
    assert!(
        !driver.cfg().inbox.is_empty(),
        "the interrupted delivery did not consume its batch"
    );
    driver.reannounce_if_owed(report.drained_inbox());
    assert!(
        activity.has_changed().unwrap(),
        "the front-end is told the queue still needs a delivery turn"
    );
}

/// The idle provider transaction reports a refusal without touching the
/// session's route, and reports a no-op as a no-op.
#[tokio::test]
async fn an_idle_provider_switch_refuses_and_no_ops_without_moving_the_route() {
    let mut driver = driver(Provider::mock(Vec::new()));
    let revision = driver.provider_state().active_route().revision;
    let before = driver.cfg().provider_route.public_route();

    let error = driver
        .switch_provider(revision, "nope", None)
        .expect_err("an unknown provider is refused");
    assert!(matches!(
        error,
        ProviderSwitchError::Route(SwitchError::UnknownProvider(_))
    ));
    assert_eq!(driver.cfg().provider_route.public_route(), before);

    let report = driver
        .switch_provider(revision, "mock", Some("mock"))
        .expect("the configured route is a no-op");
    assert!(!report.changed);
    assert_eq!(driver.cfg().provider_route.public_route(), before);
}

/// The server's idle `/provider` transaction and the local command path are one
/// implementation: the same line must produce the same answer either way. The
/// local side enters through the real dispatcher, so command recognition and
/// argument splitting are covered too.
#[tokio::test]
async fn the_idle_provider_transaction_and_the_command_share_one_answer() {
    for line in [
        "/provider",
        "/provider mock",
        "/provider mock mock",
        "/provider mock mock low",
        "/provider mock mock nope",
        "/provider mock mock low extra",
        "/provider nope",
    ] {
        let args: Vec<&str> = line.split_whitespace().skip(1).collect();
        let mut driver = driver(Provider::mock(Vec::new()));
        let from_driver = driver.provider_command(&args);

        let cfg = Arc::new(mock_config(Provider::mock(Vec::new())));
        let mut history = History::new(std::env::temp_dir().join("kloop-driver-offload"));
        let state = crate::driver::provider_state_for(&cfg, &history).unwrap();
        let from_command = crate::commands::run_with_provider_state(
            line,
            &mut history,
            &cfg,
            state.as_ref(),
            &NoUi,
            &CancellationToken::new(),
        )
        .await;

        assert_eq!(from_driver.output, from_command.output, "{line}");
        assert_eq!(
            from_driver.route.is_some(),
            from_command.route_changed,
            "{line}"
        );
    }
}

/// The idle transaction checks the target model's declared effort list just as
/// the local command does: refusing here costs one line, while letting it
/// through costs a provider 400 halfway into the next turn.
#[test]
fn a_provider_command_refuses_an_effort_the_target_model_does_not_declare() {
    let cfg = Arc::new(mock_config_with_knowledge(
        Provider::mock(Vec::new()),
        BTreeMap::from([(
            "mock".to_string(),
            ModelKnowledge {
                efforts: Some(vec![ReasoningEffort::Low, ReasoningEffort::Medium]),
                ..Default::default()
            },
        )]),
    ));
    let mut driver = SessionDriver::new(
        cfg,
        History::new(std::env::temp_dir().join("kloop-driver-offload")),
        Vec::new(),
    )
    .expect("a fresh history starts from the config's route");

    let report = driver.provider_command(&["mock", "mock", "high"]);
    assert!(report.route.is_none());
    assert_eq!(
        report.output,
        "provider switch failed: 'high' is not among the efforts declared for model 'mock' (low, medium)"
    );
    assert!(
        driver.history().provider_routes().is_empty(),
        "a refusal writes no route revision"
    );
    assert_eq!(driver.provider_state().active_route().revision, 1);
}

#[tokio::test]
async fn switching_to_a_model_without_the_profile_effort_samples_at_unset() {
    let (provider, seen) = Provider::mock_recording(vec![MockTurn::Blocks(vec![text_block("ok")])]);
    let entry = ProviderCatalogEntry {
        id: "mock".into(),
        api_family: provider.api_family(),
        endpoint_fingerprint: provider.endpoint_fingerprint(),
        default_model: "m2".into(),
        models: vec!["m2".into(), "m3".into()],
        context_window: None,
        max_output_tokens: None,
        availability: ProviderAvailabilityCode::Ready,
        default_effort: Some(ReasoningEffort::XHigh),
        factory: {
            let provider = std::sync::Mutex::new(Some(provider));
            Arc::new(move || {
                provider
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or(ProviderAvailabilityCode::InvalidConfiguration)
            })
        },
    };
    let catalog = Arc::new(
        ProviderCatalog::new(vec![entry])
            .unwrap()
            .with_model_knowledge(BTreeMap::from([
                (
                    "m2".into(),
                    ModelKnowledge {
                        efforts: Some(vec![ReasoningEffort::High, ReasoningEffort::XHigh]),
                        ..Default::default()
                    },
                ),
                (
                    "m3".into(),
                    ModelKnowledge {
                        efforts: Some(vec![ReasoningEffort::High]),
                        ..Default::default()
                    },
                ),
            ])),
    );
    assert_eq!(
        catalog.initial_route("mock", Some("m3")).unwrap().effort(),
        None
    );
    let cfg = Arc::new(Config {
        provider_route: catalog.initial_route("mock", None).unwrap(),
        provider_catalog: Arc::clone(&catalog),
        ..mock_config(Provider::mock(Vec::new()))
    });
    assert_eq!(cfg.provider_route.effort(), Some(ReasoningEffort::XHigh));
    let history = History::new(cfg.offload_dir.clone());
    let mut driver = SessionDriver::new(cfg, history, Vec::new()).unwrap();
    let ui: Arc<dyn Ui> = Arc::new(NoUi);
    let cancel = CancellationToken::new();

    let switched = driver
        .dispatch(
            Input::Command {
                line: "/model m3".into(),
            },
            &ui,
            &cancel,
        )
        .await;
    let Report::Command(switched) = switched else {
        panic!("expected a model switch, got {switched:?}");
    };
    assert!(switched.route_changed, "{switched:?}");
    assert!(switched.output.ends_with("effort: unset)"), "{switched:?}");
    let latest = driver.history().provider_routes().last().unwrap();
    assert_eq!(catalog.restore_route(latest).unwrap().effort(), None);

    let sampled = driver
        .dispatch(
            Input::Message {
                text: "hello".into(),
                images: Vec::new(),
            },
            &ui,
            &cancel,
        )
        .await;
    let Report::Turn(Some(sampled)) = sampled else {
        panic!("expected a turn, got {sampled:?}");
    };
    assert_eq!(sampled.outcome.reason, EndReason::Completed);
    let requests = seen.lock().unwrap();
    let [request] = requests.as_slice() else {
        panic!("expected one sampling request, got {}", requests.len());
    };
    assert_eq!((request.model.as_str(), request.effort), ("m3", None));
}

/// `/clear` swaps in a session whose history starts empty, and the driver
/// follows it: the old state does not leak into the new session.
#[tokio::test]
async fn a_fresh_session_replaces_the_history_and_the_route_state() {
    let ui: Arc<dyn Ui> = Arc::new(NoUi);
    let mut driver = driver(Provider::mock(Vec::new()));
    let fresh = driver
        .start_fresh_session(&ui)
        .await
        .expect("an ephemeral session can always be replaced");
    assert_eq!(fresh.session_id, "");
    assert!(driver.history().messages().is_empty());
    assert_eq!(driver.cfg().session_id, "");
}
