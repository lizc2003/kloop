//! Contract tests for the native agent protocol server: a scripted Mock
//! provider behind the real serve() loop, driven over in-memory duplex pipes.
//! What a client sends and receives on the wire is asserted verbatim. Every
//! session opens with the `initialize` handshake (the gate the server enforces
//! before any other method).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::io::DuplexStream;
use tokio::io::Lines;
use tokio::task::JoinHandle;

use kloop_core::Config;
use kloop_core::permissions::Mode;
use kloop_core::permissions::PermissionRules;
use kloop_core::permissions::Permissions;
use kloop_core::rollout::Rollout;
use kloop_core::rollout::SessionRuntime;
use kloop_core::session_store::SessionStore;
use kloop_protocol::AssistantBlock;
use kloop_protocol::ContentBlock;
use kloop_protocol::Message;
use kloop_provider::Credential;
use kloop_provider::Provider;
use kloop_server::ConfigFactory;
use kloop_server::ConfigSnapshot;
use kloop_server::McpServerState;
use kloop_server::McpServerStatus;
use kloop_server::McpToolInfo;
use kloop_server::McpTransportKind;
use kloop_server::PROTOCOL_VERSION;
use kloop_server::SandboxConfigInfo;
use kloop_server::ServerConfig;
use kloop_server::ServerPaths;
use kloop_server::SkillContext;
use kloop_server::SkillInfo;
use kloop_server::SkillScope;
use kloop_server::SkillsSnapshot;
use kloop_server::ThreadStartOptions;
use kloop_server::serve;

struct TestClient {
    writer: DuplexStream,
    lines: Lines<BufReader<DuplexStream>>,
    server: JoinHandle<anyhow::Result<()>>,
    next_id: i64,
}

impl TestClient {
    async fn send(&mut self, value: Value) {
        let line = format!("{value}\n");
        self.writer.write_all(line.as_bytes()).await.unwrap();
    }

    async fn send_raw(&mut self, raw: &str) {
        self.writer
            .write_all(format!("{raw}\n").as_bytes())
            .await
            .unwrap();
    }

    /// Send an already-framed line (or a fragment), including bytes that are
    /// not valid UTF-8.
    async fn send_bytes(&mut self, raw: &[u8]) {
        self.writer.write_all(raw).await.unwrap();
    }

    /// Send a request with an auto-allocated id and return that id (so a test
    /// can match the response without hand-tracking ids).
    async fn request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn recv(&mut self) -> Value {
        self.recv_with_timeout(Duration::from_secs(30)).await
    }

    async fn recv_with_timeout(&mut self, timeout: Duration) -> Value {
        let line = tokio::time::timeout(timeout, self.lines.next_line())
            .await
            .expect("timed out waiting for a server line")
            .unwrap()
            .expect("server closed the stream");
        serde_json::from_str(&line).unwrap()
    }

    /// Collect messages (in order) until one satisfies the predicate; that
    /// message is included as the last element.
    async fn recv_until(&mut self, mut pred: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let mut got = Vec::new();
        loop {
            let msg = self.recv().await;
            let done = pred(&msg);
            got.push(msg);
            if done {
                return got;
            }
        }
    }

    /// The `initialize` handshake every session opens with; returns the
    /// server's capabilities object. Asserts the protocol version echoes back.
    async fn initialize(&mut self) -> Value {
        self.initialize_with_capabilities(json!({})).await
    }

    async fn initialize_with_capabilities(&mut self, capabilities: Value) -> Value {
        let id = self
            .request(
                "initialize",
                json!({
                    "client_info": {"name": "test", "version": "0"},
                    "protocol_version": PROTOCOL_VERSION,
                    "capabilities": capabilities,
                }),
            )
            .await;
        let resp = self.recv().await;
        assert_eq!(resp["id"], id);
        assert_eq!(resp["result"]["protocol_version"], PROTOCOL_VERSION);
        resp["result"]["capabilities"].clone()
    }

    /// Handshake, then start a fresh thread; returns its id.
    async fn init_and_start(&mut self) -> String {
        self.initialize().await;
        let id = self.request("thread/start", json!({})).await;
        let resp = self.recv().await;
        assert_eq!(resp["id"], id);
        resp["result"]["thread"]["id"].as_str().unwrap().to_string()
    }

    async fn init_questions_and_start(&mut self) -> String {
        self.initialize_with_capabilities(json!({"questions": true}))
            .await;
        let id = self.request("thread/start", json!({})).await;
        let resp = self.recv().await;
        assert_eq!(resp["id"], id);
        resp["result"]["thread"]["id"].as_str().unwrap().to_string()
    }

    /// Close the input stream and wait for the server to exit cleanly.
    async fn shutdown(mut self) {
        self.writer.shutdown().await.unwrap();
        drop(self.writer);
        tokio::time::timeout(Duration::from_secs(10), self.server)
            .await
            .expect("server did not exit after input closed")
            .unwrap()
            .unwrap();
    }

    /// Close the input side but keep reading: the shutdown path answers what
    /// was already accepted before the writer drains.
    async fn close_input(&mut self) {
        self.writer.shutdown().await.unwrap();
    }

    async fn wait_for_exit(self) {
        tokio::time::timeout(Duration::from_secs(10), self.server)
            .await
            .expect("server did not exit after input closed")
            .unwrap()
            .unwrap();
    }
}

fn start_server(factory: ConfigFactory, dirs: &TestDirs) -> TestClient {
    let paths = ServerPaths {
        store: dirs.store.clone(),
    };
    start_server_with_config(ServerConfig::new(factory, paths))
}

fn start_server_with_config(config: ServerConfig) -> TestClient {
    let (writer, server_input) = tokio::io::duplex(1 << 16);
    let (server_output, reader) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn(serve(server_input, server_output, config));
    TestClient {
        writer,
        lines: BufReader::new(reader).lines(),
        server,
        next_id: 1,
    }
}

struct TestDirs {
    root: PathBuf,
    /// Hermetic store: one unpartitioned bucket under `<root>/.kloop`, so a
    /// test can write transcripts straight into `sessions` and still hand the
    /// server the same storage.
    store: SessionStore,
    sessions: PathBuf,
    offload: PathBuf,
}

fn test_dirs(tag: &str) -> TestDirs {
    let root = std::env::temp_dir().join(format!("kloop-server-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = SessionStore::hermetic(&root);
    let dirs = store.dirs(&root);
    TestDirs {
        sessions: dirs.sessions,
        offload: dirs.offload,
        store,
        root,
    }
}

fn text(t: &str) -> AssistantBlock {
    AssistantBlock::Text { text: t.into() }
}

fn mock_route() -> kloop_core::provider_route::FrozenProviderRoute {
    kloop_core::provider_route::ProviderCatalog::from_provider(
        "mock",
        Provider::mock(Vec::new()),
        "mock",
        vec!["mock".into(), "model-a".into(), "model-b".into()],
    )
    .unwrap()
    .1
}

/// the script. `gated` = a real Manual-mode permission gate wired to the
/// server's approver (approvals go out as approval/request); otherwise the
/// gate is wide open.
///
/// The gate's cwd is deliberately a directory no test writes into: a file
/// write landing inside the cwd is contained and runs without asking, while
/// every `gated` test here is built on "the call hangs at the approval gate".
fn factory(turns: Vec<Vec<AssistantBlock>>, offload: PathBuf, gated: bool) -> ConfigFactory {
    Arc::new(move |options, _catalog, approver, questioner, _notify| {
        let permissions = if gated {
            let gate_cwd =
                std::env::temp_dir().join(format!("kloop-server-gate-{}", std::process::id()));
            std::fs::create_dir_all(&gate_cwd)?;
            Permissions::new(
                Mode::Manual,
                &PermissionRules::default(),
                gate_cwd,
                Some(approver),
            )?
        } else {
            Permissions::allow_all()
        };
        let model = options.model.unwrap_or_else(|| "mock".into());
        let (provider_catalog, provider_route) =
            kloop_core::provider_route::ProviderCatalog::from_provider(
                "mock",
                Provider::mock(turns.clone()),
                model.clone(),
                vec![model],
            )
            .map_err(anyhow::Error::msg)?;
        let questions = questioner.is_some();
        let inbox = Arc::new(kloop_core::inbox::Inbox::default());
        Ok(Config {
            provider_catalog,
            provider_route,
            context_budget: kloop_core::config::ContextBudgetSource::Pinned,
            system: "test".into(),
            project_instructions: None,
            project_memory: None,
            max_rounds: Some(10),
            cwd: options.cwd,
            offload_dir: offload.clone(),
            // Siblings under the same test root (test_dirs), matching the
            // ServerPaths the server lists/creates threads from.
            sessions_dir: offload.with_file_name("sessions"),
            context_window: None,
            permissions: Arc::new(permissions),
            questioner,
            file_state: Default::default(),
            tool_sources: Vec::new(),
            session_id: String::new(),
            local_agent: kloop_core::agent_mailbox::LocalAgentContext::root(Arc::clone(&inbox)),
            hooks: std::sync::Arc::new(kloop_core::hooks::Hooks::none()),
            background_shells: kloop_core::tools::BackgroundShells::new(),
            shell_programs: std::sync::Arc::new(
                kloop_core::shell_programs::ShellPrograms::test_fixture(),
            ),
            shell_login_env: std::sync::Arc::new(kloop_core::shell_env::ShellLoginEnv::none()),
            powershell_execution_gate: Default::default(),
            sandbox: None,
            agent_types: std::sync::Arc::new(Vec::new()),
            tool_allowlist: None,
            defer_threshold: 30,
            unlocked_tools: Default::default(),
            todos: Default::default(),
            inbox: Arc::clone(&inbox),
            scheduler: kloop_core::scheduler::Scheduler::in_memory(inbox),
            background_executions: Default::default(),
            cleanup_tasks: Default::default(),
            program_limits: Default::default(),
            request_reduction: true,
            skills: Default::default(),
            active_worktree: std::sync::Arc::new(
                kloop_core::worktree::ActiveWorktreeState::default(),
            ),
            surface: kloop_core::config::SurfaceCapabilities {
                questions,
                plan_control: true,
                program: false,
                workflow: true,
                worktree: false,
                scheduler: false,
            },
        })
    })
}

/// [`factory`] whose catalog declares that `model-a` accepts only `low` and
/// `medium`: the target model's claim `/provider` has to check before it
/// commits a switch.
fn narrow_effort_factory(offload: PathBuf) -> ConfigFactory {
    let inner = factory(Vec::new(), offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        let mut cfg = inner(options, catalog, approver, questioner, notify)?;
        let provider = Provider::mock(Vec::new());
        let entry = kloop_core::provider_route::ProviderCatalogEntry {
            id: "mock".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            endpoint_fingerprint: provider.endpoint_fingerprint(),
            default_model: "mock".into(),
            models: vec!["mock".into(), "model-a".into()],
            context_window: None,
            max_output_tokens: None,
            availability: kloop_protocol::ProviderAvailabilityCode::Ready,
            default_effort: None,
            factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
        };
        let catalog = Arc::new(
            kloop_core::provider_route::ProviderCatalog::new(vec![entry])
                .map_err(anyhow::Error::msg)?
                .with_model_knowledge(std::collections::BTreeMap::from([(
                    "model-a".to_string(),
                    kloop_core::provider_route::ModelKnowledge {
                        efforts: Some(vec![
                            kloop_protocol::ReasoningEffort::Low,
                            kloop_protocol::ReasoningEffort::Medium,
                        ]),
                        ..Default::default()
                    },
                )])),
        );
        cfg.provider_route = catalog
            .initial_route("mock", Some("mock"))
            .map_err(anyhow::Error::new)?;
        cfg.provider_catalog = catalog;
        Ok(cfg)
    })
}

/// [`factory`] with a real delay in front: what the CLI's factory does
/// (project context, sandbox, skills, git probes) is synchronous filesystem
/// work worth hundreds of milliseconds in a slow workspace, and a test needs
/// to know the read loop keeps working while it happens.
fn slow_factory(turns: Vec<Vec<AssistantBlock>>, offload: PathBuf, gated: bool) -> ConfigFactory {
    let inner = factory(turns, offload, gated);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        std::thread::sleep(Duration::from_millis(400));
        inner(options, catalog, approver, questioner, notify)
    })
}

/// The source thread starts normally. The fork stays in its factory until
/// the test has observed the server's response and the files on disk.
fn gated_after_first_build(
    offload: PathBuf,
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
) -> ConfigFactory {
    let inner = factory(vec![vec![text("answer")]], offload, false);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = Mutex::new(Some((entered, release)));
    Arc::new(move |options, catalog, approver, questioner, notify| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0
            && let Some((entered, release)) = gate.lock().unwrap().take()
        {
            let _ = entered.send(());
            let _ = release.blocking_recv();
        }
        inner(options, catalog, approver, questioner, notify)
    })
}

/// A factory that outlives the server's shutdown grace: used to prove a stuck
/// build is answered and cannot hold the writer.
fn stuck_factory(offload: PathBuf, delay: Duration) -> ConfigFactory {
    let inner = factory(Vec::new(), offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        std::thread::sleep(delay);
        inner(options, catalog, approver, questioner, notify)
    })
}

/// The shell a hook test can rely on, matching the core hook tests: native
/// Windows resolves its validated Git for Windows Bash (with forward-slash
/// paths in the script), other platforms use `sh -c`.
fn hook_shell_command(script: String) -> Vec<String> {
    #[cfg(windows)]
    {
        let (programs, _) = kloop_core::shell_programs::resolve_shell_programs(Default::default())
            .expect("native Windows shell discovery succeeds");
        let bash = programs
            .bash
            .expect("hook tests require a validated Git for Windows Bash");
        vec![
            bash.executable.to_string_lossy().into_owned(),
            "-lc".into(),
            script.replace('\\', "/"),
        ]
    }
    #[cfg(not(windows))]
    {
        vec!["sh".into(), "-c".into(), script]
    }
}

/// A factory whose `pre_turn` hook records one line per run and then exits 2,
/// so a blocked turn is observable without depending on model behavior.
fn blocked_hook_factory(offload: PathBuf, marker: PathBuf) -> ConfigFactory {
    let inner = factory(vec![vec![text("unused")]], offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        let mut cfg = inner(options, catalog, approver, questioner, notify)?;
        cfg.hooks = Arc::new(kloop_core::hooks::Hooks {
            defs: vec![kloop_core::hooks::HookDef {
                event: kloop_core::hooks::HookEvent::PreTurn,
                command: hook_shell_command(format!(
                    "echo run >> '{}'; echo blocked by test hook >&2; exit 2",
                    marker.display()
                )),
                matcher: None,
                timeout_ms: 10_000,
            }],
        });
        Ok(cfg)
    })
}

fn clocked_scheduler_factory(
    turns: Vec<Vec<AssistantBlock>>,
    offload: PathBuf,
    clock: Arc<kloop_core::scheduler::ManualClock>,
) -> ConfigFactory {
    let inner = factory(turns, offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        let mut cfg = inner(options, catalog, approver, questioner, notify)?;
        let inbox = Arc::new(kloop_core::inbox::Inbox::default());
        cfg.local_agent = kloop_core::agent_mailbox::LocalAgentContext::root(Arc::clone(&inbox));
        cfg.inbox = Arc::clone(&inbox);
        cfg.scheduler = kloop_core::scheduler::Scheduler::with_clock(
            inbox,
            None,
            clock.clone(),
            kloop_core::scheduler::SchedulerTimeZone::named("UTC")?,
        );
        cfg.surface.scheduler = true;
        Ok(cfg)
    })
}

fn partial_factory(offload: PathBuf) -> ConfigFactory {
    use kloop_provider::MockTurn;

    let inner = factory(Vec::new(), offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        let mut cfg = inner(options, catalog, approver, questioner, notify)?;
        let (provider_catalog, provider_route) =
            kloop_core::provider_route::ProviderCatalog::from_provider(
                "mock",
                Provider::mock_scripted(vec![
                    MockTurn::PartialError(vec![text("half answer")], "stream dropped".into()),
                    MockTurn::Blocks(vec![text(" and the rest")]),
                ]),
                cfg.provider_route.model(),
                cfg.provider_route.allowed_models().to_vec(),
            )
            .map_err(anyhow::Error::msg)?;
        cfg.provider_catalog = provider_catalog;
        cfg.provider_route = provider_route;
        Ok(cfg)
    })
}

fn recording_factory(
    turns: Vec<Vec<AssistantBlock>>,
    offload: PathBuf,
    seen: Arc<Mutex<Vec<ThreadStartOptions>>>,
) -> ConfigFactory {
    let inner = factory(turns, offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        seen.lock().unwrap().push(options.clone());
        inner(options, catalog, approver, questioner, notify)
    })
}

fn switch_factory(
    offload: PathBuf,
    seen_a: Arc<Mutex<Vec<kloop_provider::MockRequest>>>,
    seen_b: Arc<Mutex<Vec<kloop_provider::MockRequest>>>,
) -> ConfigFactory {
    scripted_switch_factory(offload, seen_a, seen_b, Vec::new())
}

fn scripted_switch_factory(
    offload: PathBuf,
    seen_a: Arc<Mutex<Vec<kloop_provider::MockRequest>>>,
    seen_b: Arc<Mutex<Vec<kloop_provider::MockRequest>>>,
    scripts: Vec<Vec<kloop_provider::MockTurn>>,
) -> ConfigFactory {
    let inner = factory(Vec::new(), offload, false);
    let scripts = Mutex::new(std::collections::VecDeque::from(scripts));
    Arc::new(move |options, catalog, approver, questioner, notify| {
        let selected_provider = options.provider_id.clone().unwrap_or_else(|| "a".into());
        let selected_model = options.model.clone().unwrap_or_else(|| "shared".into());
        let mut cfg = inner(options, catalog, approver, questioner, notify)?;
        let provider_a = Provider::Mock {
            turns: Mutex::new(
                scripts
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| vec![kloop_provider::MockTurn::Blocks(vec![text("from a")])])
                    .into(),
            ),
            seen: Arc::clone(&seen_a),
        };
        let provider_b = Provider::Mock {
            turns: Mutex::new(vec![kloop_provider::MockTurn::Blocks(vec![text("from b")])].into()),
            seen: Arc::clone(&seen_b),
        };
        let entry = |id: &str, provider: Provider| {
            let provider = Arc::new(Mutex::new(Some(provider)));
            kloop_core::provider_route::ProviderCatalogEntry {
                id: id.into(),
                api_family: kloop_protocol::ProviderApiFamily::Mock,
                endpoint_fingerprint: Provider::mock(Vec::new()).endpoint_fingerprint(),
                default_model: "shared".into(),
                models: vec!["shared".into(), format!("{id}-other"), "m".into()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                default_effort: None,
                factory: Arc::new(move || {
                    provider
                        .lock()
                        .unwrap()
                        .take()
                        .ok_or(kloop_protocol::ProviderAvailabilityCode::InvalidConfiguration)
                }),
            }
        };
        let catalog = Arc::new(
            kloop_core::provider_route::ProviderCatalog::new(vec![
                entry("a", provider_a),
                entry("b", provider_b),
            ])
            .map_err(anyhow::Error::msg)?,
        );
        let route = catalog
            .initial_route(&selected_provider, Some(&selected_model))
            .map_err(anyhow::Error::new)?;
        cfg.provider_catalog = catalog;
        cfg.provider_route = route;
        Ok(cfg)
    })
}

/// A catalog whose configured providers can change between server restarts —
/// the shape of a user editing `~/.kloop/config.toml` between two sessions. An
/// explicitly named provider must resolve (like the real factory); nothing else
/// is assumed about what the thread was written on.
fn renaming_factory(offload: PathBuf, configured: Arc<Mutex<Vec<String>>>) -> ConfigFactory {
    let inner = factory(Vec::new(), offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        // `thread/start`'s explicit choice, if any; a reopened thread carries
        // none and takes the first configured provider — this fixture's default.
        let requested = options.provider_id.clone();
        let mut cfg = inner(options, catalog, approver, questioner, notify)?;
        let ids = configured.lock().unwrap().clone();
        let entries = ids
            .iter()
            .map(|id| kloop_core::provider_route::ProviderCatalogEntry {
                id: id.clone(),
                api_family: kloop_protocol::ProviderApiFamily::Mock,
                endpoint_fingerprint: Provider::mock(Vec::new()).endpoint_fingerprint(),
                default_model: "shared".into(),
                models: vec!["shared".into()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                default_effort: None,
                factory: Arc::new(|| Ok(Provider::mock(vec![vec![text("answer")]]))),
            })
            .collect();
        let catalog = Arc::new(
            kloop_core::provider_route::ProviderCatalog::new(entries)
                .map_err(anyhow::Error::msg)?,
        );
        let selected = requested.unwrap_or_else(|| ids[0].clone());
        cfg.provider_route = catalog
            .initial_route(&selected, None)
            .map_err(anyhow::Error::new)?;
        cfg.provider_catalog = catalog;
        Ok(cfg)
    })
}

fn real_switch_factory(offload: PathBuf) -> ConfigFactory {
    let inner = factory(Vec::new(), offload, false);
    Arc::new(move |options, catalog, approver, questioner, notify| {
        let provider_id = options
            .provider_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("real route test requires an explicit provider"))?;
        let model = options
            .model
            .clone()
            .ok_or_else(|| anyhow::anyhow!("real route test requires an explicit model"))?;
        let mut cfg = inner(options, Arc::clone(&catalog), approver, questioner, notify)?;
        cfg.provider_route = catalog
            .initial_route(&provider_id, Some(&model))
            .map_err(anyhow::Error::new)?;
        cfg.provider_catalog = catalog;
        cfg.system = "Answer the requested sentinel directly. Do not call tools.".into();
        cfg.max_rounds = Some(3);
        Ok(cfg)
    })
}

fn required_real_env(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| panic!("set {name} to run the ignored real route-switch contract"))
}

async fn run_real_provider_turn(client: &mut TestClient, thread_id: &str, prompt: &str) {
    let request_id = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": prompt}),
        )
        .await;
    let mut accepted = false;
    loop {
        let message = client.recv_with_timeout(Duration::from_secs(600)).await;
        if message["id"] == request_id {
            assert!(
                message.get("error").is_none(),
                "real turn request was rejected"
            );
            accepted = true;
        }
        if message["method"] == "turn/completed" {
            assert!(accepted, "turn completed before its request was accepted");
            assert_eq!(
                message["params"]["turn"]["status"], "completed",
                "real provider turn did not complete"
            );
            return;
        }
    }
}

/// A sweep row's outcome. A rate-limited row is deliberately not `Refused`:
/// measured on a throttled proxy, 429s land on alternating requests while the
/// same levels succeed either side of them, so folding them into "the model
/// refused this level" would invent a contract the endpoint never stated.
#[derive(Debug, PartialEq, Eq)]
enum EffortOutcome {
    Accepted,
    Refused(String),
    RateLimited(String),
}

/// Sample one level, retrying through rate limits before giving up on the row.
async fn probe_real_effort(
    client: &mut TestClient,
    thread_id: &str,
    prompt: &str,
) -> EffortOutcome {
    let mut last = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
        match try_real_provider_turn(client, thread_id, prompt).await {
            Ok(()) => return EffortOutcome::Accepted,
            Err(error) => {
                // A 429 says "later", never "not that value".
                if !error.contains("429") {
                    return EffortOutcome::Refused(error);
                }
                last = error;
            }
        }
    }
    EffortOutcome::RateLimited(last)
}

/// Like [`run_real_provider_turn`] but reports the outcome instead of asserting
/// it — the effort sweep needs to record which levels a live model refuses.
async fn try_real_provider_turn(
    client: &mut TestClient,
    thread_id: &str,
    prompt: &str,
) -> Result<(), String> {
    let request_id = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": prompt}),
        )
        .await;
    loop {
        let message = client.recv_with_timeout(Duration::from_secs(600)).await;
        if message["id"] == request_id {
            assert!(message.get("error").is_none(), "real turn was rejected");
        }
        if message["method"] == "turn/completed" {
            return match message["params"]["turn"]["status"].as_str() {
                Some("completed") => Ok(()),
                _ => Err(message["params"]["turn"]["error"]
                    .as_str()
                    .unwrap_or("unknown provider failure")
                    .to_string()),
            };
        }
    }
}

async fn switch_real_provider(
    client: &mut TestClient,
    thread_id: &str,
    provider_id: &str,
    model: &str,
    expected_revision: u64,
) -> Value {
    let request_id = client
        .request(
            "thread/provider/switch",
            json!({
                "thread_id": thread_id,
                "provider_id": provider_id,
                "model": model,
                "expected_route_revision": expected_revision,
            }),
        )
        .await;
    let mut changed = None;
    loop {
        let message = client.recv_with_timeout(Duration::from_secs(60)).await;
        if message["method"] == "thread/provider/changed"
            && message["params"]["route"]["provider_id"] == provider_id
        {
            changed = Some(message["params"]["route"].clone());
        }
        if message["id"] == request_id {
            assert!(
                message.get("error").is_none(),
                "real provider switch was rejected"
            );
            let route = message["result"]["route"].clone();
            assert_eq!(route["provider_id"], provider_id);
            assert_eq!(route["revision"], expected_revision + 1);
            assert_eq!(changed.as_ref(), Some(&route));
            return route;
        }
    }
}

/// Drive one slash command through `turn/start` and return its `system` output.
/// A command keeps the ordinary turn bracket, so completion is the signal that
/// it ran — unlike `thread/provider/switch`, which has its own transaction.
async fn run_real_command(client: &mut TestClient, thread_id: &str, line: &str) -> String {
    let request_id = client
        .request("turn/start", json!({"thread_id": thread_id, "input": line}))
        .await;
    let mut text = None;
    let mut accepted = false;
    loop {
        let message = client.recv_with_timeout(Duration::from_secs(120)).await;
        if message["id"] == request_id {
            assert!(
                message.get("error").is_none(),
                "slash command request was rejected: {message}"
            );
            accepted = true;
        }
        if message["method"] == "system" {
            text = message["params"]["text"].as_str().map(str::to_string);
        }
        if message["method"] == "turn/completed" {
            assert!(
                accepted,
                "command completed before its request was accepted"
            );
            return text.expect("slash command produced no system output");
        }
    }
}

fn tool_use(id: &str, name: &str, input: Value) -> AssistantBlock {
    AssistantBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    }
}

/// A throwaway git repo (canonical path) to serve as a thread's cwd, so
/// enter_worktree has somewhere to branch from.
fn temp_git_repo(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kloop-srv-wt-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for a in [
        &["init", "-q"][..],
        &["config", "user.email", "t@e.com"],
        &["config", "user.name", "t"],
        &["commit", "--allow-empty", "-qm", "base"],
    ] {
        assert!(
            kloop_core::git::hermetic_command(&root)
                .args(a)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::canonicalize(&root).unwrap()
}

/// Like `factory` but with worktree mode ON and cwd pointed at a real git repo
/// (a bypass gate bound to the same project identity).
fn worktree_factory(
    turns: Vec<Vec<AssistantBlock>>,
    offload: PathBuf,
    cwd: PathBuf,
) -> ConfigFactory {
    Arc::new(move |_options, _catalog, _approver, questioner, _notify| {
        let (provider_catalog, provider_route) =
            kloop_core::provider_route::ProviderCatalog::from_provider(
                "mock",
                Provider::mock(turns.clone()),
                "mock",
                vec!["mock".into()],
            )
            .map_err(anyhow::Error::msg)?;
        let questions = questioner.is_some();
        let inbox = Arc::new(kloop_core::inbox::Inbox::default());
        Ok(Config {
            provider_catalog,
            provider_route,
            context_budget: kloop_core::config::ContextBudgetSource::Pinned,
            system: "test".into(),
            project_instructions: None,
            project_memory: None,
            max_rounds: Some(10),
            cwd: cwd.clone(),
            offload_dir: offload.clone(),
            sessions_dir: offload.with_file_name("sessions"),
            context_window: None,
            permissions: Arc::new(Permissions::new(
                Mode::Bypass,
                &PermissionRules::default(),
                cwd.clone(),
                None,
            )?),
            questioner,
            file_state: Default::default(),
            tool_sources: Vec::new(),
            session_id: String::new(),
            local_agent: kloop_core::agent_mailbox::LocalAgentContext::root(Arc::clone(&inbox)),
            hooks: std::sync::Arc::new(kloop_core::hooks::Hooks::none()),
            background_shells: kloop_core::tools::BackgroundShells::new(),
            shell_programs: std::sync::Arc::new(
                kloop_core::shell_programs::ShellPrograms::test_fixture(),
            ),
            shell_login_env: std::sync::Arc::new(kloop_core::shell_env::ShellLoginEnv::none()),
            powershell_execution_gate: Default::default(),
            sandbox: None,
            agent_types: std::sync::Arc::new(Vec::new()),
            tool_allowlist: None,
            defer_threshold: 30,
            unlocked_tools: Default::default(),
            todos: Default::default(),
            inbox: Arc::clone(&inbox),
            scheduler: kloop_core::scheduler::Scheduler::in_memory(inbox),
            background_executions: Default::default(),
            cleanup_tasks: Default::default(),
            program_limits: Default::default(),
            request_reduction: true,
            skills: Default::default(),
            active_worktree: std::sync::Arc::new(
                kloop_core::worktree::ActiveWorktreeState::default(),
            ),
            surface: kloop_core::config::SurfaceCapabilities {
                questions,
                plan_control: true,
                program: false,
                workflow: true,
                worktree: true,
                scheduler: false,
            },
        })
    })
}

fn methods_for_thread<'a>(log: &'a [Value], thread_id: &str) -> Vec<&'a str> {
    log.iter()
        .filter(|m| m["params"]["thread_id"] == thread_id)
        .filter_map(|m| m["method"].as_str())
        .collect()
}

/// The handshake gates every other method, negotiates the protocol version,
/// and reports structured capabilities.
#[tokio::test]
async fn handshake_gates_and_negotiates() {
    let dirs = test_dirs("handshake");
    let mut client = start_server(
        factory(vec![vec![text("ok")]], dirs.offload.clone(), false),
        &dirs,
    );

    // A method before `initialize` is rejected.
    client.request("thread/start", json!({})).await;
    let err = client.recv().await;
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not initialized")
    );

    // A version we don't speak is a hard error (no silent downgrade).
    client
        .request(
            "initialize",
            json!({"protocol_version": "2.0", "capabilities": {}}),
        )
        .await;
    let err = client.recv().await;
    assert_eq!(err["error"]["code"], -32602);
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unsupported protocol_version")
    );

    // A good handshake reports capabilities and unlocks the rest.
    let caps = client.initialize().await;
    assert_eq!(caps["streaming"], true);
    assert_eq!(
        caps["approvals"],
        json!({"scopes": ["once", "workspace_session", "project"]})
    );
    assert_eq!(caps["providers"], json!({"catalog": true, "switch": true}));
    assert_eq!(caps["config"], json!({"read": true}));
    assert_eq!(caps["skills"], json!({"list": true}));
    assert_eq!(caps["mcp_servers"], json!({"status": true}));
    assert_eq!(
        caps["events"],
        json!({"sequence": true, "sync": true, "snapshot": true})
    );
    assert_eq!(
        caps["threads"],
        json!({"list": true, "read": true, "resume": true, "fork": true})
    );
    let id = client.request("thread/start", json!({})).await;
    let resp = client.recv().await;
    assert_eq!(resp["id"], id);
    assert!(resp["result"]["thread"]["id"].is_string());

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn read_surfaces_are_scoped_safe_and_read_only() {
    let dirs = test_dirs("read-surfaces");
    let project = dirs.root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let project = std::fs::canonicalize(project).unwrap();
    let project_text = project.to_string_lossy().to_string();
    let config_reads = Arc::new(Mutex::new(Vec::new()));
    let skill_reads = Arc::new(Mutex::new(Vec::new()));

    let paths = ServerPaths {
        store: dirs.store.clone(),
    };
    let mut server = ServerConfig::new(
        factory(vec![vec![text("ok")]], dirs.offload.clone(), false),
        paths,
    );
    server.provider_catalog = kloop_core::provider_route::ProviderCatalog::from_provider(
        "mock",
        Provider::mock(Vec::new()),
        "model-default",
        vec!["model-default".into(), "thread-model".into()],
    )
    .unwrap()
    .0;
    server.mcp_servers = vec![
        McpServerStatus {
            name: "memory".into(),
            transport: McpTransportKind::Stdio,
            state: McpServerState::Connected,
            tools: vec![McpToolInfo {
                name: "memory__search".into(),
                description: "Search memory".into(),
            }],
            message: None,
        },
        McpServerStatus {
            name: "remote".into(),
            transport: McpTransportKind::Http,
            state: McpServerState::Unavailable,
            tools: Vec::new(),
            message: Some("connection or tool discovery failed; see engine log".into()),
        },
    ];
    let config_reads_for_reader = config_reads.clone();
    server.config_reader = Arc::new(move |cwd| {
        config_reads_for_reader
            .lock()
            .unwrap()
            .push(cwd.to_path_buf());
        Ok(ConfigSnapshot {
            cwd: cwd.to_string_lossy().to_string(),
            route: Some(kloop_protocol::ActiveProviderRoute {
                revision: 1,
                provider_id: "mock".into(),
                api_family: kloop_protocol::ProviderApiFamily::Mock,
                model: "model-default".into(),
                continuity: kloop_protocol::ReasoningContinuity::Preserved,
                effort: None,
            }),
            permission_mode: "manual".into(),
            context_window: Some(200_000),
            defer_threshold: 30,
            sandbox: SandboxConfigInfo {
                enabled: true,
                allow_network: false,
                auto_allow: true,
            },
            worktree_enabled: true,
        })
    });
    let skill_reads_for_reader = skill_reads.clone();
    let skill_path = project.join(".kloop/skills/review/SKILL.md");
    server.skills_reader = Arc::new(move |cwd| {
        skill_reads_for_reader
            .lock()
            .unwrap()
            .push(cwd.to_path_buf());
        Ok(SkillsSnapshot {
            cwd: cwd.to_string_lossy().to_string(),
            skills: vec![SkillInfo {
                name: "review".into(),
                description: "Review changes".into(),
                path: skill_path.to_string_lossy().to_string(),
                scope: SkillScope::Project,
                context: SkillContext::Fork,
                model: None,
            }],
            warnings: vec!["one malformed skill was skipped".into()],
        })
    });

    let mut client = start_server_with_config(server);
    let caps = client.initialize().await;
    assert_eq!(
        caps,
        json!({
            "approvals": {"scopes": ["once", "workspace_session", "project"]},
            "config": {"read": true},
            "events": {"sequence": true, "snapshot": true, "sync": true},
            "images": true,
            "mcp": true,
            "mcp_servers": {"status": true},
            "providers": {"catalog": true, "switch": true},
            "questions": true,
            "skills": {"list": true},
            "streaming": true,
            "subagents": true,
            "threads": {"fork": true, "list": true, "read": true, "resume": true},
        })
    );

    let id = client.request("provider/catalog/read", json!({})).await;
    assert_eq!(
        client.recv().await,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"providers": [{
                "id": "mock",
                "api_family": "mock",
                "default_model": "model-default",
                "models": ["model-default", "thread-model"],
                "availability": "ready",
            }]},
        })
    );

    let id = client
        .request("config/read", json!({"cwd": project_text}))
        .await;
    assert_eq!(
        client.recv().await,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"config": {
                "cwd": project_text,
                "route": {
                    "revision": 1,
                    "provider_id": "mock",
                    "api_family": "mock",
                    "model": "model-default",
                    "continuity": "preserved",
                },
                "permission_mode": "manual",
                "context_window": 200_000,
                "defer_threshold": 30,
                "sandbox": {
                    "enabled": true,
                    "allow_network": false,
                    "auto_allow": true,
                },
                "worktree_enabled": true,
            }},
        })
    );

    let id = client
        .request(
            "skills/list",
            json!({"cwd": project_text, "force_reload": true}),
        )
        .await;
    assert_eq!(
        client.recv().await,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "cwd": project_text,
                "skills": [{
                    "name": "review",
                    "description": "Review changes",
                    "path": project.join(".kloop/skills/review/SKILL.md"),
                    "scope": "project",
                    "context": "fork",
                    "model": null,
                }],
                "warnings": ["one malformed skill was skipped"],
            },
        })
    );

    let id = client.request("mcp_server_status/list", json!({})).await;
    assert_eq!(
        client.recv().await,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"servers": [
                {
                    "name": "memory",
                    "transport": "stdio",
                    "state": "connected",
                    "tools": [{"name": "memory__search", "description": "Search memory"}],
                    "message": null,
                },
                {
                    "name": "remote",
                    "transport": "http",
                    "state": "unavailable",
                    "tools": [],
                    "message": "connection or tool discovery failed; see engine log",
                },
            ]},
        })
    );

    let id = client
        .request(
            "thread/start",
            json!({"cwd": project_text, "model": "thread-model"}),
        )
        .await;
    let response = client.recv().await;
    assert_eq!(response["id"], id);
    let thread_id = response["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let id = client
        .request("config/read", json!({"thread_id": thread_id}))
        .await;
    let response = client.recv().await;
    assert_eq!(response["id"], id);
    assert_eq!(response["result"]["config"]["cwd"], project_text);
    assert_eq!(
        response["result"]["config"]["route"]["model"],
        "thread-model"
    );

    // Slice 4 is deliberately read-only. No capability advertises mutation and
    // the stale plan-table mention of config/write stays METHOD_NOT_FOUND.
    let id = client.request("config/write", json!({})).await;
    let response = client.recv().await;
    assert_eq!(response["id"], id);
    assert_eq!(response["error"]["code"], -32601);

    assert_eq!(
        *config_reads.lock().unwrap(),
        vec![project.clone(), project.clone()]
    );
    assert_eq!(*skill_reads.lock().unwrap(), vec![project.clone()]);

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn read_surface_params_fail_closed() {
    let dirs = test_dirs("read-params");
    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;

    for (method, params) in [
        ("provider/catalog/read", json!({"unexpected": true})),
        ("mcp_server_status/list", json!([])),
        ("config/read", json!({"thread_id": "x", "cwd": "."})),
        ("config/read", json!({"threadId": "x"})),
        ("skills/list", json!({"force_reload": "yes"})),
        ("skills/list", json!({"cwd": ".", "unexpected": true})),
    ] {
        let id = client.request(method, params).await;
        let response = client.recv().await;
        assert_eq!(response["id"], id);
        assert_eq!(response["error"]["code"], -32602);
    }

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn thread_start_resolves_per_thread_cwd_and_model() {
    let dirs = test_dirs("thread-options");
    let project_a = dirs.root.join("a");
    let project_b = dirs.root.join("b");
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();
    let project_a = std::fs::canonicalize(project_a).unwrap();
    let project_b = std::fs::canonicalize(project_b).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut client = start_server(
        recording_factory(vec![vec![text("ok")]], dirs.offload.clone(), seen.clone()),
        &dirs,
    );
    client.initialize().await;

    for (cwd, model) in [(&project_a, Some("model-a")), (&project_b, Some("model-b"))] {
        let id = client
            .request("thread/start", json!({"cwd": cwd, "model": model}))
            .await;
        let response = client.recv().await;
        assert_eq!(response["id"], id);
        assert!(response["result"]["thread"]["id"].is_string());
    }

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            ThreadStartOptions {
                cwd: project_a,
                provider_id: None,
                model: Some("model-a".into()),
            },
            ThreadStartOptions {
                cwd: project_b,
                provider_id: None,
                model: Some("model-b".into()),
            },
        ]
    );

    for params in [
        json!({"cwd": ""}),
        json!({"cwd": dirs.root.join("missing")}),
        json!({"cwd": dirs.root.join("sessions").join("not-a-dir")}),
        json!({"cwd": 3}),
        json!({"model": ""}),
        json!({"model": 3}),
    ] {
        if let Some(path) = params.get("cwd").and_then(Value::as_str)
            && path.ends_with("not-a-dir")
        {
            if let Some(parent) = std::path::Path::new(path).parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, "x").unwrap();
        }
        let id = client.request("thread/start", params).await;
        let response = client.recv().await;
        assert_eq!(response["id"], id);
        assert_eq!(response["error"]["code"], -32602);
    }
    assert_eq!(seen.lock().unwrap().len(), 2);

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Two servers share one store and start threads for the same projects in the
/// same second. A thread id is looked up in every project, so each must name
/// exactly one transcript in the whole store.
#[tokio::test]
async fn thread_ids_are_unique_across_projects_and_servers() {
    let dirs = test_dirs("same-second-projects");
    let store = SessionStore::global(dirs.root.join("state"));
    let projects = ["a", "b", "c"].map(|name| {
        let project = dirs.root.join(name);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::canonicalize(project).unwrap()
    });
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut client = start_server_with_config(ServerConfig::new(
            factory(vec![vec![text("ok")]], dirs.offload.clone(), false),
            ServerPaths {
                store: store.clone(),
            },
        ));
        client.initialize().await;
        clients.push(client);
    }

    let mut started = std::collections::HashMap::new();
    for (index, client) in clients.iter_mut().enumerate() {
        for project in projects.iter().chain(&projects) {
            let id = client
                .request("thread/start", json!({"cwd": project}))
                .await;
            started.insert((index, id), project);
        }
    }

    let mut threads = std::collections::HashMap::new();
    for (index, client) in clients.iter_mut().enumerate() {
        for _ in 0..projects.len() * 2 {
            let response = client.recv().await;
            assert!(response.get("error").is_none(), "{response}");
            let id = response["result"]["thread"]["id"].as_str().unwrap();
            let project = started[&(index, response["id"].as_i64().unwrap())];
            threads.insert(id.to_string(), project);
        }
    }
    assert_eq!(threads.len(), started.len(), "two threads share an id");
    for (id, project) in threads {
        let file = format!("{id}.jsonl");
        let holders: Vec<PathBuf> = store
            .buckets()
            .into_iter()
            .map(|bucket| bucket.dirs.sessions)
            .filter(|sessions| sessions.join(&file).exists())
            .collect();
        assert_eq!(holders, vec![store.dirs(project).sessions]);
    }

    for client in clients {
        client.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn provider_switch_commits_revision_before_next_turn_and_emits_event() {
    let dirs = test_dirs("provider-switch");
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let mut server = ServerConfig::new(
        switch_factory(
            dirs.offload.clone(),
            Arc::clone(&seen_a),
            Arc::clone(&seen_b),
        ),
        ServerPaths {
            store: dirs.store.clone(),
        },
    );
    server.provider_catalog = Arc::new(
        kloop_core::provider_route::ProviderCatalog::new(vec![
            kloop_core::provider_route::ProviderCatalogEntry {
                id: "a".into(),
                api_family: kloop_protocol::ProviderApiFamily::Mock,
                endpoint_fingerprint: Provider::mock(Vec::new()).endpoint_fingerprint(),
                default_model: "shared".into(),
                models: vec!["shared".into(), "a-other".into()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                default_effort: None,
                factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
            },
            kloop_core::provider_route::ProviderCatalogEntry {
                id: "b".into(),
                api_family: kloop_protocol::ProviderApiFamily::Mock,
                endpoint_fingerprint: Provider::mock(Vec::new()).endpoint_fingerprint(),
                default_model: "shared".into(),
                models: vec!["shared".into(), "b-other".into(), "m".into()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                default_effort: None,
                factory: Arc::new(|| Ok(Provider::mock(Vec::new()))),
            },
        ])
        .unwrap(),
    );
    let mut client = start_server_with_config(server);
    client.initialize().await;
    let start_id = client
        .request(
            "thread/start",
            json!({"provider_id": "a", "model": "shared"}),
        )
        .await;
    let started = client.recv().await;
    assert_eq!(started["id"], start_id);
    let thread_id = started["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(started["result"]["thread"]["route"]["provider_id"], "a");
    assert_eq!(
        started["result"]["thread"]["route"]["continuity"],
        "preserved"
    );

    let switch_id = client
        .request(
            "thread/provider/switch",
            json!({
                "thread_id": thread_id,
                "provider_id": "b",
                // Surrounding whitespace is trimmed before the allowlist
                // lookup, on both the queued switch and the preflight.
                "model": " m ",
                "expected_route_revision": 1,
            }),
        )
        .await;
    let switch_messages = client
        .recv_until(|message| message["id"] == switch_id)
        .await;
    assert!(
        switch_messages.iter().any(|message| {
            message["method"] == "thread/provider/changed"
                && message["params"]["route"]["provider_id"] == "b"
                && message["params"]["route"]["revision"] == 2
                && message["params"]["continuity"] == "preserved"
                && message["params"]["route"]["continuity"] == "preserved"
        }),
        "{switch_messages:?}"
    );
    let switched = switch_messages
        .iter()
        .find(|message| message["id"] == switch_id)
        .unwrap();
    assert_eq!(switched["result"]["route"]["revision"], 2);
    assert_eq!(switched["result"]["route"]["model"], "m");
    assert_eq!(switched["result"]["continuity"], "preserved");
    assert_eq!(switched["result"]["route"]["continuity"], "preserved");
    assert!(seen_a.lock().unwrap().is_empty());
    assert!(seen_b.lock().unwrap().is_empty());

    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "after switch"}),
        )
        .await;
    let turn_messages = client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;
    assert!(seen_a.lock().unwrap().is_empty());
    assert_eq!(seen_b.lock().unwrap().len(), 1, "{turn_messages:?}");

    client
        .request("thread/read", json!({"thread_id": thread_id}))
        .await;
    let read = client.recv().await;
    assert_eq!(read["result"]["thread"]["route"]["provider_id"], "b");
    assert_eq!(read["result"]["thread"]["route"]["revision"], 2);
    assert_eq!(read["result"]["thread"]["route"]["continuity"], "preserved");

    client
        .request("thread/events/sync", json!({"thread_id": thread_id}))
        .await;
    let snapshot = client.recv().await;
    assert_eq!(
        snapshot["result"]["snapshot"]["thread"]["route"],
        json!({
            "revision": 2,
            "provider_id": "b",
            "api_family": "mock",
            "model": "m",
            "continuity": "preserved",
        })
    );
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A `/provider …` idle command publishes the route before its success line:
/// a client that reacts to "provider switched" by reading the route must
/// already see the new one.
#[tokio::test]
async fn a_provider_command_publishes_the_route_before_its_success_line() {
    let dirs = test_dirs("provider-command-order");
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let mut client = start_server(
        switch_factory(
            dirs.offload.clone(),
            Arc::clone(&seen_a),
            Arc::clone(&seen_b),
        ),
        &dirs,
    );
    let thread_id = client.init_and_start().await;

    let start = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "/provider b shared"}),
        )
        .await;
    let log = client.recv_until(|m| m["id"] == start).await;
    let changed = log
        .iter()
        .position(|m| m["method"] == "thread/provider/changed")
        .expect("the switch must announce the route");
    let success = log
        .iter()
        .position(|m| m["method"] == "system")
        .expect("the command still answers with text");
    assert!(
        changed < success,
        "the route must be visible before the success line: {log:?}"
    );
    assert_eq!(log[changed]["params"]["route"]["provider_id"], "b");
    let response = log
        .iter()
        .position(|m| m["id"] == start)
        .expect("turn/start is answered");
    assert!(
        response > success,
        "the answer comes after the command's result, once the thread is free: {log:?}"
    );
    assert_eq!(log[response]["result"], json!({"turn": null}));

    client
        .request("thread/read", json!({"thread_id": thread_id}))
        .await;
    let read = client.recv().await;
    assert_eq!(read["result"]["thread"]["route"]["provider_id"], "b");

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn provider_switch_rejects_busy_operations_and_keeps_threads_isolated() {
    for operation in ["sampling", "compaction"] {
        let dirs = test_dirs(&format!("provider-switch-busy-{operation}"));
        let seen_a = Arc::new(Mutex::new(Vec::new()));
        let seen_b = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let mut script = Vec::new();
        if operation == "compaction" {
            script.extend([
                kloop_provider::MockTurn::Blocks(vec![text(&"old work ".repeat(40_000))]),
                kloop_provider::MockTurn::Blocks(vec![text("recent work")]),
            ]);
        }
        script.push(kloop_provider::MockTurn::Gate {
            started: started_tx,
            release: release_rx,
            blocks: if operation == "sampling" {
                vec![tool_use("todo", "todo_write", json!({"todos": []}))]
            } else {
                vec![text("summary")]
            },
        });
        script.push(kloop_provider::MockTurn::Blocks(vec![text("from a")]));
        let mut client = start_server(
            scripted_switch_factory(
                dirs.offload.clone(),
                Arc::clone(&seen_a),
                Arc::clone(&seen_b),
                vec![script],
            ),
            &dirs,
        );
        let thread_id = client.init_and_start().await;
        let sibling_start = client.request("thread/start", json!({})).await;
        let sibling = client.recv().await;
        assert_eq!(sibling["id"], sibling_start);
        let sibling_id = sibling["result"]["thread"]["id"].as_str().unwrap();
        if operation == "compaction" {
            for input in ["earlier request", "current request"] {
                client
                    .request(
                        "turn/start",
                        json!({"thread_id": thread_id, "input": input}),
                    )
                    .await;
                client
                    .recv_until(|message| message["method"] == "turn/completed")
                    .await;
            }
        }
        client
            .request(
                "turn/start",
                json!({"thread_id": thread_id, "input": if operation == "sampling" { "work" } else { "/compact" }}),
            )
            .await;
        tokio::time::timeout(Duration::from_secs(10), started_rx)
            .await
            .unwrap()
            .unwrap();
        let busy = client
            .request(
                "thread/provider/switch",
                json!({"thread_id": thread_id, "provider_id": "b", "expected_route_revision": 1}),
            )
            .await;
        let messages = client.recv_until(|message| message["id"] == busy).await;
        assert_eq!(messages.last().unwrap()["error"]["data"]["kind"], "busy");
        assert!(
            messages
                .iter()
                .all(|message| message["method"] != "thread/provider/changed")
        );

        let sibling_switch = client
            .request(
                "thread/provider/switch",
                json!({"thread_id": sibling_id, "provider_id": "b", "expected_route_revision": 1}),
            )
            .await;
        let messages = client
            .recv_until(|message| message["id"] == sibling_switch)
            .await;
        assert_eq!(messages.last().unwrap()["result"]["route"]["revision"], 2);
        let changes: Vec<_> = messages
            .iter()
            .filter(|message| message["method"] == "thread/provider/changed")
            .collect();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["params"]["thread_id"], sibling_id);
        assert!(seen_b.lock().unwrap().is_empty());
        client
            .request("thread/read", json!({"thread_id": thread_id}))
            .await;
        let before = client.recv().await;
        assert_eq!(before["result"]["thread"]["route"]["provider_id"], "a");
        assert_eq!(before["result"]["thread"]["route"]["revision"], 1);

        release_tx.send(()).unwrap();
        let messages = client
            .recv_until(|message| message["method"] == "turn/completed")
            .await;
        assert_eq!(
            messages
                .iter()
                .filter(|message| message["method"] == "turn/completed")
                .count(),
            1
        );
        assert_eq!(
            seen_a.lock().unwrap().len(),
            if operation == "sampling" { 2 } else { 3 }
        );
        assert!(seen_b.lock().unwrap().is_empty());
        let switch = client
            .request(
                "thread/provider/switch",
                json!({"thread_id": thread_id, "provider_id": "b", "expected_route_revision": 1}),
            )
            .await;
        let messages = client.recv_until(|message| message["id"] == switch).await;
        assert_eq!(messages.last().unwrap()["result"]["route"]["revision"], 2);
        let path = kloop_core::rollout::session_path(&dirs.sessions, &thread_id);
        let committed = std::fs::read(&path).unwrap();
        for (revision, kind) in [(1, Some("stale_revision")), (2, None)] {
            let request = client
                .request(
                    "thread/provider/switch",
                    json!({"thread_id": thread_id, "provider_id": "b", "expected_route_revision": revision}),
                )
                .await;
            let messages = client.recv_until(|message| message["id"] == request).await;
            assert_eq!(messages.len(), 1);
            match kind {
                Some(kind) => assert_eq!(messages[0]["error"]["data"]["kind"], kind),
                None => assert_eq!(messages[0]["result"]["route"]["revision"], 2),
            }
            assert_eq!(std::fs::read(&path).unwrap(), committed);
        }
        client
            .request(
                "turn/start",
                json!({"thread_id": thread_id, "input": "after switch"}),
            )
            .await;
        client
            .recv_until(|message| message["method"] == "turn/completed")
            .await;
        assert_eq!(seen_b.lock().unwrap().len(), 1);
        client.shutdown().await;
        let restored = kloop_core::rollout::resume_session(&path).unwrap();
        assert_eq!(restored.snapshot.provider_routes.len(), 2);
        assert_eq!(restored.snapshot.provider_routes[1].provider_id, "b");
        let _ = std::fs::remove_dir_all(&dirs.root);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires real Anthropic, OpenAI Chat, and OpenAI Responses credentials"]
async fn real_three_rail_route_switch_contract() {
    let anthropic_key = required_real_env("ANTHROPIC_API_KEY");
    let anthropic_base = required_real_env("ANTHROPIC_BASE_URL")
        .trim_end_matches('/')
        .to_string();
    let anthropic_model = required_real_env("ANTHROPIC_MODEL");
    let responses_key = required_real_env("OPENAI_API_KEY");
    let responses_base = required_real_env("OPENAI_BASE_URL")
        .trim_end_matches('/')
        .to_string();
    let responses_model = required_real_env("OPENAI_MODEL");
    let responses_effort: kloop_protocol::ReasoningEffort = std::env::var("KLOOP_EFFORT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map_or(Ok(kloop_protocol::ReasoningEffort::High), |value| {
            value.parse()
        })
        .expect("KLOOP_EFFORT must name a known effort level");

    let anthropic_factory_key = anthropic_key.clone();
    let anthropic_factory_base = anthropic_base.clone();
    let chat_factory_key = responses_key.clone();
    let chat_factory_base = responses_base.clone();
    let responses_factory_key = responses_key.clone();
    let responses_factory_base = responses_base.clone();
    let catalog = Arc::new(
        kloop_core::provider_route::ProviderCatalog::new(vec![
            kloop_core::provider_route::ProviderCatalogEntry {
                id: "anthropic-real".into(),
                api_family: kloop_protocol::ProviderApiFamily::AnthropicMessages,
                endpoint_fingerprint: Provider::endpoint_fingerprint_for(
                    kloop_protocol::ProviderApiFamily::AnthropicMessages,
                    &anthropic_base,
                ),
                default_model: anthropic_model.clone(),
                models: vec![anthropic_model.clone()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                default_effort: None,
                factory: Arc::new(move || {
                    Ok(Provider::Anthropic {
                        cred: Credential::api_key(anthropic_factory_key.clone()),
                        base: anthropic_factory_base.clone(),
                        prompt_cache: true,
                        thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
                    })
                }),
            },
            kloop_core::provider_route::ProviderCatalogEntry {
                id: "chat-real".into(),
                api_family: kloop_protocol::ProviderApiFamily::OpenAiChatCompletions,
                endpoint_fingerprint: Provider::endpoint_fingerprint_for(
                    kloop_protocol::ProviderApiFamily::OpenAiChatCompletions,
                    &responses_base,
                ),
                default_model: responses_model.clone(),
                models: vec![responses_model.clone()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                default_effort: None,
                factory: Arc::new(move || {
                    Ok(Provider::OpenAiCompat {
                        cred: Credential::bearer(chat_factory_key.clone()),
                        base: chat_factory_base.clone(),
                        output_cap_field: kloop_provider::ChatOutputCapField::MaxTokens,
                    })
                }),
            },
            kloop_core::provider_route::ProviderCatalogEntry {
                id: "responses-real".into(),
                api_family: kloop_protocol::ProviderApiFamily::OpenAiResponses,
                endpoint_fingerprint: Provider::endpoint_fingerprint_for(
                    kloop_protocol::ProviderApiFamily::OpenAiResponses,
                    &responses_base,
                ),
                default_model: responses_model.clone(),
                models: vec![responses_model.clone()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                default_effort: Some(responses_effort),
                factory: Arc::new(move || {
                    Ok(Provider::OpenAiResponses {
                        cred: Credential::bearer(responses_factory_key.clone()),
                        base: responses_factory_base.clone(),
                    })
                }),
            },
        ])
        .unwrap(),
    );

    let dirs = test_dirs("real-provider-switch");
    std::fs::create_dir_all(&dirs.root).unwrap();
    let cwd = std::fs::canonicalize(&dirs.root).unwrap();
    let mut server = ServerConfig::new(
        real_switch_factory(dirs.offload.clone()),
        ServerPaths {
            store: dirs.store.clone(),
        },
    );
    server.provider_catalog = Arc::clone(&catalog);
    let mut client = start_server_with_config(server);
    client.initialize().await;

    let catalog_id = client.request("provider/catalog/read", json!({})).await;
    let catalog_response = client.recv().await;
    assert_eq!(catalog_response["id"], catalog_id);
    let provider_ids = catalog_response["result"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|provider| provider["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        provider_ids,
        ["anthropic-real", "chat-real", "responses-real"]
    );

    let start_id = client
        .request(
            "thread/start",
            json!({
                "cwd": cwd,
                "provider_id": "anthropic-real",
                "model": anthropic_model,
            }),
        )
        .await;
    let started = client.recv_with_timeout(Duration::from_secs(60)).await;
    assert_eq!(started["id"], start_id);
    assert!(started.get("error").is_none(), "real thread start failed");
    let thread_id = started["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        started["result"]["thread"]["route"]["provider_id"],
        "anthropic-real"
    );
    assert_eq!(started["result"]["thread"]["route"]["revision"], 1);

    run_real_provider_turn(
        &mut client,
        &thread_id,
        "Reply exactly ANTHROPIC_ROUTE_A_92 and nothing else.",
    )
    .await;
    let route_chat =
        switch_real_provider(&mut client, &thread_id, "chat-real", &responses_model, 1).await;
    run_real_provider_turn(
        &mut client,
        &thread_id,
        "Reply exactly CHAT_ROUTE_C_92 and nothing else.",
    )
    .await;
    let route_responses = switch_real_provider(
        &mut client,
        &thread_id,
        "responses-real",
        &responses_model,
        2,
    )
    .await;
    run_real_provider_turn(
        &mut client,
        &thread_id,
        "Reply exactly RESPONSES_ROUTE_B_92 and nothing else.",
    )
    .await;
    let route_a = switch_real_provider(
        &mut client,
        &thread_id,
        "anthropic-real",
        &anthropic_model,
        3,
    )
    .await;
    run_real_provider_turn(
        &mut client,
        &thread_id,
        "Reply exactly ANTHROPIC_ROUTE_A_RETURN_92 and nothing else.",
    )
    .await;

    let read_id = client
        .request("thread/read", json!({"thread_id": thread_id}))
        .await;
    let read = loop {
        let message = client.recv().await;
        if message["id"] == read_id {
            break message;
        }
    };
    assert!(
        read.get("error").is_none(),
        "thread/read failed: code={} kind={} message={}",
        read["error"]["code"],
        read["error"]["data"]["kind"],
        read["error"]["message"],
    );
    assert_eq!(read["result"]["thread"]["route"], route_a);
    let public = serde_json::to_string(&read).unwrap();
    for private in [
        anthropic_key.as_str(),
        anthropic_base.as_str(),
        responses_key.as_str(),
        responses_base.as_str(),
        "provider_provenance",
        "endpoint_fingerprint",
    ] {
        assert!(
            !public.contains(private),
            "public thread/read leaked private route data"
        );
    }
    client.shutdown().await;

    let session = dirs.sessions.join(format!("{thread_id}.jsonl"));
    let inspected = kloop_core::rollout::inspect_session(&session).unwrap();
    let snapshot = inspected.snapshot();
    assert_eq!(
        snapshot
            .provider_routes
            .iter()
            .map(|route| (route.route_revision, route.provider_id.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "anthropic-real"),
            (2, "chat-real"),
            (3, "responses-real"),
            (4, "anthropic-real"),
        ]
    );
    let assistants = snapshot
        .messages
        .iter()
        .filter(|message| message.role == kloop_protocol::Role::Assistant)
        .collect::<Vec<_>>();
    assert_eq!(assistants.len(), 4);
    assert_eq!(
        assistants
            .iter()
            .map(|message| {
                let provenance = message.provider_provenance.as_ref().unwrap();
                (provenance.route_revision, provenance.provider_id.as_str())
            })
            .collect::<Vec<_>>(),
        [
            (1, "anthropic-real"),
            (2, "chat-real"),
            (3, "responses-real"),
            (4, "anthropic-real"),
        ]
    );
    let expected_chat_continuity = if assistants[0].has_reasoning() {
        kloop_protocol::ReasoningContinuity::Filtered
    } else {
        kloop_protocol::ReasoningContinuity::Preserved
    };
    assert!(
        !assistants[1].has_reasoning(),
        "Chat assistant history must not contain reasoning"
    );
    let expected_responses_continuity = expected_chat_continuity;
    let expected_a_continuity = if assistants[2].has_reasoning() {
        kloop_protocol::ReasoningContinuity::Filtered
    } else {
        kloop_protocol::ReasoningContinuity::Preserved
    };
    assert_eq!(
        snapshot.provider_routes[1].continuity,
        expected_chat_continuity
    );
    assert_eq!(
        snapshot.provider_routes[2].continuity,
        expected_responses_continuity
    );
    assert_eq!(
        snapshot.provider_routes[3].continuity,
        expected_a_continuity
    );
    assert_eq!(
        route_chat["continuity"],
        serde_json::to_value(expected_chat_continuity).unwrap()
    );
    assert_eq!(
        route_responses["continuity"],
        serde_json::to_value(expected_responses_continuity).unwrap()
    );
    assert_eq!(
        route_a["continuity"],
        serde_json::to_value(expected_a_continuity).unwrap()
    );
    assert_eq!(
        inspected
            .provider_usage()
            .records()
            .iter()
            .map(|record| (record.route_revision, record.provider_id.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "anthropic-real"),
            (2, "chat-real"),
            (3, "responses-real"),
            (4, "anthropic-real"),
        ]
    );

    println!(
        "real route-switch acceptance passed: anthropic({anthropic_model}) -> chat({responses_model}) -> responses({responses_model}) -> anthropic({anthropic_model}); revisions=1,2,3,4; continuity={},{},{}; usage_records=4; public_redaction=pass",
        route_chat["continuity"].as_str().unwrap(),
        route_responses["continuity"].as_str().unwrap(),
        route_a["continuity"].as_str().unwrap(),
    );
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Plan 132. A thread reopens on the configured default, not on whatever it was
/// written on: an in-session `/provider` belongs to the session that ran it.
/// Rebuilding the recorded route as a revision-1 initial route used to refuse
/// the resume outright, and a provider that has since left the configuration
/// used to make the thread unopenable; both now land on today's default with the
/// hop recorded and announced.
#[tokio::test]
async fn reopening_a_thread_starts_on_the_configured_default() {
    let dirs = test_dirs("resume-route-reopen");
    let configured = Arc::new(Mutex::new(vec!["a".to_string(), "b".to_string()]));
    let build = renaming_factory(dirs.offload.clone(), Arc::clone(&configured));

    let mut client = start_server(Arc::clone(&build), &dirs);
    let thread_id = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "q1"}))
        .await;
    client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;
    let switch = client
        .request(
            "thread/provider/switch",
            json!({
                "thread_id": thread_id,
                "provider_id": "b",
                "expected_route_revision": 1,
            }),
        )
        .await;
    let switched = client.recv_until(|message| message["id"] == switch).await;
    let switched = switched
        .iter()
        .find(|message| message["id"] == switch)
        .unwrap();
    assert_eq!(switched["result"]["route"]["revision"], 2);
    client.shutdown().await;

    // `b` is still configured, but the default is `a`: the switch does not
    // outlive its session, and the hop off it is a recorded revision.
    let mut client = start_server(Arc::clone(&build), &dirs);
    client.initialize().await;
    let resume = client
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    let messages = client.recv_until(|message| message["id"] == resume).await;
    let resumed = messages
        .iter()
        .find(|message| message["id"] == resume)
        .unwrap();
    assert_eq!(resumed["result"]["thread"]["route"]["provider_id"], "a");
    assert_eq!(resumed["result"]["thread"]["route"]["revision"], 3);
    assert_eq!(resumed["result"]["message_count"], 2);
    let note = messages
        .iter()
        .find(|message| message["method"] == "note")
        .unwrap_or_else(|| panic!("no reopen note: {messages:?}"));
    assert_eq!(
        note["params"]["text"],
        "session was written on b/shared; reopening on a/shared"
    );
    client.shutdown().await;

    // The same path carries a provider that has left the configuration entirely.
    *configured.lock().unwrap() = vec!["c".to_string()];
    let mut client = start_server(build, &dirs);
    client.initialize().await;
    let resume = client
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    let messages = client.recv_until(|message| message["id"] == resume).await;
    let resumed = messages
        .iter()
        .find(|message| message["id"] == resume)
        .unwrap();
    assert_eq!(resumed["result"]["thread"]["route"]["provider_id"], "c");
    assert_eq!(resumed["result"]["thread"]["route"]["revision"], 4);
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn provider_switch_errors_have_stable_kinds() {
    let dirs = test_dirs("provider-switch-errors");
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let mut client = start_server(
        switch_factory(
            dirs.offload.clone(),
            Arc::clone(&seen_a),
            Arc::clone(&seen_b),
        ),
        &dirs,
    );
    let thread_id = client.init_and_start().await;

    let switch = client
        .request(
            "thread/provider/switch",
            json!({
                "thread_id": thread_id,
                "provider_id": "not-configured",
                "expected_route_revision": 1,
            }),
        )
        .await;
    let messages = client.recv_until(|message| message["id"] == switch).await;
    let response = messages
        .iter()
        .find(|message| message["id"] == switch)
        .unwrap();
    assert_eq!(response["error"]["data"]["kind"], "unknown_provider");

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn thread_read_list_resume_and_fork_preserve_runtime() {
    let dirs = test_dirs("native-history");
    let project = dirs.root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let project = std::fs::canonicalize(project).unwrap();
    let project_text = project.to_string_lossy().to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));

    let mut client = start_server(
        recording_factory(
            vec![vec![text("first answer")]],
            dirs.offload.clone(),
            seen.clone(),
        ),
        &dirs,
    );
    client.initialize().await;
    let start = client
        .request("thread/start", json!({"cwd": project, "model": "model-a"}))
        .await;
    let response = client.recv().await;
    assert_eq!(response["id"], start);
    let thread_id = response["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "q1"}))
        .await;
    client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;

    client
        .request("thread/read", json!({"thread_id": thread_id}))
        .await;
    let read = client.recv().await;
    assert_eq!(read["result"]["thread"]["cwd"], project_text.as_str());
    assert_eq!(read["result"]["thread"]["route"]["model"], "model-a");
    assert_eq!(read["result"]["thread"]["resumable"], true);
    assert_eq!(
        read["result"]["thread"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        read["result"]["thread"]["terminals"][0]["status"],
        "completed"
    );

    client.request("thread/list", json!({"limit": 1})).await;
    let list = client.recv().await;
    assert_eq!(list["result"]["threads"][0]["id"], thread_id);
    assert_eq!(list["result"]["threads"][0]["cwd"], project_text.as_str());
    assert_eq!(list["result"]["threads"][0]["route"]["model"], "model-a");
    assert_eq!(list["result"]["threads"][0]["messages"], 2);
    client.shutdown().await;

    seen.lock().unwrap().clear();
    let mut client = start_server(
        recording_factory(
            vec![vec![text("after restart")]],
            dirs.offload.clone(),
            seen.clone(),
        ),
        &dirs,
    );
    client.initialize().await;
    let resume = client
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    let messages = client.recv_until(|message| message["id"] == resume).await;
    let resumed = messages
        .iter()
        .find(|message| message["id"] == resume)
        .unwrap();
    assert_eq!(resumed["result"]["thread"]["cwd"], project_text.as_str());
    // Reopening starts on the default route rather than the recorded one, and
    // the options carry no provider/model for the factory to reproduce. This
    // fixture's factory declares one model per thread, so the session that ran
    // on `model-a` comes back on the default `mock` as a recorded hop.
    assert_eq!(resumed["result"]["thread"]["route"]["model"], "mock");
    assert_eq!(resumed["result"]["thread"]["route"]["revision"], 2);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[ThreadStartOptions {
            cwd: project.clone(),
            provider_id: None,
            model: None,
        }]
    );

    client
        .request("thread/fork", json!({"thread_id": thread_id}))
        .await;
    let forked = client.recv().await;
    let fork_id = forked["result"]["thread"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("fork response: {forked}"))
        .to_string();
    assert_eq!(forked["result"]["thread"]["cwd"], project_text.as_str());
    // The fork branches off what the resumed thread is already on, so its route
    // is adopted unchanged — no second hop, no new revision.
    assert_eq!(forked["result"]["thread"]["route"]["model"], "mock");
    assert_eq!(forked["result"]["thread"]["route"]["revision"], 2);
    client
        .request("thread/read", json!({"thread_id": fork_id}))
        .await;
    let fork_read = client.recv().await;
    assert_eq!(
        fork_read["result"]["thread"]["forked_from"]["thread_id"],
        thread_id
    );
    assert_eq!(fork_read["result"]["thread"]["cwd"], project_text.as_str());

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn thread_read_strips_reasoning_replay_secrets() {
    let dirs = test_dirs("reasoning-public-projection");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let path = dirs.sessions.join("reasoning.jsonl");
    let mut rollout = Rollout::new(path);
    rollout
        .append_message(&Message::user_text("question"))
        .unwrap();
    rollout
        .append_message(&Message::assistant_from_provider(
            vec![
                ContentBlock::Thinking {
                    thinking: "display summary".into(),
                    signature: "opaque-signature".into(),
                },
                ContentBlock::RedactedThinking {
                    data: "opaque-redacted".into(),
                },
            ],
            kloop_protocol::ProviderResponseProvenance {
                route_revision: 1,
                route_boundary: 3,
                provider_id: "test".into(),
                api_family: kloop_protocol::ProviderApiFamily::Mock,
                endpoint_fingerprint: Provider::mock(Vec::new()).endpoint_fingerprint(),
                model: "mock".into(),
            },
        ))
        .unwrap();
    drop(rollout);

    let mut client = start_server(
        factory(vec![vec![text("unused")]], dirs.offload.clone(), false),
        &dirs,
    );
    client.initialize().await;
    client
        .request("thread/read", json!({"thread_id": "reasoning"}))
        .await;
    let read = client.recv().await;
    let assistant = &read["result"]["thread"]["messages"][1];
    assert!(assistant.get("provider_provenance").is_none());
    assert_eq!(
        assistant["content"],
        json!([{"type": "thinking", "thinking": "display summary"}])
    );
    let wire = serde_json::to_string(&read).unwrap();
    assert!(!wire.contains("opaque-signature"));
    assert!(!wire.contains("opaque-redacted"));

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn legacy_session_without_route_timeline_is_rejected_without_migration() {
    let dirs = test_dirs("legacy-history");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let thread_id = "legacy";
    let path = dirs.sessions.join("legacy.jsonl");
    let mut rollout = Rollout::new(path.clone());
    rollout
        .append_message(&Message::user_text("old question"))
        .unwrap();
    drop(rollout);
    // Drop the provider route line and nothing else: the file still says which
    // format it is written in, so the only thing missing is the route timeline.
    let mut lines: Vec<serde_json::Value> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    lines.remove(0);
    lines[0]["format_version"] = json!(1);
    let legacy = lines
        .iter()
        .map(|line| format!("{line}\n"))
        .collect::<String>();
    std::fs::write(&path, legacy).unwrap();

    let mut client = start_server(
        factory(vec![vec![text("answer")]], dirs.offload.clone(), false),
        &dirs,
    );
    client.initialize().await;
    client
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    let error = client.recv().await;
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("provider route timeline"),
        "{error}"
    );
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A resumed thread is bound to the id the client sent, and scheduled jobs
/// match their session by exact id, so another casing must not open it.
#[tokio::test]
async fn a_thread_id_in_another_casing_is_refused() {
    let dirs = test_dirs("thread-id-casing");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let id = "20260930-120000-3kF9xYzAbCd";
    let cwd = std::fs::canonicalize(&dirs.root).unwrap();
    let mut rollout = Rollout::new_with_runtime_and_route(
        dirs.sessions.join(format!("{id}.jsonl")),
        SessionRuntime {
            cwd: cwd.to_string_lossy().into_owned(),
        },
        &mock_route(),
    )
    .unwrap();
    rollout
        .append_message(&Message::user_text("hello"))
        .unwrap();
    drop(rollout);

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    let other = id.to_ascii_lowercase();
    for method in ["thread/read", "thread/resume", "thread/fork"] {
        let request = client.request(method, json!({"thread_id": other})).await;
        let response = client.recv_until(|m| m["id"] == request).await;
        let error = &response.last().unwrap()["error"]["message"];
        assert!(error.is_string(), "{method} accepted {other}: {response:?}");
    }
    let request = client
        .request("thread/resume", json!({"thread_id": id}))
        .await;
    let response = client.recv_until(|m| m["id"] == request).await;
    assert_eq!(
        response.last().unwrap()["result"]["thread"]["id"],
        id,
        "{response:?}"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn read_methods_do_not_repair_torn_tail() {
    let dirs = test_dirs("read-only-tail");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let path = dirs.sessions.join("torn.jsonl");
    let cwd = std::fs::canonicalize(&dirs.root).unwrap();
    let mut rollout = Rollout::new_with_runtime_and_route(
        path.clone(),
        SessionRuntime {
            cwd: cwd.to_string_lossy().into_owned(),
        },
        &mock_route(),
    )
    .unwrap();
    rollout
        .append_message(&Message::user_text("intact"))
        .unwrap();
    let intact_len = std::fs::metadata(&path).unwrap().len();
    let mut raw = std::fs::read(&path).unwrap();
    raw.extend_from_slice(b"{\"type\":\"message\",\"role\":\"user\"");
    std::fs::write(&path, &raw).unwrap();

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    client
        .request("thread/read", json!({"thread_id": "torn"}))
        .await;
    let read = client.recv().await;
    assert!(read["error"].is_null());
    assert_eq!(std::fs::read(&path).unwrap(), raw);
    client
        .request("thread/resume", json!({"thread_id": "torn"}))
        .await;
    let blocked = client.recv().await;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already active")
    );
    assert_eq!(std::fs::read(&path).unwrap(), raw);
    client.shutdown().await;
    drop(rollout);

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    client
        .request("thread/resume", json!({"thread_id": "torn"}))
        .await;
    let resumed = client.recv().await;
    assert!(resumed["error"].is_null(), "resume failed: {resumed}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), intact_len);
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn client_thread_ids_cannot_escape_sessions_dir() {
    let dirs = test_dirs("safe-thread-id");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let outside = dirs.root.join("outside.jsonl");
    std::fs::write(&outside, b"external bytes").unwrap();
    let absolute = outside.to_string_lossy().into_owned();
    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;

    for (method, params) in [
        ("thread/read", json!({"thread_id": "../outside"})),
        ("thread/resume", json!({"thread_id": "../outside"})),
        ("thread/fork", json!({"thread_id": "../outside"})),
        ("config/read", json!({"thread_id": "../outside"})),
        ("thread/read", json!({"thread_id": absolute})),
        ("thread/read", json!({"thread_id": "a/b"})),
        ("thread/read", json!({"thread_id": ".."})),
    ] {
        client.request(method, params).await;
        let response = client.recv().await;
        assert_eq!(response["error"]["code"], -32602, "{method}: {response}");
    }
    assert_eq!(std::fs::read(&outside).unwrap(), b"external bytes");
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// The thread lifecycle methods name their accepted parameters, like the
/// query methods do: a client that sends one they ignore gets a refusal rather
/// than a silently dropped request.
#[tokio::test]
async fn thread_methods_reject_unknown_parameters() {
    let dirs = test_dirs("thread-unknown-params");
    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    for (method, params) in [
        ("thread/start", json!({"cwd": dirs.root, "resume": true})),
        (
            "thread/resume",
            json!({"thread_id": "missing", "cwd": dirs.root}),
        ),
        (
            "thread/fork",
            json!({"thread_id": "missing", "model": "mock"}),
        ),
    ] {
        client.request(method, params).await;
        let response = client.recv().await;
        assert_eq!(response["error"]["code"], -32602, "{method}: {response}");
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains("does not accept parameter"),
            "{method}: {response}"
        );
    }
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn recovery_repairs_pairing_once_and_preserves_public_shape() {
    let dirs = test_dirs("repair-server");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let path = dirs.sessions.join("repair.jsonl");
    let cwd = std::fs::canonicalize(&dirs.root).unwrap();
    let mut rollout = Rollout::new_with_runtime_and_route(
        path.clone(),
        SessionRuntime {
            cwd: cwd.to_string_lossy().into_owned(),
        },
        &mock_route(),
    )
    .unwrap();
    rollout
        .append_message(&Message::assistant(vec![ContentBlock::ToolUse {
            id: "missing".into(),
            name: "bash".into(),
            input: json!({"command": "true"}),
        }]))
        .unwrap();
    let before = std::fs::read(&path).unwrap();

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    client
        .request("thread/read", json!({"thread_id": "repair"}))
        .await;
    let read = client.recv().await;
    assert_eq!(
        read["result"]["thread"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    client.shutdown().await;
    drop(rollout);

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    client
        .request("thread/resume", json!({"thread_id": "repair"}))
        .await;
    assert!(client.recv().await["error"].is_null());
    let marker_bytes = std::fs::read(&path).unwrap();
    assert!(String::from_utf8_lossy(&marker_bytes).contains("\"type\":\"repaired\""));
    client.shutdown().await;

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    client
        .request("thread/resume", json!({"thread_id": "repair"}))
        .await;
    assert!(client.recv().await["error"].is_null());
    assert_eq!(std::fs::read(&path).unwrap(), marker_bytes);
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn early_prefix_fork_restores_route_and_runtime_at_the_cut() {
    let dirs = test_dirs("fork-runtime-prefix");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let source_id = "legacy-two-turns";
    let source_path = dirs.sessions.join(format!("{source_id}.jsonl"));
    let cwd = std::fs::canonicalize(&dirs.root).unwrap();
    let mut rollout = Rollout::new_with_runtime_and_route(
        source_path.clone(),
        SessionRuntime {
            cwd: cwd.to_string_lossy().into_owned(),
        },
        &mock_route(),
    )
    .unwrap();
    for message in [
        Message::user_text("q1"),
        Message::assistant(vec![ContentBlock::Text { text: "a1".into() }]),
        Message::user_text("q2"),
        Message::assistant(vec![ContentBlock::Text { text: "a2".into() }]),
    ] {
        rollout.append_message(&message).unwrap();
    }
    drop(rollout);

    let source = kloop_core::rollout::load_session_snapshot(&source_path).unwrap();
    assert_eq!(source.runtime.as_ref().unwrap().cwd, cwd.to_string_lossy());
    assert_eq!(source.provider_routes.last().unwrap().provider_id, "mock");
    let cut = kloop_core::rollout::fork_points(&source_path)
        .unwrap()
        .first()
        .expect("two-turn source has an early fork point")
        .seq;

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    let request = client
        .request("thread/fork", json!({"thread_id": source_id, "cut": cut}))
        .await;
    let response = client.recv_until(|message| message["id"] == request).await;
    let fork_id = response
        .iter()
        .find(|message| message["id"] == request)
        .unwrap()["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    client.shutdown().await;

    let fork =
        kloop_core::rollout::load_session_snapshot(&dirs.sessions.join(format!("{fork_id}.jsonl")))
            .unwrap();
    assert_eq!(
        fork.runtime.unwrap().cwd,
        std::fs::canonicalize(&dirs.root).unwrap().to_string_lossy()
    );
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A source whose snapshot has no runtime metadata forks fine, but the fork
/// cannot be resumed (`resume_options` rejects it). The fork file must not
/// survive that failure, or `thread/list` grows one orphan per retry (plan
/// 249).
#[tokio::test]
async fn a_fork_that_cannot_resume_leaves_no_session_file() {
    let dirs = test_dirs("fork-no-runtime");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let source_id = "no-runtime";
    let mut rollout = Rollout::new(dirs.sessions.join(format!("{source_id}.jsonl")));
    rollout.append_message(&Message::user_text("q")).unwrap();
    rollout
        .append_message(&Message::assistant(vec![ContentBlock::Text {
            text: "a".into(),
        }]))
        .unwrap();
    drop(rollout);

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    let files_before = session_jsonl(&dirs.sessions);
    let request = client
        .request("thread/fork", json!({"thread_id": source_id}))
        .await;
    let response = client.recv_until(|message| message["id"] == request).await;
    let reply = response
        .iter()
        .find(|message| message["id"] == request)
        .unwrap();
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("runtime")),
        "{reply}"
    );
    client.shutdown().await;
    assert_eq!(
        session_jsonl(&dirs.sessions),
        files_before,
        "the fork that could not be resumed was removed"
    );
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Session files only: opening a fork for writing also leaves its `.lock`,
/// which is not a session and is not what `thread/list` enumerates.
fn session_jsonl(dir: &std::path::Path) -> Vec<String> {
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    files.sort();
    files
}

/// A thread whose model enters a worktree, writes inside it, and exits: the
/// client gets `thread/cwd/updated` notifications on both switches, the write
/// lands in the tree (not the main repo), and the dirty tree is kept on exit.
#[tokio::test]
async fn worktree_enter_write_exit_notifies_and_isolates() {
    let dirs = test_dirs("worktree");
    let repo = temp_git_repo("srv");
    let turns = vec![
        vec![tool_use("t1", "enter_worktree", json!({"name": "srv"}))],
        vec![tool_use(
            "t2",
            "write_file",
            json!({"path": "s.txt", "content": "S"}),
        )],
        vec![tool_use("t3", "exit_worktree", json!({"action": "keep"}))],
        vec![text("done")],
    ];
    let mut client = start_server(
        worktree_factory(turns, dirs.offload.clone(), repo.clone()),
        &dirs,
    );

    let thread_id = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;

    // Two thread/cwd/updated notifications: enter (branch set) then exit.
    let wt: Vec<&Value> = log
        .iter()
        .filter(|m| m["method"] == "thread/cwd/updated")
        .collect();
    assert_eq!(wt.len(), 2, "enter + exit notifications");
    assert_eq!(wt[0]["params"]["branch"], "kloop-worktree-srv");
    let entered_cwd = wt[0]["params"]["cwd"].as_str().unwrap().replace('\\', "/");
    assert!(entered_cwd.ends_with(".kloop/worktrees/srv"));
    assert_eq!(wt[1]["params"]["branch"], Value::Null);

    // The write landed in the worktree, not the main repo; the dirty tree is
    // kept (model exited with default keep).
    assert!(repo.join(".kloop/worktrees/srv/s.txt").exists());
    assert!(!repo.join("s.txt").exists());

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&repo);
}

/// A model that enters a worktree but never exits: shutdown retains the tree
/// because no explicit remove intent was supplied.
#[tokio::test]
async fn unexited_worktree_is_retained_on_shutdown() {
    let dirs = test_dirs("wt-shutdown");
    let repo = temp_git_repo("noexit");
    let turns = vec![
        vec![tool_use("t1", "enter_worktree", json!({"name": "leak"}))],
        vec![text("entered, not exiting")],
    ];
    let mut client = start_server(
        worktree_factory(turns, dirs.offload.clone(), repo.clone()),
        &dirs,
    );
    let thread_id = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;
    assert!(
        repo.join(".kloop/worktrees/leak").exists(),
        "tree exists mid-session"
    );

    // Shutdown closes the turn channel; without explicit remove intent the
    // worker restores the base cwd and retains the clean tree.
    client.shutdown().await;
    assert!(
        repo.join(".kloop/worktrees/leak").exists(),
        "clean tree retained on shutdown"
    );
    let _ = std::fs::remove_dir_all(&repo);
}

#[tokio::test]
async fn turn_streams_item_events_and_completes() {
    let dirs = test_dirs("stream");
    let mut client = start_server(
        factory(vec![vec![text("hello there")]], dirs.offload.clone(), false),
        &dirs,
    );

    let thread_id = client.init_and_start().await;
    let turn_id = client
        .request("turn/start", json!({"thread_id": thread_id, "input": "hi"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;

    // The turn/start response carries the allocated turn id; the thread's
    // notifications are the assistant message's full item lifecycle bracketed
    // by turn/started and turn/completed, with a token-usage update per round
    // and one more before the close.
    let turn = log
        .iter()
        .find(|m| m["id"] == turn_id)
        .expect("turn/start response");
    let allocated = turn["result"]["turn"]["id"].as_u64().unwrap();
    assert_eq!(
        methods_for_thread(&log, &thread_id),
        vec![
            "turn/started",
            "item/started",
            "item/delta",
            "item/completed",
            // Twice: the agent loop publishes the context size at every round
            // boundary, then the turn bracket repeats the post-turn total.
            "thread/token_usage/updated",
            "thread/token_usage/updated",
            "turn/completed",
        ]
    );
    let sequenced = log
        .iter()
        .filter(|message| message["params"]["thread_id"] == thread_id)
        .collect::<Vec<_>>();
    let generation = sequenced[0]["params"]["event_generation"]
        .as_str()
        .expect("event generation")
        .to_string();
    assert!(!generation.is_empty());
    for (index, message) in sequenced.iter().enumerate() {
        assert_eq!(message["params"]["event_generation"], generation);
        assert_eq!(message["params"]["seq"], (index + 1).to_string());
    }
    // Every item event carries the turn id.
    for m in &log {
        if let Some(t) = m["params"]["turn_id"].as_u64() {
            assert_eq!(t, allocated);
        }
    }
    // The delta streamed the assistant text; the completed item carries the
    // finalized text.
    let delta = log
        .iter()
        .find(|m| m["method"] == "item/delta")
        .expect("a text delta");
    assert_eq!(delta["params"]["channel"], "text");
    assert_eq!(delta["params"]["text"], "hello there");
    let completed = log
        .iter()
        .find(|m| m["method"] == "item/completed")
        .unwrap();
    assert_eq!(completed["params"]["item"]["type"], "assistant_message");
    assert_eq!(completed["params"]["item"]["text"], "hello there");
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "completed");

    client.shutdown().await;
    // The session was persisted: user message + assistant reply.
    let messages =
        kloop_core::rollout::load_session(&dirs.sessions.join(format!("{thread_id}.jsonl")))
            .unwrap();
    assert_eq!(messages.len(), 2);
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn event_sync_replays_then_resume_changes_generation_and_snapshots_history() {
    let dirs = test_dirs("event-sync");
    let mut client = start_server(
        factory(
            vec![vec![text("first reply")], vec![text("second reply")]],
            dirs.offload.clone(),
            false,
        ),
        &dirs,
    );
    let thread_id = client.init_and_start().await;

    let sync_id = client
        .request("thread/events/sync", json!({"thread_id": thread_id}))
        .await;
    let initial = client.recv().await;
    assert_eq!(initial["id"], sync_id);
    assert_eq!(initial["result"]["mode"], "snapshot");
    assert_eq!(initial["result"]["reason"], "initial");
    assert_eq!(initial["result"]["high_water_seq"], "0");
    assert_eq!(initial["result"]["snapshot"]["schema_version"], 1);
    assert_eq!(
        initial["result"]["snapshot"]["recovery"],
        json!({"source": "fresh", "volatile_state": "live"})
    );
    let initial_cursor = initial["result"]["event_cursor"].clone();
    let generation = initial_cursor["generation"].as_str().unwrap().to_string();

    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "first input"}),
        )
        .await;
    let live = client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;
    let live_events = live
        .iter()
        .filter(|message| message["params"]["thread_id"] == thread_id)
        .map(|message| {
            json!({
                "method": message["method"].clone(),
                "params": message["params"].clone(),
            })
        })
        .collect::<Vec<_>>();
    assert!(!live_events.is_empty());

    let replay_id = client
        .request(
            "thread/events/sync",
            json!({"thread_id": thread_id, "event_cursor": initial_cursor}),
        )
        .await;
    let replay = client.recv().await;
    assert_eq!(replay["id"], replay_id);
    assert_eq!(replay["result"]["mode"], "replay");
    assert_eq!(replay["result"]["generation"], generation);
    assert_eq!(replay["result"]["events"], json!(live_events));
    let high_water_cursor = replay["result"]["event_cursor"].clone();

    let current_id = client
        .request(
            "thread/events/sync",
            json!({"thread_id": thread_id, "event_cursor": high_water_cursor.clone()}),
        )
        .await;
    let current = client.recv().await;
    assert_eq!(current["id"], current_id);
    assert_eq!(current["result"]["mode"], "replay");
    assert_eq!(current["result"]["events"], json!([]));

    let snapshot_id = client
        .request("thread/events/sync", json!({"thread_id": thread_id}))
        .await;
    let snapshot = client.recv().await;
    assert_eq!(snapshot["id"], snapshot_id);
    assert_eq!(
        snapshot["result"]["snapshot"]["tail"]["turns"][0]["input"],
        json!([{"type": "text", "text": "first input"}])
    );
    assert_eq!(
        snapshot["result"]["snapshot"]["tail"]["turns"][0]["items"][0]["text"],
        "first reply"
    );

    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "second input"}),
        )
        .await;
    let second_live = client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;
    let first_second_seq = second_live
        .iter()
        .find_map(|message| message["params"]["seq"].as_str())
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let first_high_water = high_water_cursor["seq"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert_eq!(first_second_seq, first_high_water + 1);

    for bad_cursor in [
        json!({"thread_id": thread_id, "generation": generation, "seq": 1}),
        json!({"thread_id": "other", "generation": generation, "seq": "0"}),
        json!({"thread_id": thread_id, "generation": generation, "seq": "18446744073709551616"}),
        json!({"thread_id": thread_id, "generation": generation, "seq": "999999"}),
    ] {
        let id = client
            .request(
                "thread/events/sync",
                json!({"thread_id": thread_id, "event_cursor": bad_cursor}),
            )
            .await;
        let error = client.recv().await;
        assert_eq!(error["id"], id);
        assert_eq!(error["error"]["code"], -32602);
    }

    client.shutdown().await;

    let mut resumed = start_server(
        factory(vec![vec![text("unused")]], dirs.offload.clone(), false),
        &dirs,
    );
    resumed.initialize().await;
    let resume_id = resumed
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    assert_eq!(resumed.recv().await["id"], resume_id);
    let changed_id = resumed
        .request(
            "thread/events/sync",
            json!({"thread_id": thread_id, "event_cursor": high_water_cursor}),
        )
        .await;
    let changed = resumed.recv().await;
    assert_eq!(changed["id"], changed_id);
    assert_eq!(changed["result"]["mode"], "snapshot");
    assert_eq!(changed["result"]["reason"], "generation_changed");
    assert_ne!(changed["result"]["generation"], generation);
    assert_eq!(
        changed["result"]["snapshot"]["recovery"],
        json!({"source": "resumed", "volatile_state": "reset"})
    );
    assert_eq!(
        changed["result"]["snapshot"]["history"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(changed["result"]["snapshot"]["tail"]["turns"], json!([]));

    resumed.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn scheduled_idle_delivery_allocates_the_next_turn_id() {
    let dirs = test_dirs("scheduled-delivery");
    let clock = kloop_core::scheduler::ManualClock::new(0);
    let turns = vec![
        vec![tool_use(
            "schedule",
            "schedule_wakeup",
            json!({
                "delay_seconds": 60,
                "reason": "deterministic test",
                "prompt": "timer work",
            }),
        )],
        vec![text("ordinary turn done")],
        vec![text("timer answer")],
    ];
    let mut client = start_server(
        clocked_scheduler_factory(turns, dirs.offload.clone(), clock.clone()),
        &dirs,
    );
    let thread_id = client.init_and_start().await;
    let request_id = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "start timer"}),
        )
        .await;
    let first_log = client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;
    let first_turn_id = first_log
        .iter()
        .find(|message| message["id"] == request_id)
        .unwrap()["result"]["turn"]["id"]
        .as_u64()
        .unwrap();
    assert!(first_log.iter().any(|message| {
        message["method"] == "thread/scheduler/updated"
            && message["params"]["task"]["origin"] == "loop_wakeup"
            && message["params"]["task"]["status"] == "scheduled"
    }));

    clock.set(60_000);
    let delivery = client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;
    let started = delivery
        .iter()
        .find(|message| message["method"] == "turn/started")
        .expect("scheduled turn/started");
    let delivery_turn_id = started["params"]["turn"]["id"].as_u64().unwrap();
    assert_eq!(delivery_turn_id, first_turn_id + 1);
    assert!(delivery.iter().any(|message| {
        message["method"] == "thread/scheduler/updated"
            && message["params"]["task"]["origin"] == "loop_wakeup"
            && message["params"]["task"]["status"] == "fired"
            && message["params"].get("turn_id").is_none()
    }));
    for message in &delivery {
        if matches!(
            message["method"].as_str(),
            Some("item/started" | "item/delta" | "item/completed")
        ) {
            assert_eq!(message["params"]["turn_id"], delivery_turn_id);
        }
    }
    let completed = delivery.last().unwrap();
    assert_eq!(completed["params"]["turn"]["id"], delivery_turn_id);
    assert!(delivery.iter().any(|message| {
        message["method"] == "item/delta" && message["params"]["text"] == "timer answer"
    }));

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// `todo_write` uses the ordinary tool_call lifecycle; the native wire has no
/// task-board or retired todo item type.
///
/// Per-thread registry isolation was pinned here while a write returned a
/// per-registry ID. Plan 188 made every call a whole-table overwrite, so the
/// result is the table the caller just sent whether or not the registry is
/// shared — the property is no longer observable from the wire, and the core
/// registry test is what pins it now.
#[tokio::test]
async fn todo_write_surfaces_as_an_ordinary_tool_call() {
    let dirs = test_dirs("task-write");
    let input = json!({"todos":[{"subject":"Parse","status":"in_progress"}]});
    let turns = vec![
        vec![tool_use("t1", "todo_write", input.clone())],
        vec![text("done")],
    ];
    let mut client = start_server(factory(turns, dirs.offload.clone(), false), &dirs);

    let thread_id = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;

    assert!(
        !log.iter()
            .any(|message| message["params"]["item"]["type"] == "todo"),
        "the retired todo item type must be absent: {log:?}"
    );
    assert!(
        !log.iter().any(|message| {
            message["method"]
                .as_str()
                .is_some_and(|method| method.to_ascii_lowercase().contains("taskgraph"))
                || matches!(
                    message["params"]["item"]["type"].as_str(),
                    Some("task" | "task_graph")
                )
        }),
        "the internal todo snapshot must not become public wire: {log:?}"
    );
    let calls = log
        .iter()
        .filter(|message| {
            message["params"]["item"]["type"] == "tool_call"
                && message["params"]["item"]["name"] == "todo_write"
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2, "started and completed tool_call: {log:?}");
    assert_eq!(calls[0]["method"], "item/started");
    assert_eq!(calls[0]["params"]["item"]["input"], input);
    assert_eq!(calls[1]["method"], "item/completed");
    assert_eq!(calls[1]["params"]["item"]["status"], "completed");
    let output: Value =
        serde_json::from_str(calls[1]["params"]["item"]["output"].as_str().unwrap()).unwrap();
    assert_eq!(output, input);

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn partial_stream_is_sealed_then_continued_and_stays_recoverable() {
    let dirs = test_dirs("partial-history");
    let mut client = start_server(partial_factory(dirs.offload.clone()), &dirs);
    let thread_id = client.init_and_start().await;

    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "answer"}),
        )
        .await;
    let log = client
        .recv_until(|message| message["method"] == "turn/completed")
        .await;
    // The transient drop is resumed, so the turn ends normally — but the wire
    // contract this test guards is unchanged: one terminal, and the interrupted
    // item sealed exactly once rather than left open or re-opened.
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "completed");
    assert_eq!(
        log.iter()
            .filter(|message| message["method"] == "turn/completed")
            .count(),
        1,
        "the turn has exactly one terminal notification"
    );
    let completed_items: Vec<&Value> = log
        .iter()
        .filter(|message| message["method"] == "item/completed")
        .collect();
    assert_eq!(
        completed_items.len(),
        2,
        "the sealed partial and the continuation are each completed once"
    );

    client
        .request("thread/read", json!({"thread_id": thread_id}))
        .await;
    let read = client.recv().await;
    let thread = &read["result"]["thread"];
    // The partial survives a fresh read: it is a real assistant message in the
    // thread, followed by the nudge and the continuation.
    assert_eq!(thread["messages"].as_array().unwrap().len(), 4);
    assert_eq!(thread["messages"][1]["content"][0]["text"], "half answer");
    assert_eq!(thread["messages"][3]["content"][0]["text"], " and the rest");
    assert_eq!(
        thread["terminals"],
        json!([{
            "after_message": 4,
            "status": "completed",
        }])
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A run_agent call surfaces the sub-agent lifecycle on the wire: a `sub_agent`
/// brackets it, and the sub-agent's own tool calls carry an "agent" field while
/// the main agent's calls stay unadorned.
#[tokio::test]
async fn subagent_items_carry_the_agent_label() {
    let dirs = test_dirs("subagent");
    let script = vec![
        // main: spawn the sub-agent
        vec![tool_use("t1", "run_agent", json!({"prompt": "sub work"}))],
        // consumed by the sub-agent: one tool call, then its answer
        vec![tool_use("s1", "bash", json!({"command": "echo hi"}))],
        vec![text("sub result")],
        // main wraps up
        vec![text("done")],
    ];
    let mut client = start_server(factory(script, dirs.offload.clone(), false), &dirs);

    let thread_id = client.init_and_start().await;
    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "delegate"}),
        )
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;

    let started = log
        .iter()
        .find(|m| m["method"] == "item/started" && m["params"]["item"]["type"] == "sub_agent")
        .expect("sub_agent started item");
    let label = started["params"]["item"]["label"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(label.starts_with("agent-"), "got {label}");
    assert_eq!(started["params"]["item"]["task"], "sub work");

    // The main agent's task row has no agent field; the sub-agent's bash row
    // (and its completion) carries the label.
    let task_row = log
        .iter()
        .find(|m| {
            m["params"]["item"]["type"] == "tool_call" && m["params"]["item"]["name"] == "run_agent"
        })
        .unwrap();
    assert!(task_row["params"]["item"].get("agent").is_none());
    let bash_row = log
        .iter()
        .find(|m| {
            m["params"]["item"]["type"] == "tool_call" && m["params"]["item"]["name"] == "bash"
        })
        .unwrap();
    assert_eq!(bash_row["params"]["item"]["agent"], label.as_str());
    assert!(log.iter().any(|m| m["method"] == "item/completed"
        && m["params"]["item"]["type"] == "sub_agent"
        && m["params"]["item"]["label"] == label.as_str()
        && m["params"]["item"]["status"] == "completed"));

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn approval_declined_then_accepted() {
    let dirs = test_dirs("approval");
    let target = dirs.root.join("approved.txt");
    let tool_turn = vec![tool_use(
        "t1",
        "write_file",
        json!({"path": target.to_str().unwrap(), "content": "x"}),
    )];
    let script = vec![
        tool_turn.clone(),
        vec![text("after deny")],
        tool_turn,
        vec![text("after allow")],
    ];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);

    let thread_id = client.init_and_start().await;

    // Turn 1: the write_file call must come back as a server reverse request
    // with a file_change kind (it carries a diff preview).
    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "write it"}),
        )
        .await;
    let log = client
        .recv_until(|m| m["method"] == "approval/request")
        .await;
    let request = log.last().unwrap();
    let srv_id = request["id"].as_i64().unwrap();
    assert!(request["params"].get("event_generation").is_none());
    assert!(request["params"].get("seq").is_none());
    assert_eq!(request["params"]["kind"], "file_change");
    assert!(
        request["params"]["description"]
            .as_str()
            .unwrap()
            .contains("write_file")
    );
    assert_eq!(
        request["params"]["approval_scopes"],
        json!(["once", "workspace_session"])
    );
    assert!(request["params"]["remember_rules"].is_array());
    // The change preview reaches the client (a fresh path is a new file).
    assert_eq!(request["params"]["preview"], "(new file)\n+1  x");

    client.request("thread/list", json!({})).await;
    let list = client.recv().await;
    let active = list["result"]["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == thread_id)
        .unwrap();
    assert_eq!(active["in_progress"], true);
    let files_before = std::fs::read_dir(&dirs.sessions).unwrap().count();
    client
        .request("thread/fork", json!({"thread_id": thread_id}))
        .await;
    let fork_error = client.recv().await;
    assert!(
        fork_error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("while a turn is running")
    );
    assert_eq!(
        std::fs::read_dir(&dirs.sessions).unwrap().count(),
        files_before,
        "a rejected running fork must not create a rollout"
    );

    client
        .send(json!({"jsonrpc": "2.0", "id": srv_id, "result": {"decision": "decline"}}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert!(
        log.iter().any(|m| m["method"] == "item/completed"
            && m["params"]["item"]["type"] == "tool_call"
            && m["params"]["item"]["status"] == "failed"),
        "declined call must surface as a failed tool item: {log:?}"
    );
    assert!(!target.exists(), "decline must block the write");

    // Turn 2: same call, accepted this time.
    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "again"}),
        )
        .await;
    let log = client
        .recv_until(|m| m["method"] == "approval/request")
        .await;
    let srv_id = log.last().unwrap()["id"].as_i64().unwrap();
    client
        .send(json!({"jsonrpc": "2.0", "id": srv_id, "result": {"decision": "accept"}}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert!(log.iter().any(|m| m["method"] == "item/completed"
        && m["params"]["item"]["type"] == "tool_call"
        && m["params"]["item"]["status"] == "completed"));
    assert!(target.exists(), "accept must let the write through");

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Plan 216, codex's two refusals: `cancel` refuses the call AND ends the turn
/// (`stopped`), and so does a reply the client did not clearly give; `decline`
/// refuses the call and the model carries on. The script holds a reply after
/// every call, so a turn that did not stop would go on to consume it.
#[tokio::test]
async fn approval_cancel_or_a_bad_reply_stops_the_turn_but_decline_goes_on() {
    let dirs = test_dirs("approvalstop");
    let target = dirs.root.join("never.txt");
    let tool_turn = vec![tool_use(
        "t1",
        "write_file",
        json!({"path": target.to_str().unwrap(), "content": "x"}),
    )];
    let script = vec![
        tool_turn.clone(),
        tool_turn.clone(),
        tool_turn,
        vec![text("after decline")],
    ];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);
    let thread_id = client.init_and_start().await;

    for (answer, status) in [
        (json!({"decision": "cancel"}), "stopped"),
        (json!({"decision": 7}), "stopped"),
        (json!({"decision": "decline"}), "completed"),
    ] {
        client
            .request(
                "turn/start",
                json!({"thread_id": thread_id, "input": "write it"}),
            )
            .await;
        let log = client
            .recv_until(|m| m["method"] == "approval/request")
            .await;
        let srv_id = log.last().unwrap()["id"].as_i64().unwrap();
        client
            .send(json!({"jsonrpc": "2.0", "id": srv_id, "result": answer}))
            .await;
        let log = client.recv_until(|m| m["method"] == "turn/completed").await;
        assert_eq!(
            log.last().unwrap()["params"]["turn"]["status"],
            status,
            "{answer}: {log:?}"
        );
        assert!(
            !log.iter().any(|m| m["method"] == "approval/request"),
            "{answer}: asked again in the same turn: {log:?}"
        );
    }
    assert!(!target.exists());

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A plan awaiting sign-off is its own kind of approval. It used to arrive as
/// `file_change`, because the wire read the kind off the preview's presence and
/// a plan is the only other thing that carries one (plan 194).
#[tokio::test]
async fn plan_approval_is_not_reported_as_a_file_change() {
    let dirs = test_dirs("planapproval");
    let plan = "## Plan\n\n- read the parser\n- rewrite it";
    let script = vec![
        vec![tool_use("t1", "enter_plan_mode", json!({}))],
        vec![tool_use("t2", "exit_plan_mode", json!({"plan": plan}))],
        vec![text("still planning")],
    ];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);
    let thread_id = client.init_and_start().await;

    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "plan it"}),
        )
        .await;
    let log = client
        .recv_until(|m| m["method"] == "approval/request")
        .await;
    let request = log.last().unwrap();
    assert_eq!(request["params"]["kind"], "plan");
    // The whole plan reaches the client, verbatim — its markdown intact, not
    // pre-formatted as a diff.
    assert_eq!(request["params"]["preview"], plan);

    let srv_id = request["id"].as_i64().unwrap();
    client
        .send(json!({"jsonrpc": "2.0", "id": srv_id, "result": {"decision": "decline"}}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    // A declined plan is not a failed call: the model asked and got "not yet".
    assert!(
        log.iter().any(|m| m["method"] == "item/completed"
            && m["params"]["item"]["type"] == "tool_call"
            && m["params"]["item"]["status"] == "completed"),
        "a declined plan keeps planning rather than failing: {log:?}"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn negotiated_questions_round_trip_multiple_answers() {
    let dirs = test_dirs("questions");
    let ask = tool_use(
        "q1",
        "ask_user_question",
        json!({
            "questions": [
                {
                    "question": "Choose one",
                    "header": "Single",
                    "options": [
                        {"label": "A", "description": "first", "preview": "preview A"},
                        {"label": "B", "description": "second"}
                    ],
                    "multi_select": false
                },
                {
                    "question": "Choose several",
                    "header": "Multi",
                    "options": [
                        {"label": "X", "description": "x"},
                        {"label": "Y", "description": "y"}
                    ],
                    "multi_select": true
                }
            ]
        }),
    );
    let mut client = start_server(
        factory(
            vec![vec![ask], vec![text("answers received")]],
            dirs.offload.clone(),
            false,
        ),
        &dirs,
    );
    let thread_id = client.init_questions_and_start().await;
    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "ask"}),
        )
        .await;

    let log = client
        .recv_until(|message| message["method"] == "question/request")
        .await;
    let first = log.last().unwrap();
    assert_eq!(first["params"]["thread_id"], thread_id);
    assert_eq!(first["params"]["turn_id"], 1);
    assert_eq!(first["params"]["question_index"], 0);
    assert_eq!(first["params"]["question"]["header"], "Single");
    assert_eq!(
        first["params"]["question"]["options"][0]["preview"],
        "preview A"
    );
    let first_id = first["id"].as_i64().unwrap();
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": first_id,
            "result": {"outcome": "answered", "selected": [1]}
        }))
        .await;

    let second = client
        .recv_until(|message| message["method"] == "question/request")
        .await
        .pop()
        .unwrap();
    assert_eq!(second["params"]["question_index"], 1);
    assert_eq!(second["params"]["question"]["multi_select"], true);
    let second_id = second["id"].as_i64().unwrap();
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": second_id,
            "result": {"outcome": "answered", "selected": [0, 1], "other": "Z"}
        }))
        .await;

    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert!(log.iter().any(|m| {
        m["method"] == "item/completed"
            && m["params"]["item"]["name"] == "ask_user_question"
            && m["params"]["item"]["status"] == "completed"
    }));
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn missing_question_capability_fails_closed_without_reverse_request() {
    let dirs = test_dirs("questions-unsupported");
    let ask = tool_use(
        "q1",
        "ask_user_question",
        json!({
            "questions": [{
                "question": "Choose",
                "header": "Choice",
                "options": [
                    {"label": "A", "description": "first"},
                    {"label": "B", "description": "second"}
                ],
                "multi_select": false
            }]
        }),
    );
    let mut client = start_server(
        factory(
            vec![vec![ask], vec![text("continued")]],
            dirs.offload.clone(),
            false,
        ),
        &dirs,
    );
    let thread_id = client.init_and_start().await;
    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "ask"}),
        )
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert!(!log.iter().any(|m| m["method"] == "question/request"));
    assert!(log.iter().any(|m| {
        m["method"] == "item/completed"
            && m["params"]["item"]["name"] == "ask_user_question"
            && m["params"]["item"]["status"] == "failed"
    }));
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// `turn/steer` pushed while a turn is hung at an approval gate is delivered
/// into that same turn: the worker drains the inbox at the next round boundary,
/// after the tool executes. Proves the server wires steering into a *running*
/// turn (not just queued for the next one), that steer echoes the running
/// turn's id, and that an image part rides after the framed text.
#[tokio::test]
async fn steer_folds_into_a_running_turn() {
    let dirs = test_dirs("steer");
    let target = dirs.root.join("steer.txt");
    let script = vec![
        // Round 0: a write_file that hangs at the approval gate.
        vec![tool_use(
            "t1",
            "write_file",
            json!({"path": target.to_str().unwrap(), "content": "x"}),
        )],
        // Round 1 (after the tool runs and the steer drains): wrap up.
        vec![text("done")],
    ];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);

    let thread_id = client.init_and_start().await;
    let start_id = client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    let log = client
        .recv_until(|m| m["method"] == "approval/request")
        .await;
    let turn_id = log.iter().find(|m| m["id"] == start_id).unwrap()["result"]["turn"]["id"]
        .as_u64()
        .unwrap();
    let srv_id = log.last().unwrap()["id"].as_i64().unwrap();

    // Steer while the turn is parked at the gate; the server pushes it to the
    // thread's inbox and acks with the running turn's id.
    let image = kloop_protocol::ImageSource::Base64 {
        media_type: "image/png".into(),
        data: "aGk=".into(),
    };
    let steer_id = client
        .request(
            "turn/steer",
            json!({"thread_id": thread_id, "input": [
                {"type": "text", "text": "also check the logs"},
                {"type": "image", "source": image},
            ]}),
        )
        .await;
    let log = client.recv_until(|m| m["id"] == steer_id).await;
    assert_eq!(
        log.iter().find(|m| m["id"] == steer_id).unwrap()["result"]["turn_id"],
        turn_id
    );

    // Release the tool; the turn resumes, drains the steer, and completes.
    client
        .send(json!({"jsonrpc": "2.0", "id": srv_id, "result": {"decision": "accept"}}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "completed");

    client.shutdown().await;
    let messages =
        kloop_core::rollout::load_session(&dirs.sessions.join(format!("{thread_id}.jsonl")))
            .unwrap();
    let steered: Vec<_> = messages
        .iter()
        .filter(|m| m.injected == Some(kloop_protocol::Injected::Steering))
        .map(|m| m.content.clone())
        .collect();
    assert_eq!(
        steered,
        vec![vec![
            ContentBlock::Text {
                text: format!(
                    "{}\nalso check the logs",
                    kloop_core::inbox::STEERING_PREFIX
                ),
            },
            ContentBlock::Image { source: image },
        ]],
        "the steer must be delivered as one framed user message in the turn"
    );
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// `turn/start` and `turn/steer` share one input rule: text and image parts
/// only. Any other block is refused as invalid params on both, rather than
/// reaching a provider that rejects it (a user-turn `thinking` block) or
/// silently drops it.
#[tokio::test]
async fn input_parts_other_than_text_or_image_are_refused() {
    let dirs = test_dirs("input-bad-part");
    let mut client = start_server(
        factory(vec![vec![text("ok")]], dirs.offload.clone(), false),
        &dirs,
    );
    client.initialize().await;
    let parts = [
        json!({"type": "thinking", "thinking": "hm"}),
        json!({"type": "tool_use", "id": "t1", "name": "read_file", "input": {}}),
    ];
    for method in ["turn/start", "turn/steer"] {
        for part in &parts {
            let id = client
                .request(method, json!({"thread_id": "ghost", "input": [part]}))
                .await;
            let err = client.recv().await;
            assert_eq!(
                (&err["id"], &err["error"]["code"]),
                (&json!(id), &json!(-32602)),
                "{method} {part}"
            );
        }
    }
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// The steering texts a session's rollout ended up with, in order.
fn steered_texts(dirs: &TestDirs, thread_id: &str) -> Vec<String> {
    let messages =
        kloop_core::rollout::load_session(&dirs.sessions.join(format!("{thread_id}.jsonl")))
            .unwrap();
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::Text { text } if text.contains(kloop_core::inbox::STEERING_PREFIX) => {
                Some(kloop_core::inbox::steering_body(text).to_string())
            }
            _ => None,
        })
        .collect()
}

async fn steer(client: &mut TestClient, params: Value) -> Value {
    let id = client.request("turn/steer", params).await;
    let log = client.recv_until(|m| m["id"] == id).await;
    let mut response = log.last().unwrap().clone();
    response.as_object_mut().unwrap().remove("id");
    response
}

/// A steer that names the running turn folds into it; one that names any
/// other turn is refused with the active turn's id and enqueues nothing.
#[tokio::test]
async fn steer_expecting_a_turn_is_admitted_only_by_that_turn() {
    let dirs = test_dirs("steer-expected");
    let target = dirs.root.join("steer-expected.txt");
    let script = vec![
        vec![tool_use(
            "t1",
            "write_file",
            json!({"path": target.to_str().unwrap(), "content": "x"}),
        )],
        vec![text("done")],
    ];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);
    let thread_id = client.init_and_start().await;
    let start_id = client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    let log = client
        .recv_until(|m| m["method"] == "approval/request")
        .await;
    let turn_id = log.iter().find(|m| m["id"] == start_id).unwrap()["result"]["turn"]["id"]
        .as_u64()
        .unwrap();
    let srv_id = log.last().unwrap()["id"].as_i64().unwrap();

    assert_eq!(
        steer(
            &mut client,
            json!({"thread_id": thread_id, "input": "stale", "expected_turn_id": turn_id + 1}),
        )
        .await,
        json!({
            "jsonrpc": "2.0",
            "error": {
                "code": -32000,
                "message": format!("turn {turn_id} is taking steering input, not the expected turn"),
                "data": {"kind": "turn_mismatch", "active_turn_id": turn_id},
            },
        })
    );
    assert_eq!(
        steer(
            &mut client,
            json!({"thread_id": thread_id, "input": "amend", "expected_turn_id": turn_id}),
        )
        .await,
        json!({"jsonrpc": "2.0", "result": {"turn_id": turn_id}})
    );

    client
        .send(json!({"jsonrpc": "2.0", "id": srv_id, "result": {"decision": "accept"}}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(log.last().unwrap()["params"]["turn"]["id"], turn_id);
    client.shutdown().await;
    assert_eq!(steered_texts(&dirs, &thread_id), ["amend"]);
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// After a turn ends, a steer naming it is refused and starts nothing; a
/// steer naming no turn is answered with null and delivered by a fresh
/// delivery turn, which is what `expected_turn_id` exists to let a client
/// avoid.
#[tokio::test]
async fn steer_expecting_a_finished_turn_is_refused_and_starts_nothing() {
    let dirs = test_dirs("steer-finished");
    let script = vec![vec![text("done")], vec![text("took the idle steer")]];
    let mut client = start_server(factory(script, dirs.offload.clone(), false), &dirs);
    let thread_id = client.init_and_start().await;
    let start_id = client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    let turn_id = log.iter().find(|m| m["id"] == start_id).unwrap()["result"]["turn"]["id"]
        .as_u64()
        .unwrap();

    assert_eq!(
        steer(
            &mut client,
            json!({"thread_id": thread_id, "input": "amend", "expected_turn_id": turn_id}),
        )
        .await,
        json!({
            "jsonrpc": "2.0",
            "error": {
                "code": -32000,
                "message": "no turn is taking steering input",
                "data": {"kind": "no_active_turn"},
            },
        })
    );
    assert_eq!(
        steer(
            &mut client,
            json!({"thread_id": thread_id, "input": "idle"})
        )
        .await,
        json!({"jsonrpc": "2.0", "result": {"turn_id": null}})
    );
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    let started: Vec<&Value> = log
        .iter()
        .filter(|m| m["method"] == "turn/started")
        .collect();
    assert_eq!(
        started.len(),
        1,
        "only the idle steer starts a turn: {log:?}"
    );
    assert_eq!(started[0]["params"]["turn"]["id"], turn_id + 1);
    client.shutdown().await;
    assert_eq!(steered_texts(&dirs, &thread_id), ["idle"]);
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// An interrupt closes the turn's window at once, before the turn has
/// finished unwinding.
#[tokio::test]
async fn steer_expecting_an_interrupted_turn_is_refused() {
    let dirs = test_dirs("steer-interrupted");
    let target = dirs.root.join("steer-interrupted.txt");
    let script = vec![vec![tool_use(
        "t1",
        "write_file",
        json!({"path": target.to_str().unwrap(), "content": "x"}),
    )]];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);
    let thread_id = client.init_and_start().await;
    let start_id = client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    let log = client
        .recv_until(|m| m["method"] == "approval/request")
        .await;
    let turn_id = log.iter().find(|m| m["id"] == start_id).unwrap()["result"]["turn"]["id"]
        .as_u64()
        .unwrap();
    client
        .request("turn/interrupt", json!({"thread_id": thread_id}))
        .await;
    let steer_id = client
        .request(
            "turn/steer",
            json!({"thread_id": thread_id, "input": "amend", "expected_turn_id": turn_id}),
        )
        .await;
    // Whether the turn finishes unwinding before or after the steer is read,
    // its window is already shut: collect both, in whatever order they come.
    let (mut refused, mut completed) = (None, None);
    while refused.is_none() || completed.is_none() {
        let message = client.recv().await;
        if message["id"] == steer_id {
            refused = Some(message);
        } else if message["method"] == "turn/completed" {
            completed = Some(message);
        }
    }
    assert_eq!(
        refused.unwrap()["error"]["data"],
        json!({"kind": "no_active_turn"})
    );
    assert_eq!(completed.unwrap()["params"]["turn"]["status"], "aborted");
    client.shutdown().await;
    assert!(steered_texts(&dirs, &thread_id).is_empty());
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// `turn/steer` to a nonexistent thread is a clean error, not a panic.
#[tokio::test]
async fn steer_to_a_missing_thread_errors() {
    let dirs = test_dirs("steer-missing");
    let mut client = start_server(
        factory(vec![vec![text("ok")]], dirs.offload.clone(), false),
        &dirs,
    );
    client.initialize().await;
    let id = client
        .request("turn/steer", json!({"thread_id": "ghost", "input": "hi"}))
        .await;
    let err = client.recv().await;
    assert_eq!(err["id"], id);
    assert_eq!(err["error"]["code"], -32000);
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn parallel_threads_do_not_cross_streams() {
    let dirs = test_dirs("parallel");
    let mut client = start_server(
        factory(vec![vec![text("reply")]], dirs.offload.clone(), false),
        &dirs,
    );

    client.initialize().await;
    let s1 = client.request("thread/start", json!({})).await;
    let t1 = client.recv().await["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = s1;
    client.request("thread/start", json!({})).await;
    let t2 = client.recv().await["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(t1, t2, "same-second thread ids must not collide");

    client
        .request("turn/start", json!({"thread_id": t1, "input": "a"}))
        .await;
    client
        .request("turn/start", json!({"thread_id": t2, "input": "b"}))
        .await;

    let mut completed = 0;
    let log = client
        .recv_until(|m| {
            if m["method"] == "turn/completed" {
                completed += 1;
            }
            completed == 2
        })
        .await;

    for tid in [&t1, &t2] {
        assert_eq!(
            methods_for_thread(&log, tid),
            vec![
                "turn/started",
                "item/started",
                "item/delta",
                "item/completed",
                "thread/token_usage/updated",
                "thread/token_usage/updated",
                "turn/completed",
            ],
            "thread {tid} event stream is broken: {log:?}"
        );
    }
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn second_turn_while_running_is_rejected_and_interrupt_aborts() {
    let dirs = test_dirs("busy");
    // The tool call hangs at the approval gate until we answer or interrupt.
    let script = vec![vec![tool_use(
        "t1",
        "write_file",
        json!({"path": dirs.root.join("f").to_str().unwrap(), "content": "x"}),
    )]];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);

    let thread_id = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "go"}))
        .await;
    client
        .recv_until(|m| m["method"] == "approval/request")
        .await;

    // Busy thread rejects a second turn.
    let busy_id = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "more"}),
        )
        .await;
    let log = client.recv_until(|m| m["id"] == busy_id).await;
    assert!(
        log.last().unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already running")
    );

    // Interrupt instead of answering the approval.
    client
        .request("turn/interrupt", json!({"thread_id": thread_id}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "aborted");

    // The thread is usable again: mock script is exhausted, which surfaces
    // as an error turn — but it must start and complete.
    let next_id = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "next"}),
        )
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert!(
        log.iter()
            .any(|m| m["id"] == next_id && m["result"]["turn"]["id"].is_u64())
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn protocol_errors_do_not_kill_the_server() {
    let dirs = test_dirs("errors");
    let mut client = start_server(
        factory(vec![vec![text("ok")]], dirs.offload.clone(), false),
        &dirs,
    );
    client.initialize().await;

    client.send_raw("this is not json").await;
    let err = client.recv().await;
    assert_eq!(err["id"], Value::Null);
    assert_eq!(err["error"]["code"], -32700);

    // One bad frame is answered, not fatal to every thread on the server.
    client.send_bytes(b"\xff\xfe\n").await;
    let err = client.recv().await;
    assert_eq!(err["id"], Value::Null);
    assert_eq!(err["error"]["code"], -32700);
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not UTF-8"),
        "{err}"
    );

    // A line over the wire cap is drained to its newline and refused; the next
    // request is read from a clean line boundary.
    let mut oversized = vec![b'a'; 8 * 1024 * 1024 + 1];
    oversized.push(b'\n');
    client.send_bytes(&oversized).await;
    let err = client.recv().await;
    assert_eq!(err["id"], Value::Null);
    assert_eq!(err["error"]["code"], -32700);
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("wire limit"),
        "{err}"
    );

    let id = client.request("no/such/method", json!({})).await;
    let err = client.recv().await;
    assert_eq!(err["id"], id);
    assert_eq!(err["error"]["code"], -32601);

    client
        .request("turn/start", json!({"thread_id": "ghost", "input": "x"}))
        .await;
    let err = client.recv().await;
    assert_eq!(err["error"]["code"], -32000);

    client
        .request("thread/resume", json!({"thread_id": "ghost"}))
        .await;
    let err = client.recv().await;
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no session")
    );

    // Missing required params.
    client.request("turn/start", json!({})).await;
    let err = client.recv().await;
    assert_eq!(err["error"]["code"], -32602);

    // An approval response nobody asked for is dropped, not answered: an error
    // under that id would collide with a client request that picked the same
    // number. The matching client request must still get its own result.
    let colliding = 9999;
    client
        .send(json!({"jsonrpc": "2.0", "id": colliding, "result": {"decision": "accept"}}))
        .await;
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": colliding,
            "method": "thread/list",
            "params": {},
        }))
        .await;
    let messages = client.recv_until(|m| m["id"] == colliding).await;
    assert_eq!(
        messages.len(),
        1,
        "the stale response must be answered with nothing: {messages:?}"
    );
    assert!(messages[0].get("result").is_some(), "{messages:?}");

    // After all that abuse, normal work still runs.
    let thread_id = {
        let id = client.request("thread/start", json!({})).await;
        let resp = client.recv().await;
        assert_eq!(resp["id"], id);
        resp["result"]["thread"]["id"].as_str().unwrap().to_string()
    };
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "x"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "completed");

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn sessions_survive_a_server_restart() {
    let dirs = test_dirs("restart");
    let script = vec![vec![text("first answer")], vec![text("second answer")]];

    // Server instance one: create a thread, run a turn, shut down.
    let mut client = start_server(factory(script.clone(), dirs.offload.clone(), false), &dirs);
    let thread_id = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "q1"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;
    client.shutdown().await;

    // Server instance two over the same directories.
    let mut client = start_server(factory(script, dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    client.request("thread/list", json!({})).await;
    let list = client.recv().await;
    let threads = list["result"]["threads"].as_array().unwrap();
    let entry = threads
        .iter()
        .find(|t| t["id"] == thread_id.as_str())
        .expect("restarted server must list the old session");
    assert_eq!(entry["messages"], 2);
    assert_eq!(entry["snippet"], "q1");

    client
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    let resumed = client.recv().await;
    assert_eq!(resumed["result"]["thread"]["id"], thread_id.as_str());
    assert_eq!(resumed["result"]["message_count"], 2);

    // Resuming twice is an error (already active).
    client
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    let err = client.recv().await;
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already active")
    );

    client
        .request("turn/start", json!({"thread_id": thread_id, "input": "q2"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "completed");

    client.shutdown().await;
    let messages =
        kloop_core::rollout::load_session(&dirs.sessions.join(format!("{thread_id}.jsonl")))
            .unwrap();
    assert_eq!(messages.len(), 4, "both turns persisted across the restart");
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A thread that is started and never gets a turn leaves no session behind.
/// The file is this writer's own from the claim on, even though it exists
/// before the opening runtime line is appended, so the writer's Drop removes
/// it exactly like a CLI session that was closed at once.
#[tokio::test]
async fn a_thread_started_and_never_used_leaves_no_session() {
    let dirs = test_dirs("unused-thread");
    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    let thread_id = client.init_and_start().await;
    let path = dirs.sessions.join(format!("{thread_id}.jsonl"));
    assert!(path.exists(), "the live thread owns its transcript");

    client.shutdown().await;
    // The worker is a detached task; it removes the file when its thread
    // handle (and with it History) drops, just after the server returns.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while path.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !path.exists(),
        "a thread with no turn left its session file"
    );
    assert!(
        !path.with_extension("lock").exists(),
        "sessions lease their transcript; no sidecar is created"
    );
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A writer killed between its runtime line and the initial route leaves a
/// file the old parser refused ("provider route timeline is invalid"). It is
/// an empty session: `thread/list` shows it and `thread/resume` opens it,
/// writing the initial route with the first turn.
#[tokio::test]
async fn a_preamble_only_session_is_listed_and_resumed() {
    let dirs = test_dirs("pending-route");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    let thread_id = "20260101-000001";
    let cwd = std::fs::canonicalize(&dirs.root).unwrap();
    std::fs::write(
        dirs.sessions.join(format!("{thread_id}.jsonl")),
        format!(
            concat!(
                r#"{{"type":"session","id":"20260101-000001#1","ts":0,"format_version":1,"runtime":{{"cwd":"{}"}}}}"#,
                "\n"
            ),
            cwd.to_string_lossy()
        ),
    )
    .unwrap();

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    client.request("thread/list", json!({})).await;
    let list = client.recv().await;
    let entry = list["result"]["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == thread_id)
        .unwrap_or_else(|| panic!("preamble-only session is not listed: {list}"));
    assert_eq!(entry["messages"], 0);
    assert_eq!(entry["resumable"], true);

    client
        .request("thread/resume", json!({"thread_id": thread_id}))
        .await;
    let resumed = client.recv().await;
    assert_eq!(resumed["result"]["thread"]["id"], thread_id);
    assert_eq!(resumed["result"]["message_count"], 0);
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Pages are filled with readable threads. The old `skip(offset).take(limit)`
/// paged first and then dropped unreadable transcripts, so a broken file
/// inside a page silently shortened it and the cursor kept stepping over it.
#[tokio::test]
async fn thread_list_pages_past_unreadable_transcripts() {
    let dirs = test_dirs("list-paging");
    std::fs::create_dir_all(&dirs.sessions).unwrap();
    for (id, prompt) in [
        ("20260101-000001", "one"),
        ("20260102-000002", "two"),
        ("20260103-000003", "three"),
    ] {
        let mut rollout = Rollout::new(dirs.sessions.join(format!("{id}.jsonl")));
        rollout.append_message(&Message::user_text(prompt)).unwrap();
        drop(rollout);
    }
    // Written last, so it sorts first: the page boundary lands on it. A
    // complete line that is not a legal session line, not a torn tail (which
    // reads as an empty session and is listable).
    std::fs::write(
        dirs.sessions.join("20260109-000009.jsonl"),
        "{\"type\":\"session\",\"id\":\"20260109-000009#1\",\"ts\":0}\n",
    )
    .unwrap();
    // A complete, otherwise valid transcript written in a format this kloop
    // does not read. `thread/read`/`thread/resume` would refuse it, so the list
    // must not advertise it as resumable.
    let valid =
        String::from_utf8(std::fs::read(dirs.sessions.join("20260101-000001.jsonl")).unwrap())
            .unwrap();
    std::fs::write(
        dirs.sessions.join("20260110-000010.jsonl"),
        valid.replacen("\"format_version\":1", "\"format_version\":2", 1),
    )
    .unwrap();

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let request = client
            .request("thread/list", json!({"limit": 1, "cursor": cursor}))
            .await;
        let log = client.recv_until(|message| message["id"] == request).await;
        let reply = log.iter().find(|message| message["id"] == request).unwrap();
        assert!(reply.get("error").is_none(), "{reply}");
        let threads = reply["result"]["threads"].as_array().unwrap();
        assert_eq!(
            threads.len(),
            1,
            "an unreadable transcript shortened a page: {reply}"
        );
        pages += 1;
        cursor = reply["result"]["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, 3, "every readable session is reachable by paging");
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A listing reads whole transcripts, so it runs on the blocking pool: while a
/// page is being digested, the read loop still answers `turn/interrupt`. The
/// fixture fills a maximum page with real (if trivial) transcripts so the old
/// synchronous implementation reliably answered the list first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_list_does_not_block_turn_interrupt() {
    let dirs = test_dirs("list-blocking");
    let target = dirs.root.join("list-blocking.txt");
    let script = vec![vec![tool_use(
        "t1",
        "write_file",
        json!({"path": target.to_str().unwrap(), "content": "x"}),
    )]];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);
    let thread_id = client.init_and_start().await;

    // A running turn parked at its approval gate, so `turn/interrupt` has
    // something to answer.
    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "write it"}),
        )
        .await;
    client
        .recv_until(|m| m["method"] == "approval/request")
        .await;

    // One valid transcript, copied to fill the 500-entry page cap.
    let template = dirs.root.join("template.jsonl");
    let mut rollout = Rollout::new_with_runtime(
        template.clone(),
        SessionRuntime {
            cwd: dirs.root.to_string_lossy().to_string(),
        },
    )
    .unwrap();
    let body = "x".repeat(400);
    for index in 0..200 {
        rollout
            .append_message(&Message::user_text(format!("message {index} {body}")))
            .unwrap();
    }
    drop(rollout);
    let bytes = std::fs::read(&template).unwrap();
    for index in 0..300 {
        std::fs::write(
            dirs.sessions.join(format!("20260101-{index:06}.jsonl")),
            &bytes,
        )
        .unwrap();
    }

    let list_id = client.request("thread/list", json!({"limit": 500})).await;
    let interrupt_id = client
        .request("turn/interrupt", json!({"thread_id": thread_id}))
        .await;
    // Stop as soon as the list answers; the interrupt must already be in the
    // stream, otherwise the read loop was blocked behind the page.
    let messages = client.recv_until(|m| m["id"] == list_id).await;
    let interrupt_at = messages
        .iter()
        .position(|m| m["id"] == interrupt_id)
        .unwrap_or_else(|| {
            panic!("turn/interrupt was not answered until the list finished: {messages:?}")
        });
    let list_at = messages.iter().position(|m| m["id"] == list_id).unwrap();
    assert!(
        interrupt_at < list_at,
        "the list answered before the interrupt: {messages:?}"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A thread's config build runs on the blocking pool (plan 265): while it is in
/// flight, the read loop still answers another thread's `turn/interrupt` — the
/// build did not park the loop, and the response arrives after the interrupt's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_start_does_not_block_turn_interrupt() {
    let dirs = test_dirs("start-blocking");
    let target = dirs.root.join("start-blocking.txt");
    let script = vec![vec![tool_use(
        "t1",
        "write_file",
        json!({"path": target.to_str().unwrap(), "content": "x"}),
    )]];
    let mut client = start_server(slow_factory(script, dirs.offload.clone(), true), &dirs);
    let thread_id = client.init_and_start().await;

    // A running turn parked at its approval gate, so `turn/interrupt` has
    // something to answer.
    client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "write it"}),
        )
        .await;
    client
        .recv_until(|m| m["method"] == "approval/request")
        .await;

    // The factory sleeps 400ms. The interrupt is sent right behind the start;
    // an implementation that builds the config on the read loop answers the
    // start first and only then reads the interrupt.
    let start_id = client.request("thread/start", json!({})).await;
    let interrupt_id = client
        .request("turn/interrupt", json!({"thread_id": thread_id}))
        .await;
    let messages = client.recv_until(|m| m["id"] == start_id).await;
    let interrupt_at = messages
        .iter()
        .position(|m| m["id"] == interrupt_id)
        .unwrap_or_else(|| {
            panic!("turn/interrupt was not answered until the thread was built: {messages:?}")
        });
    let start_at = messages.iter().position(|m| m["id"] == start_id).unwrap();
    assert!(
        interrupt_at < start_at,
        "the thread build answered before the interrupt: {messages:?}"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

// Reserve the sole blocking worker until the test has observed the read loop.
async fn hold_blocking_pool() -> tokio::sync::oneshot::Sender<()> {
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, gate) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _ = entered.send(());
        let _ = gate.blocking_recv();
    });
    entered_rx.await.unwrap();
    release
}

/// Recovery must not touch the transcript until the blocking worker is free.
/// The read loop can still answer an interrupt on an unrelated thread.
#[test]
fn thread_resume_does_not_block_turn_interrupt() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use std::io::Write as _;

            let dirs = test_dirs("resume-blocking");
            let dormant = "20260101-000001";
            let path = dirs.sessions.join(format!("{dormant}.jsonl"));
            {
                let mut rollout = Rollout::new_with_runtime(
                    path.clone(),
                    SessionRuntime {
                        cwd: dirs.root.to_string_lossy().into_owned(),
                    },
                )
                .unwrap();
                rollout
                    .append_message(&Message::user_text("history"))
                    .unwrap();
            }
            let intact = std::fs::read_to_string(&path).unwrap();
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"{torn")
                .unwrap();

            let target = dirs.root.join("resume-blocking.txt");
            let script = vec![vec![tool_use(
                "t1",
                "write_file",
                json!({"path": target.to_str().unwrap(), "content": "x"}),
            )]];
            let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);
            let thread_id = client.init_and_start().await;
            client
                .request(
                    "turn/start",
                    json!({"thread_id": thread_id, "input": "write it"}),
                )
                .await;
            client
                .recv_until(|m| m["method"] == "approval/request")
                .await;

            let release = hold_blocking_pool().await;
            let resume = client
                .request("thread/resume", json!({"thread_id": dormant}))
                .await;
            let interrupt = client
                .request("turn/interrupt", json!({"thread_id": thread_id}))
                .await;
            let messages = client.recv_until(|m| m["id"] == interrupt).await;
            assert_eq!(messages.last().unwrap()["result"], json!({}));
            assert!(std::fs::read(&path).unwrap().ends_with(b"{torn"));

            release.send(()).unwrap();
            let messages = client.recv_until(|m| m["id"] == resume).await;
            assert_eq!(
                messages.last().unwrap()["result"]["message_count"],
                1,
                "{messages:?}"
            );
            let recovered = std::fs::read_to_string(&path).unwrap();
            assert!(recovered.starts_with(&intact));
            assert!(!recovered.contains("{torn"));

            client.shutdown().await;
            let _ = std::fs::remove_dir_all(&dirs.root);
        });
}

/// A resume accepted before input closed still owes its specific answer: a
/// preparation that lands during the drain starts its build instead of being
/// replaced by the generic shutdown error.
#[tokio::test]
async fn a_resume_that_lands_during_the_shutdown_drain_still_answers() {
    let dirs = test_dirs("resume-drain");
    let dormant = "20260101-000003";
    {
        let mut rollout = Rollout::new_with_runtime(
            dirs.sessions.join(format!("{dormant}.jsonl")),
            SessionRuntime {
                cwd: dirs.root.to_string_lossy().to_string(),
            },
        )
        .unwrap();
        let text = "x".repeat(2048);
        for _ in 0..5_000 {
            rollout
                .append_message(&Message::user_text(text.clone()))
                .unwrap();
        }
    }

    let mut client = start_server(factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    let resume = client
        .request("thread/resume", json!({"thread_id": dormant}))
        .await;
    client.close_input().await;
    let messages = client.recv_until(|m| m["id"] == resume).await;
    let response = messages.last().unwrap();
    assert_eq!(response["result"]["message_count"], 5_000, "{response:?}");
    client.wait_for_exit().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Closing input while a config build is still in flight must still end the
/// server: the finished handle has no read loop left to register it, so the
/// exit path has to drop it (and with it the worker and its output sender)
/// instead of leaving it queued behind `writer.await`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_during_a_thread_build_still_exits() {
    let dirs = test_dirs("start-shutdown");
    let mut client = start_server(slow_factory(Vec::new(), dirs.offload.clone(), false), &dirs);
    client.initialize().await;
    // Sent, not awaited: input closes while the factory is still sleeping.
    client.request("thread/start", json!({})).await;
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A build still inside its factory must not hold shutdown: the accepted
/// request gets an error within the bounded drain, and the writer exits without
/// waiting for the stuck build's output sender.
#[tokio::test]
async fn a_stuck_thread_build_is_answered_and_does_not_hold_shutdown() {
    let dirs = test_dirs("start-stuck");
    let mut client = start_server(
        stuck_factory(dirs.offload.clone(), Duration::from_secs(3)),
        &dirs,
    );
    client.initialize().await;
    let start = client.request("thread/start", json!({})).await;
    client.close_input().await;
    let started = tokio::time::Instant::now();
    let response = client.recv_with_timeout(Duration::from_secs(5)).await;
    assert_eq!(response["id"], start);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("did not finish starting"),
        "{response:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the error must arrive within the shutdown grace"
    );
    client.wait_for_exit().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A fork whose build lands after the server stopped answering must not leave
/// a visible branch: the client got an error, and the file the fork created
/// before building is removed with the unregistered build.
#[tokio::test]
async fn a_fork_that_misses_the_shutdown_grace_leaves_no_branch() {
    let dirs = test_dirs("fork-stuck");
    let (release, gate) = tokio::sync::oneshot::channel();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let mut client = start_server(
        gated_after_first_build(dirs.offload.clone(), entered, gate),
        &dirs,
    );
    let src = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": src, "input": "q"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;

    let fork = client
        .request("thread/fork", json!({"thread_id": src}))
        .await;
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    client.close_input().await;
    let response = client.recv_with_timeout(Duration::from_secs(5)).await;
    assert_eq!(response["id"], fork);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("did not finish starting"),
        "{response:?}"
    );
    client.wait_for_exit().await;
    let files: Vec<_> = std::fs::read_dir(&dirs.sessions)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    assert_eq!(files.len(), 1, "only the source session remains: {files:?}");
    assert!(std::fs::read_dir(&dirs.sessions).unwrap().all(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_none_or(|ext| ext != "tmp")
    }));
    let _ = release.send(());
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn a_stuck_config_read_is_answered_and_does_not_hold_shutdown() {
    let dirs = test_dirs("config-read-stuck");
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut config = ServerConfig::new(
        factory(Vec::new(), dirs.offload.clone(), false),
        ServerPaths {
            store: dirs.store.clone(),
        },
    );
    let gate = Mutex::new(Some(gate));
    config.config_reader = Arc::new(move |_| {
        let _ = gate.lock().unwrap().take().unwrap().blocking_recv();
        anyhow::bail!("reader released");
    });
    let mut client = start_server_with_config(config);
    client.initialize().await;
    let read = client.request("config/read", json!({})).await;
    client.close_input().await;
    let response = client.recv_with_timeout(Duration::from_secs(5)).await;
    assert_eq!(response["id"], read);
    assert_eq!(
        response["error"]["message"],
        "read did not finish before shutdown"
    );
    client.wait_for_exit().await;
    let _ = release.send(());
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn shutdown_answers_a_queued_provider_switch_and_completes_a_queued_turn() {
    let dirs = test_dirs("shutdown-queued-operations");
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let mut client = start_server(
        switch_factory(
            dirs.offload.clone(),
            Arc::clone(&seen_a),
            Arc::clone(&seen_b),
        ),
        &dirs,
    );
    let switch_thread = client.init_and_start().await;
    let second = client.request("thread/start", json!({})).await;
    let started = client.recv().await;
    assert_eq!(started["id"], second);
    let turn_thread = started["result"]["thread"]["id"].as_str().unwrap();
    let switch = client.request("thread/provider/switch", json!({
        "thread_id": switch_thread, "provider_id": "b", "model": "shared", "expected_route_revision": 1,
    })).await;
    let start = client
        .request(
            "turn/start",
            json!({"thread_id": turn_thread, "input": "queued"}),
        )
        .await;
    client.close_input().await;
    let mut reply = None;
    let mut accepted_turn = None;
    let mut completed = None;
    while let Some(line) = tokio::time::timeout(Duration::from_secs(5), client.lines.next_line())
        .await
        .unwrap()
        .unwrap()
    {
        let event: Value = serde_json::from_str(&line).unwrap();
        if event["id"] == switch {
            reply = Some(event);
        } else if event["id"] == start {
            accepted_turn = Some(event["result"]["turn"]["id"].clone());
        } else if event["method"] == "turn/completed" && event["params"]["thread_id"] == turn_thread
        {
            completed = Some(event);
        }
    }
    assert_eq!(
        reply.expect("accepted switch gets a result")["result"]["route"]["provider_id"],
        "b"
    );
    let completed = completed.expect("accepted turn gets a terminal event");
    assert_eq!(
        completed["params"]["turn"]["id"],
        accepted_turn.expect("turn was accepted")
    );
    assert_eq!(completed["params"]["turn"]["status"], "aborted");
    assert!(seen_a.lock().unwrap().is_empty());
    assert!(seen_b.lock().unwrap().is_empty());
    client.wait_for_exit().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// `thread/fork` copies a session prefix into a fresh thread and spawns it
/// live: the client can turn/start on the fork immediately, the fork's lineage
/// points back into the source at the cut, and the source file is untouched.
#[tokio::test]
async fn thread_fork_branches_a_session_into_a_live_thread() {
    let dirs = test_dirs("fork");
    let script = vec![vec![text("first answer")], vec![text("second answer")]];
    let mut client = start_server(factory(script, dirs.offload.clone(), false), &dirs);

    // Source thread with one complete user/assistant exchange.
    let src = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": src, "input": "q1"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;

    // Fork at the end (no cut) into a new live thread.
    let fork_req = client
        .request("thread/fork", json!({"thread_id": src}))
        .await;
    let log = client.recv_until(|m| m["id"] == fork_req).await;
    let resp = log.iter().find(|m| m["id"] == fork_req).unwrap();
    let fork_id = resp["result"]["thread"]["id"].as_str().unwrap().to_string();
    assert_ne!(fork_id, src, "the fork gets its own thread id");
    assert_eq!(resp["result"]["message_count"], 2);

    // Lineage: the fork's first line carries a cross-file parent at the cut.
    let fork_path = dirs.sessions.join(format!("{fork_id}.jsonl"));
    assert_eq!(
        kloop_core::rollout::fork_origin(&fork_path),
        Some(format!("{src}#5"))
    );

    // The fork is live: a turn runs on it and completes.
    client
        .request("turn/start", json!({"thread_id": fork_id, "input": "q2"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "completed");

    client.shutdown().await;
    // Source untouched (2 lines); fork grew (2 copied + q2 + its answer).
    let src_msgs =
        kloop_core::rollout::load_session(&dirs.sessions.join(format!("{src}.jsonl"))).unwrap();
    assert_eq!(
        src_msgs.len(),
        2,
        "the source must be untouched by the fork"
    );
    let fork_msgs = kloop_core::rollout::load_session(&fork_path).unwrap();
    assert_eq!(fork_msgs.len(), 4);
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A resume id is validated before it becomes a pending key, so a forged
/// `fork:<seq>` cannot take over the entry the next fork is about to use.
#[tokio::test]
async fn a_resume_id_that_could_collide_with_a_fork_key_is_refused() {
    let dirs = test_dirs("resume-key-collision");
    let mut client = start_server(
        factory(vec![vec![text("answer")]], dirs.offload.clone(), false),
        &dirs,
    );
    let src = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": src, "input": "q"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;

    let resume = client
        .request("thread/resume", json!({"thread_id": "fork:1"}))
        .await;
    let fork = client
        .request("thread/fork", json!({"thread_id": src}))
        .await;
    let mut resume_response = None;
    let mut fork_response = None;
    while resume_response.is_none() || fork_response.is_none() {
        let message = client.recv().await;
        if message["id"] == resume {
            resume_response = Some(message);
        } else if message["id"] == fork {
            fork_response = Some(message);
        }
    }
    assert_eq!(
        resume_response.unwrap()["error"]["code"],
        -32602,
        "an id no session path could name is invalid params"
    );
    assert!(
        fork_response.unwrap().get("result").is_some(),
        "the forged key must not disturb the fork"
    );
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Check the gate while the copy is still queued, then check it releases.
#[test]
fn thread_fork_gates_a_live_source_until_the_copy_lands() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dirs = test_dirs("fork-source-gate");
            let mut client = start_server(
                factory(vec![vec![text("answer")]], dirs.offload.clone(), false),
                &dirs,
            );
            let src = client.init_and_start().await;
            client
                .request("turn/start", json!({"thread_id": src, "input": "q"}))
                .await;
            client.recv_until(|m| m["method"] == "turn/completed").await;

            let release = hold_blocking_pool().await;
            let fork = client
                .request("thread/fork", json!({"thread_id": src}))
                .await;
            let turn = client
                .request("turn/start", json!({"thread_id": src, "input": "next"}))
                .await;
            let messages = client.recv_until(|m| m["id"] == turn).await;
            let turn_response = messages.last().unwrap();
            assert!(
                turn_response["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("already running")),
                "turn/start was not gated by the fork: {turn_response}"
            );

            release.send(()).unwrap();
            let messages = client.recv_until(|m| m["id"] == fork).await;
            assert_eq!(
                messages.last().unwrap()["result"]["message_count"],
                2,
                "{messages:?}"
            );
            let turn = client
                .request("turn/start", json!({"thread_id": src, "input": "next"}))
                .await;
            let messages = client.recv_until(|m| m["id"] == turn).await;
            assert!(
                messages.last().unwrap()["result"]["turn"]["id"].is_u64(),
                "{messages:?}"
            );
            client.recv_until(|m| m["method"] == "turn/completed").await;

            client.shutdown().await;
            let _ = std::fs::remove_dir_all(&dirs.root);
        });
}

#[tokio::test]
async fn a_live_fork_uses_its_source_partition_when_the_default_has_the_same_id() {
    let dirs = test_dirs("fork-source-partition");
    let cwd = dirs.root.join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let store = SessionStore::global(dirs.root.join("state"));
    let source_dirs = store.ensure(&cwd).unwrap();
    let default_dirs = store.ensure(&std::env::current_dir().unwrap()).unwrap();
    assert_ne!(source_dirs, default_dirs);
    let id = "20260101-000004";
    let write_source = |dir: &std::path::Path, message| {
        let mut rollout = Rollout::new_with_runtime(
            dir.join(format!("{id}.jsonl")),
            SessionRuntime {
                cwd: cwd.to_string_lossy().into_owned(),
            },
        )
        .unwrap();
        rollout
            .append_message(&Message::user_text(message))
            .unwrap();
    };
    write_source(&source_dirs.sessions, "live source");

    let mut client = start_server_with_config(ServerConfig::new(
        factory(Vec::new(), source_dirs.offload.clone(), false),
        ServerPaths { store },
    ));
    client.initialize().await;
    let resume = client
        .request("thread/resume", json!({"thread_id": id}))
        .await;
    let messages = client.recv_until(|m| m["id"] == resume).await;
    assert_eq!(messages.last().unwrap()["result"]["thread"]["id"], id);
    write_source(&default_dirs.sessions, "different project");

    let fork = client
        .request("thread/fork", json!({"thread_id": id}))
        .await;
    let messages = client.recv_until(|m| m["id"] == fork).await;
    let branch = messages.last().unwrap()["result"]["thread"]["id"]
        .as_str()
        .unwrap();
    let path = source_dirs.sessions.join(format!("{branch}.jsonl"));
    assert_eq!(
        kloop_core::rollout::load_session(&path).unwrap(),
        vec![Message::user_text("live source")]
    );
    assert!(
        !default_dirs
            .sessions
            .join(format!("{branch}.jsonl"))
            .exists()
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A failed build drops the unpublished fork.
#[tokio::test]
async fn a_failed_fork_build_removes_the_new_session_file() {
    let dirs = test_dirs("fork-build-failure");
    let inner = factory(vec![vec![text("answer")]], dirs.offload.clone(), false);
    let calls = Arc::new(AtomicUsize::new(0));
    let failing: ConfigFactory = {
        let calls = Arc::clone(&calls);
        Arc::new(move |options, catalog, approver, questioner, notify| {
            if calls.fetch_add(1, Ordering::SeqCst) > 0 {
                anyhow::bail!("injected factory failure");
            }
            inner(options, catalog, approver, questioner, notify)
        })
    };
    let mut client = start_server(failing, &dirs);
    let src = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": src, "input": "q"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;
    let sessions_before = session_jsonl(&dirs.sessions);
    assert_eq!(sessions_before.len(), 1, "one source session");

    let fork_id = client
        .request("thread/fork", json!({"thread_id": src}))
        .await;
    let log = client.recv_until(|m| m["id"] == fork_id).await;
    let response = log.iter().find(|m| m["id"] == fork_id).unwrap();
    assert!(
        response["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("injected factory failure")),
        "{response}"
    );
    // Session files only: Windows keeps a per-session `.lock` beside each
    // transcript. A failed fork drops its unpublished `.tmp`; the destination's
    // `.lock` may remain.
    assert_eq!(
        session_jsonl(&dirs.sessions),
        sessions_before,
        "the failed fork left its session file behind"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

#[tokio::test]
async fn a_panicking_fork_build_is_answered_and_removed_before_shutdown() {
    let dirs = test_dirs("fork-build-panic");
    let inner = factory(vec![vec![text("answer")]], dirs.offload.clone(), false);
    let calls = AtomicUsize::new(0);
    let (unwind, gate) = tokio::sync::oneshot::channel();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let gate = Mutex::new(Some((entered, gate)));
    let panicking: ConfigFactory =
        Arc::new(move |options, catalog, approver, questioner, notify| {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                let (entered, gate) = gate.lock().unwrap().take().unwrap();
                entered.send(()).unwrap();
                let _ = gate.blocking_recv();
                panic!("injected factory panic");
            }
            inner(options, catalog, approver, questioner, notify)
        });
    let mut client = start_server(panicking, &dirs);
    let src = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": src, "input": "q"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;
    let source = format!("{src}.jsonl");

    let fork_request = client
        .request("thread/fork", json!({"thread_id": src}))
        .await;
    entered_rx.await.unwrap();
    let staged_id = std::fs::read_dir(&dirs.sessions)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "tmp"))
        .map(|path| kloop_core::rollout::session_id_of(&path))
        .expect("the pending fork has a temporary transcript");
    assert_eq!(session_jsonl(&dirs.sessions), vec![source.clone()]);
    let list = client.request("thread/list", json!({})).await;
    let response = client.recv_with_timeout(Duration::from_secs(5)).await;
    assert_eq!(response["id"], list);
    assert_eq!(response["result"]["threads"].as_array().unwrap().len(), 1);
    let resume = client
        .request("thread/resume", json!({"thread_id": staged_id}))
        .await;
    let response = client.recv_with_timeout(Duration::from_secs(5)).await;
    assert_eq!(response["id"], resume);
    assert_eq!(
        response["error"]["message"],
        format!("no session '{staged_id}'")
    );
    unwind.send(()).unwrap();

    let response = client.recv_with_timeout(Duration::from_secs(5)).await;
    assert_eq!(response["id"], fork_request);
    assert_eq!(response["error"]["code"], -32000);
    assert_eq!(response["error"]["message"], "config build panicked");
    assert_eq!(session_jsonl(&dirs.sessions), vec![source]);

    assert!(!dirs.sessions.join(format!("{staged_id}.tmp")).exists());

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// An illegal cut (splitting a user/assistant pair) and a missing source both
/// come back as clean errors; the illegal-cut error lists the legal points.
#[tokio::test]
async fn thread_fork_rejects_an_illegal_cut() {
    let dirs = test_dirs("fork-illegal");
    let mut client = start_server(
        factory(vec![vec![text("answer")]], dirs.offload.clone(), false),
        &dirs,
    );
    let src = client.init_and_start().await;
    client
        .request("turn/start", json!({"thread_id": src, "input": "q"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;

    // Cut #1 lands between the user message and its assistant reply — illegal.
    let bad = client
        .request("thread/fork", json!({"thread_id": src, "cut": 1}))
        .await;
    let log = client.recv_until(|m| m["id"] == bad).await;
    let msg = log.iter().find(|m| m["id"] == bad).unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        msg.contains("cannot fork") && msg.contains("#5"),
        "illegal-cut error must list the legal points: {msg}"
    );

    // Forking a session that does not exist is a clean error too.
    client
        .request("thread/fork", json!({"thread_id": "ghost"}))
        .await;
    let err = client.recv().await;
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no session")
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A slash-command `turn/start` input runs the command (not the model): its
/// output comes back as a `system` notification bracketed by turn/started and
/// turn/completed, no item events for a message, and no user message recorded.
#[tokio::test]
async fn slash_commands_surface_as_system_notifications() {
    let dirs = test_dirs("slash");
    // The script is never consumed — slash commands don't sample the model.
    let mut client = start_server(
        factory(vec![vec![text("unused")]], dirs.offload.clone(), false),
        &dirs,
    );
    let tid = client.init_and_start().await;

    // Provider control commands use the idle switch transaction directly: they
    // emit one bounded system result, not a turn bracket or usage event.
    let provider_start = client
        .request(
            "turn/start",
            json!({"thread_id": tid, "input": "/provider"}),
        )
        .await;
    let provider_log = client.recv_until(|m| m["id"] == provider_start).await;
    assert_eq!(methods_for_thread(&provider_log, &tid), vec!["system"]);
    assert_eq!(
        provider_log.last().unwrap()["result"],
        json!({"turn": null})
    );
    let provider_message = provider_log
        .iter()
        .find(|message| message["method"] == "system")
        .unwrap();
    assert!(
        provider_message["params"]["text"]
            .as_str()
            .unwrap()
            .contains("active:")
    );

    // /help lists the builtins as a system note; no item events appear.
    client
        .request("turn/start", json!({"thread_id": tid, "input": "/help"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(
        methods_for_thread(&log, &tid),
        vec![
            "turn/started",
            "system",
            "thread/token_usage/updated",
            "turn/completed",
        ]
    );
    let help_text = log.iter().find(|m| m["method"] == "system").unwrap()["params"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        help_text.contains("/help") && help_text.contains("/compact"),
        "help must list the builtins: {help_text}"
    );
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "completed");

    // An unknown command lists the available ones, still as a system note.
    client
        .request(
            "turn/start",
            json!({"thread_id": tid, "input": "/frobnicate"}),
        )
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert!(
        log.iter().find(|m| m["method"] == "system").unwrap()["params"]["text"]
            .as_str()
            .unwrap()
            .contains("unknown command")
    );

    // Commands record no user turns: while the thread is live its file holds
    // only the opening preamble.
    let path = dirs.sessions.join(format!("{tid}.jsonl"));
    let messages = kloop_core::rollout::load_session(&path).unwrap();
    assert!(
        messages.is_empty(),
        "slash commands must not record user turns: {messages:?}"
    );
    // Nor a terminal. The terminal is written by run_turn, which a command line
    // never reaches — a command reads and rewrites History, but nothing is
    // sampled, so there is no turn to end.
    let inspected = kloop_core::rollout::inspect_session(&path).unwrap();
    assert!(
        inspected.snapshot().terminals.is_empty(),
        "a slash command is not a model turn: {:?}",
        inspected.snapshot().terminals
    );
    drop(inspected);
    client.shutdown().await;
    // Nothing past the preamble was ever written, so shutdown removes the
    // file like any thread that never ran a turn (plan 251).
    assert!(!path.exists(), "an unused thread left its session file");
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A `/goal` that is not met yet runs its next turn on its own, in a bracket
/// with an id of its own, and stops when the check passes.
#[cfg(unix)]
#[tokio::test]
async fn a_goal_starts_its_next_turn_without_the_client() {
    let dirs = test_dirs("goal");
    std::fs::create_dir_all(&dirs.root).unwrap();
    let done = dirs.root.join("done");
    let mut client = start_server(
        factory(
            vec![
                vec![tool_use("c1", "bash", json!({"command": "true"}))],
                vec![text("not yet")],
                vec![tool_use(
                    "c2",
                    "bash",
                    json!({"command": format!("touch {}", done.display())}),
                )],
                vec![text("done")],
            ],
            dirs.offload.clone(),
            false,
        ),
        &dirs,
    );
    let tid = client.init_and_start().await;
    let input = format!("/goal --check '[ -e {} ]' make it", done.display());
    client
        .request("turn/start", json!({"thread_id": tid, "input": input}))
        .await;
    let mut log = client.recv_until(|m| m["method"] == "turn/completed").await;
    log.extend(client.recv_until(|m| m["method"] == "turn/completed").await);
    let turns: Vec<&Value> = log
        .iter()
        .filter(|m| m["method"] == "turn/completed")
        .map(|m| &m["params"]["turn"])
        .collect();
    assert_eq!(turns.len(), 2);
    assert_ne!(turns[0]["id"], turns[1]["id"]);
    let shown = serde_json::to_string(&log).unwrap();
    for note in [
        "goal set: ",
        "goal not met after 1 turn",
        "goal met after 2 turns",
    ] {
        assert!(shown.contains(note), "missing {note:?} in {shown}");
    }
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// The client is told how long its answer to a goal's check lasts, and cannot
/// make it last longer.
#[cfg(unix)]
#[tokio::test]
async fn a_goal_check_offers_once_and_says_what_it_covers() {
    let dirs = test_dirs("goal-approval");
    std::fs::create_dir_all(&dirs.root).unwrap();
    let ran = dirs.root.join("ran");
    let script = vec![vec![text("not yet")]];
    let mut client = start_server(factory(script, dirs.offload.clone(), true), &dirs);
    let tid = client.init_and_start().await;
    let input = format!(
        "/goal --max-turns 1 --check \"touch '{}'; exit 1\" make it",
        ran.display()
    );
    for (decision, set) in [("accept_for_project", false), ("accept", true)] {
        client
            .request("turn/start", json!({"thread_id": tid, "input": input}))
            .await;
        let log = client
            .recv_until(|m| m["method"] == "approval/request")
            .await;
        let request = log.last().unwrap();
        let params = &request["params"];
        assert_eq!(params["approval_scopes"], json!(["once"]), "{params}");
        assert!(params.get("remember_rules").is_none(), "{params}");
        let notice = params["notice"].as_str().unwrap();
        assert!(notice.contains("until the goal ends"), "{notice}");
        client
            .send(json!({
                "jsonrpc": "2.0", "id": request["id"], "result": {"decision": decision}
            }))
            .await;
        let log = client.recv_until(|m| m["method"] == "turn/completed").await;
        assert_eq!(ran.exists(), set, "{decision}: {log:?}");
        let shown = serde_json::to_string(&log).unwrap();
        assert_eq!(shown.contains("goal set: "), set, "{decision}: {shown}");
        assert!(
            !log.iter().any(|m| m["method"] == "approval/request"),
            "one answer covers the check after the turn: {log:?}"
        );
    }
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A reopened thread says that it still has a goal, and starts nothing.
#[cfg(unix)]
#[tokio::test]
async fn a_reopened_thread_says_its_goal_is_paused() {
    let dirs = test_dirs("goal-reopened");
    std::fs::create_dir_all(&dirs.root).unwrap();
    let build = factory(vec![vec![text("not yet")]], dirs.offload.clone(), false);
    let mut client = start_server(Arc::clone(&build), &dirs);
    let tid = client.init_and_start().await;
    client
        .request(
            "turn/start",
            json!({"thread_id": tid, "input": "/goal --check false --max-turns 1 make it"}),
        )
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;
    client.shutdown().await;

    let mut client = start_server(build, &dirs);
    client.initialize().await;
    let resume = client
        .request("thread/resume", json!({"thread_id": tid}))
        .await;
    let log = client.recv_until(|m| m["id"] == resume).await;
    let notes: Vec<&str> = log
        .iter()
        .filter(|m| m["method"] == "note")
        .filter_map(|m| m["params"]["text"].as_str())
        .collect();
    assert_eq!(notes.len(), 1, "{log:?}");
    assert!(
        notes[0].starts_with("this session has a goal, paused after 1 turn (it reached"),
        "{notes:?}"
    );
    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// `/provider` uses the idle provider transaction, so it must not leave a turn
/// id in the event projection that never completes. Its `turn/start` response
/// says so directly: `turn` is null, and no bracket event ever follows.
#[tokio::test]
async fn provider_command_creates_no_turn_in_the_event_projection() {
    let dirs = test_dirs("provider-command-projection");
    let mut client = start_server(
        factory(vec![vec![text("unused")]], dirs.offload.clone(), false),
        &dirs,
    );
    let thread_id = client.init_and_start().await;

    let start = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "/provider"}),
        )
        .await;
    let log = client.recv_until(|m| m["id"] == start).await;
    let response = log
        .iter()
        .find(|m| m["id"] == start)
        .expect("turn/start is answered");
    assert_eq!(
        response["result"],
        json!({"turn": null}),
        "a provider command opens no turn to return an id for: {response}"
    );
    assert!(
        !log.iter().any(|m| m["method"] == "turn/started"),
        "a provider command opens no turn bracket: {log:?}"
    );

    let sync = client
        .request("thread/events/sync", json!({"thread_id": thread_id}))
        .await;
    let snapshot = client.recv_until(|m| m["id"] == sync).await;
    let snapshot = snapshot.last().unwrap();
    assert_eq!(
        snapshot["result"]["snapshot"]["tail"]["turns"],
        json!([]),
        "a provider command must not leave an in_progress turn: {snapshot}"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A `/provider …` input runs the same effort check as the TUI/plain command:
/// a level the target model did not declare is refused before a route revision
/// lands, instead of failing the next request halfway into a turn.
#[tokio::test]
async fn a_provider_command_refuses_an_effort_the_target_model_does_not_declare() {
    let dirs = test_dirs("provider-command-effort");
    let mut client = start_server(narrow_effort_factory(dirs.offload.clone()), &dirs);
    let thread_id = client.init_and_start().await;

    let start = client
        .request(
            "turn/start",
            json!({"thread_id": thread_id, "input": "/provider mock model-a high"}),
        )
        .await;
    let log = client.recv_until(|m| m["id"] == start).await;
    let text = log
        .iter()
        .find(|m| m["method"] == "system")
        .and_then(|m| m["params"]["text"].as_str())
        .expect("the refusal is reported");
    assert_eq!(
        text,
        "provider switch failed: 'high' is not among the efforts declared for model 'model-a' (low, medium)"
    );
    assert!(
        !log.iter().any(|m| m["method"] == "thread/provider/changed"),
        "a refused switch publishes no route: {log:?}"
    );

    client
        .request("thread/read", json!({"thread_id": thread_id}))
        .await;
    let read = client.recv().await;
    assert_eq!(
        read["result"]["thread"]["route"],
        json!({
            "revision": 1,
            "provider_id": "mock",
            "api_family": "mock",
            "model": "mock",
            "continuity": "preserved",
        }),
        "a refused switch leaves the route untouched: {read}"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A steer pushed while `/provider` holds the thread's single-flight gate is
/// still queued in the inbox. Releasing the thread has to re-announce it: the
/// activity notification that arrived during the idle-transaction window was
/// consumed while `running` was already true.
#[tokio::test]
async fn steer_sent_during_a_provider_command_is_delivered_afterwards() {
    let dirs = test_dirs("provider-command-steer");
    let mut client = start_server(
        factory(
            vec![vec![text("delivery answer")]],
            dirs.offload.clone(),
            false,
        ),
        &dirs,
    );
    client.initialize().await;

    for attempt in 0..12 {
        let started = client.request("thread/start", json!({})).await;
        let started = client.recv_until(|m| m["id"] == started).await;
        let thread_id = started.last().unwrap()["result"]["thread"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        client
            .request(
                "turn/start",
                json!({"thread_id": thread_id, "input": "/provider"}),
            )
            .await;
        client
            .request(
                "turn/steer",
                json!({"thread_id": thread_id, "input": format!("steer {attempt}")}),
            )
            .await;
        let log = client.recv_until(|m| m["method"] == "turn/completed").await;
        assert!(
            log.iter().any(|m| m["method"] == "system"),
            "the provider command still reports its result: {log:?}"
        );
        assert_eq!(
            steered_texts(&dirs, &thread_id),
            vec![format!("steer {attempt}")],
            "the steer queued behind /provider was never delivered"
        );
    }

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A delivery turn blocked by a `pre_turn` hook leaves its inbox items
/// unconsumed. Re-announcing that same batch would run the hook again forever,
/// so only activity that arrived during the turn may wake the worker.
#[tokio::test]
async fn a_blocked_pre_turn_hook_does_not_retry_the_same_delivery() {
    let dirs = test_dirs("hook-block");
    let marker = dirs.root.join("hook-runs");
    let mut client = start_server(
        blocked_hook_factory(dirs.offload.clone(), marker.clone()),
        &dirs,
    );
    let thread_id = client.init_and_start().await;

    // Idle steer: the worker's inbox branch starts a delivery-only turn.
    client
        .request(
            "turn/steer",
            json!({"thread_id": thread_id, "input": "work"}),
        )
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(log.last().unwrap()["params"]["turn"]["status"], "error");

    tokio::time::sleep(Duration::from_millis(300)).await;
    let runs = std::fs::read_to_string(&marker)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        runs, 1,
        "the same blocked delivery was retried {runs} times"
    );

    // The server is still alive and serving other methods.
    let request = client.request("provider/catalog/read", json!({})).await;
    let response = client.recv_until(|m| m["id"] == request).await;
    assert!(response.last().unwrap()["result"].is_object());

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// A thread is one session, so the server refuses `/clear` and points at
/// `thread/start`; the thread's History is left exactly as it was.
#[tokio::test]
async fn clear_command_is_refused_and_leaves_the_thread_alone() {
    let dirs = test_dirs("slash-clear");
    let mut client = start_server(
        factory(vec![vec![text("an answer")]], dirs.offload.clone(), false),
        &dirs,
    );
    let tid = client.init_and_start().await;

    // A real turn populates history first.
    client
        .request("turn/start", json!({"thread_id": tid, "input": "hello"}))
        .await;
    client.recv_until(|m| m["method"] == "turn/completed").await;

    client
        .request("turn/start", json!({"thread_id": tid, "input": "/clear"}))
        .await;
    let log = client.recv_until(|m| m["method"] == "turn/completed").await;
    assert_eq!(
        methods_for_thread(&log, &tid),
        vec![
            "turn/started",
            "system",
            "thread/token_usage/updated",
            "turn/completed",
        ]
    );
    assert_eq!(
        log.iter().find(|m| m["method"] == "system").unwrap()["params"]["text"],
        "/clear is not available on the server — start a new thread with thread/start"
    );

    client.shutdown().await;
    let messages =
        kloop_core::rollout::load_session(&dirs.sessions.join(format!("{tid}.jsonl"))).unwrap();
    assert_eq!(
        messages.len(),
        2,
        "the thread keeps its history: {messages:?}"
    );
    let _ = std::fs::remove_dir_all(&dirs.root);
}

/// Plan 102 against a live endpoint. The unit tests only lock the request body
/// kloop builds; this is the one that learns which effort levels the model on
/// the other end actually takes — and it is what proved the levels are a
/// property of the **model**, not the rail — and that produced the vocabulary
/// itself: `minimal` was dropped after every model measured refused it.
///
/// It sweeps kloop's whole vocabulary, prints the accepted/refused table, and
/// asserts only what every reasoning model owes: `low`/`medium`/`high` sample
/// successfully, `unset` (no field at all) samples successfully, and a level
/// kloop does not spell is refused by kloop before any request. A completed turn
/// is the signal — the request body is not observable from here.
///
/// One rail per run, selected by KLOOP_PROVIDER (anthropic | openai |
/// openai-responses) with that rail's usual credential/model variables:
///
///   KLOOP_PROVIDER=openai-responses OPENAI_API_KEY=… OPENAI_BASE_URL=… \
///     OPENAI_MODEL=gpt-5.6-sol cargo test -p kloop-server --test server \
///     real_effort_sweep_contract -- --exact --ignored --nocapture
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires real Anthropic, OpenAI Chat, or OpenAI Responses credentials"]
async fn real_effort_sweep_contract() {
    let rail = required_real_env("KLOOP_PROVIDER");
    let (api_family, key, base, model) = match rail.as_str() {
        "anthropic" => (
            kloop_protocol::ProviderApiFamily::AnthropicMessages,
            required_real_env("ANTHROPIC_API_KEY"),
            required_real_env("ANTHROPIC_BASE_URL"),
            required_real_env("ANTHROPIC_MODEL"),
        ),
        "openai" => (
            kloop_protocol::ProviderApiFamily::OpenAiChatCompletions,
            required_real_env("OPENAI_API_KEY"),
            required_real_env("OPENAI_BASE_URL"),
            required_real_env("OPENAI_MODEL"),
        ),
        "openai-responses" => (
            kloop_protocol::ProviderApiFamily::OpenAiResponses,
            required_real_env("OPENAI_API_KEY"),
            required_real_env("OPENAI_BASE_URL"),
            required_real_env("OPENAI_MODEL"),
        ),
        other => {
            panic!("KLOOP_PROVIDER '{other}' must be anthropic, openai, or openai-responses")
        }
    };
    let base = base.trim_end_matches('/').to_string();
    let provider_id = format!("{rail}-real");

    let factory_key = key.clone();
    let factory_base = base.clone();
    let catalog = Arc::new(
        kloop_core::provider_route::ProviderCatalog::new(vec![
            kloop_core::provider_route::ProviderCatalogEntry {
                id: provider_id.clone(),
                api_family,
                endpoint_fingerprint: Provider::endpoint_fingerprint_for(api_family, &base),
                default_model: model.clone(),
                models: vec![model.clone()],
                context_window: None,
                max_output_tokens: None,
                availability: kloop_protocol::ProviderAvailabilityCode::Ready,
                // The sweep sets every level explicitly; starting from "no field
                // sent" keeps the first turn a clean control.
                default_effort: None,
                factory: Arc::new(move || {
                    let key = factory_key.clone();
                    let base = factory_base.clone();
                    Ok(match api_family {
                        kloop_protocol::ProviderApiFamily::AnthropicMessages => {
                            Provider::Anthropic {
                                cred: Credential::api_key(key),
                                base,
                                prompt_cache: true,
                                thinking_signature:
                                    kloop_provider::ThinkingSignaturePolicy::Required,
                            }
                        }
                        kloop_protocol::ProviderApiFamily::OpenAiChatCompletions => {
                            Provider::OpenAiCompat {
                                cred: Credential::bearer(key),
                                base,
                                output_cap_field: kloop_provider::ChatOutputCapField::MaxTokens,
                            }
                        }
                        kloop_protocol::ProviderApiFamily::OpenAiResponses => {
                            Provider::OpenAiResponses {
                                cred: Credential::bearer(key),
                                base,
                            }
                        }
                        kloop_protocol::ProviderApiFamily::Mock => {
                            unreachable!("a real rail is selected above")
                        }
                    })
                }),
            },
        ])
        .unwrap(),
    );

    let dirs = test_dirs("real-effort-sweep");
    std::fs::create_dir_all(&dirs.root).unwrap();
    let cwd = std::fs::canonicalize(&dirs.root).unwrap();
    let mut server = ServerConfig::new(
        real_switch_factory(dirs.offload.clone()),
        ServerPaths {
            store: dirs.store.clone(),
        },
    );
    server.provider_catalog = Arc::clone(&catalog);
    let mut client = start_server_with_config(server);
    client.initialize().await;

    let start_id = client
        .request(
            "thread/start",
            json!({"cwd": cwd, "provider_id": provider_id, "model": model}),
        )
        .await;
    let started = client.recv_with_timeout(Duration::from_secs(60)).await;
    assert_eq!(started["id"], start_id);
    assert!(started.get("error").is_none(), "real thread start failed");
    let thread_id = started["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Nothing configured, so the route publishes no effort and sends no field.
    assert!(started["result"]["thread"]["route"]["effort"].is_null());

    // The no-field control first. If this fails the endpoint is simply
    // unavailable and every effort row below would be noise — that control is
    // what identified a throttled rail as throttled rather than effort-refusing.
    let cleared = run_real_command(&mut client, &thread_id, "/effort unset").await;
    assert!(
        cleared.starts_with("effort: unset —"),
        "unexpected: {cleared}"
    );
    assert_eq!(
        probe_real_effort(
            &mut client,
            &thread_id,
            "Reply exactly EFFORT_UNSET and nothing else.",
        )
        .await,
        EffortOutcome::Accepted,
        "the no-field control must sample cleanly, or the rows below are noise"
    );

    println!("== {rail} / {model} ==");
    println!("  (no field) ACCEPTED");
    let mut outcomes = Vec::new();
    for effort in kloop_protocol::ReasoningEffort::ALL {
        let shown = run_real_command(&mut client, &thread_id, &format!("/effort {effort}")).await;
        assert!(
            shown.starts_with(&format!("effort: {effort} (provider {provider_id})")),
            "unexpected /effort output for {effort}: {shown}"
        );
        let outcome = probe_real_effort(
            &mut client,
            &thread_id,
            &format!("Reply exactly EFFORT_{effort} and nothing else."),
        )
        .await;
        match &outcome {
            EffortOutcome::Accepted => println!("  {effort:<8} ACCEPTED"),
            EffortOutcome::Refused(error) => {
                let error = error.replace('\n', " ");
                println!("  {effort:<8} REFUSED  {}", &error[..error.len().min(200)]);
            }
            EffortOutcome::RateLimited(_) => {
                println!("  {effort:<8} INCONCLUSIVE (endpoint rate-limited)")
            }
        }
        outcomes.push((*effort, outcome));
    }

    // The floor every reasoning model owes; the rest of the table is this
    // model's own contract and is reported, not asserted. A throttled row is
    // called out as such — it is not evidence either way.
    for required in [
        kloop_protocol::ReasoningEffort::Low,
        kloop_protocol::ReasoningEffort::Medium,
        kloop_protocol::ReasoningEffort::High,
    ] {
        match outcomes
            .iter()
            .find(|(effort, _)| *effort == required)
            .map(|(_, outcome)| outcome)
        {
            Some(EffortOutcome::Accepted) => {}
            Some(EffortOutcome::RateLimited(error)) => panic!(
                "endpoint stayed rate-limited on '{required}' after retries, \
                 so this run proves nothing about it: {error}"
            ),
            other => panic!(
                "{model} refused '{required}', which every reasoning model is \
                 expected to take: {other:?}"
            ),
        }
    }

    // kloop enforces its own spelling and nothing else — no request is made.
    let unknown = run_real_command(&mut client, &thread_id, "/effort hgih").await;
    assert!(
        unknown.starts_with("unknown effort 'hgih'"),
        "unexpected: {unknown}"
    );

    client.shutdown().await;
    let _ = std::fs::remove_dir_all(&dirs.root);
}
