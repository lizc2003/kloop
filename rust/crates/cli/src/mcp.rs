//! MCP 门面与启动编排；配置、生命周期、工具和资源适配各在子模块中。

mod config;
mod lifecycle;
mod resources;
mod tools;

#[cfg(test)]
mod testutil;

use std::sync::Arc;

use anyhow::Result;
use kloop_core::tools::ToolSource;
use kloop_mcp::McpAuthenticationError;
use kloop_mcp::McpClient;
use kloop_mcp::McpNotification;
use kloop_mcp::McpServerCapabilities;
use kloop_mcp::McpSessionReinitialized;
use kloop_mcp::McpToolDefinition;
use kloop_mcp::McpTransportHealth;
use kloop_mcp::oauth::OAuthSession;
use kloop_server::McpServerState;
use kloop_server::McpServerStatus;
use kloop_server::McpToolInfo;
use tokio_util::sync::CancellationToken;

pub use config::McpServerConfig;
pub use config::McpTransport;
pub(crate) use config::load_defer_threshold;
pub use config::load_mcp_servers;
pub use config::qualified_name;
pub use lifecycle::McpConnections;
pub use lifecycle::McpLifecycleOwner;

use config::http_headers_for;
use lifecycle::McpAuthAvailability;
use lifecycle::McpFailureKind;
use lifecycle::spawn_health_monitor;
use resources::McpResourceServer;
use resources::McpResourceSource;
use tools::McpToolSource;
use tools::spawn_tool_refresh;

use crate::mcp_auth::CredentialStore;
use crate::mcp_auth::NoteSink;

const DYNAMIC_CATALOG_UNSUPPORTED: &str = "server advertises tools/list_changed, but this transport has no notification stream; the startup tool catalog will remain fixed";

fn dynamic_catalog_message(
    capabilities: &McpServerCapabilities,
    has_notifications: bool,
) -> Option<&'static str> {
    (capabilities.tools_list_changed && !has_notifications).then_some(DYNAMIC_CATALOG_UNSUPPORTED)
}

async fn initial_tool_catalog(
    client: &McpClient,
    capabilities: &mut McpServerCapabilities,
) -> Result<Vec<McpToolDefinition>> {
    match client.list_tools().await {
        Ok(advertised) => Ok(advertised),
        Err(error) => match error.downcast_ref::<McpSessionReinitialized>() {
            Some(session) => {
                *capabilities = session.capabilities.clone();
                client.list_tools().await
            }
            None => Err(error),
        },
    }
}

/// The first catalog plus any `tools/list_changed` already queued while it was
/// fetched. The receiver must exist before that first `tools/list`; a change
/// that raced it means the list may predate the change, so re-list until the
/// queue is empty (bounded — the refresh listener handles later changes).
async fn initial_tool_catalog_with_notifications(
    client: &McpClient,
    capabilities: &mut McpServerCapabilities,
    notifications: &mut Option<tokio::sync::broadcast::Receiver<McpNotification>>,
) -> Result<Vec<McpToolDefinition>> {
    let mut advertised = initial_tool_catalog(client, capabilities).await?;
    // A session reinitialized during the list can gain the capability.
    if notifications.is_none() && capabilities.tools_list_changed {
        *notifications = client.subscribe_notifications();
    }
    if let Some(notifications) = notifications.as_mut() {
        for _ in 0..2 {
            if !drain_catalog_changes(notifications) {
                break;
            }
            advertised = initial_tool_catalog(client, capabilities).await?;
        }
    }
    Ok(advertised)
}

/// Drain queued transport notifications and report whether any invalidated
/// the tool catalog. A lagged receiver also means "something changed".
fn drain_catalog_changes(
    notifications: &mut tokio::sync::broadcast::Receiver<McpNotification>,
) -> bool {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut changed = false;
    loop {
        match notifications.try_recv() {
            Ok(McpNotification::ToolsListChanged) => changed = true,
            Ok(McpNotification::ResourcesListChanged | McpNotification::ResourceUpdated { .. }) => {
            }
            Err(TryRecvError::Lagged(_)) => changed = true,
            Err(TryRecvError::Empty | TryRecvError::Closed) => return changed,
        }
    }
}

fn classify_startup_failure(
    server: &McpServerConfig,
    error: &anyhow::Error,
    oauth_status_session: Option<&Arc<OAuthSession>>,
    startup_auth: Option<McpAuthAvailability>,
) -> (Option<McpAuthAvailability>, McpFailureKind) {
    let typed_auth = error.downcast_ref::<McpAuthenticationError>().is_some();
    let oauth_reauthentication = oauth_status_session.is_some_and(|oauth| oauth.needs_relogin());
    let failed_auth = if typed_auth {
        // `StaticCredentialUnavailable` used to mean "the env var was not
        // set", which could be known before connecting. A token written in
        // the config is always present, so the state now means the only thing
        // left it can mean: the server rejected the one we have.
        Some(match &server.transport {
            McpTransport::Http {
                bearer_token: Some(_),
                ..
            } => McpAuthAvailability::StaticCredentialUnavailable,
            McpTransport::Http {
                bearer_token: None, ..
            } if oauth_status_session.is_some() => McpAuthAvailability::ReauthenticationRequired,
            McpTransport::Http {
                bearer_token: None, ..
            } => McpAuthAvailability::LoginRequired,
            McpTransport::Stdio { .. } => McpAuthAvailability::NotApplicable,
        })
    } else if oauth_reauthentication {
        Some(McpAuthAvailability::ReauthenticationRequired)
    } else {
        startup_auth
    };
    let failure = if typed_auth || oauth_reauthentication {
        McpFailureKind::Authentication
    } else {
        McpFailureKind::Startup
    };
    (failed_auth, failure)
}

/// A startup failure as one safe category. The categories are the ones a person
/// can act on; everything else is a protocol error, because printing the raw
/// chain can quote credentials, commands, or env.
fn startup_failure_reason(error: &anyhow::Error) -> String {
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<McpAuthenticationError>().is_some())
    {
        return "authentication rejected".to_string();
    }
    for cause in error.chain() {
        let text = cause.to_string();
        // `mcp http <status>: <body>` — the body is the server's, not ours.
        if let Some(rest) = text.strip_prefix("mcp http ")
            && let Some(code) = rest.split_whitespace().next()
            && !code.is_empty()
            && code.chars().all(|character| character.is_ascii_digit())
        {
            return format!("server returned HTTP {code}");
        }
        if text.contains("no response within") {
            return "the server did not respond before the deadline".to_string();
        }
        // Both the stdio spawn context and the child's stdio setup use this
        // shape; the process never reached the handshake.
        if text.starts_with("cannot spawn mcp server") {
            return "could not start the server process".to_string();
        }
    }
    "protocol or transport error".to_string()
}

/// One configured server's startup work: the immutable planning state (built in
/// config order) plus whatever the concurrent connect produced.
struct ServerStartup {
    server: McpServerConfig,
    source: Arc<McpToolSource>,
    oauth_capable: bool,
    startup_auth: Option<McpAuthAvailability>,
    oauth_status_session: Option<Arc<OAuthSession>>,
    outcome: Result<ConnectedServer>,
}

/// Everything one server needs before its handshake can start. Split from the
/// connect so a front-end can build its config from the planned sources first
/// and only then wait for the network.
struct ServerPlan {
    server: McpServerConfig,
    source: Arc<McpToolSource>,
    oauth_capable: bool,
    startup_auth: Option<McpAuthAvailability>,
    oauth_status_session: Option<Arc<OAuthSession>>,
    oauth_session: Result<Option<Arc<OAuthSession>>>,
}

/// One server reaching a terminal startup state, in completion order. The TUI
/// renders this as its startup line; `done` counts settlements, not tools.
#[derive(Clone, Copy, Debug)]
pub struct McpStartupProgress<'a> {
    pub done: usize,
    pub total: usize,
    pub name: &'a str,
    pub connected: bool,
}

/// What a successful connection hands to the ordered post-processing pass.
struct ConnectedServer {
    client: Arc<McpClient>,
    oauth: Option<Arc<OAuthSession>>,
    capabilities: McpServerCapabilities,
    notifications: Option<tokio::sync::broadcast::Receiver<McpNotification>>,
    health: Option<tokio::sync::watch::Receiver<McpTransportHealth>>,
    advertised: Vec<McpToolDefinition>,
}

/// Shared progress sink for concurrently polled connects: completion order is
/// the order servers settle, so a single atomic counter is enough.
struct ProgressSink<'a> {
    callback: &'a (dyn Fn(McpStartupProgress<'_>) + Sync),
    done: &'a std::sync::atomic::AtomicUsize,
    total: usize,
}

/// Spawn + handshake + tool discovery for one planned server.
async fn connect_one(plan: ServerPlan, progress: Option<&ProgressSink<'_>>) -> ServerStartup {
    let ServerPlan {
        server,
        source,
        oauth_capable,
        startup_auth,
        oauth_status_session,
        oauth_session,
    } = plan;
    let outcome = async {
        let (client, oauth) = match &server.transport {
            McpTransport::Stdio { command, env } => (McpClient::spawn(command, env)?, None),
            McpTransport::Http {
                url,
                bearer_token,
                http_headers,
                ..
            } => {
                let headers = http_headers_for(bearer_token, http_headers);
                let oauth = oauth_session?;
                (McpClient::http(url.clone(), headers, oauth.clone())?, oauth)
            }
        };
        let client = Arc::new(client);
        let health = client.subscribe_health();
        let mut capabilities = client.initialize().await?;
        // Subscribe before the first list: a list_changed emitted while that
        // list is in flight would otherwise be dropped, leaving the published
        // catalog (and its read-only hints) stale until the next change.
        let mut notifications = capabilities
            .tools_list_changed
            .then(|| client.subscribe_notifications())
            .flatten();
        let advertised =
            initial_tool_catalog_with_notifications(&client, &mut capabilities, &mut notifications)
                .await?;
        anyhow::Ok(ConnectedServer {
            client,
            oauth,
            capabilities,
            notifications,
            health,
            advertised,
        })
    }
    .await;
    if let Some(progress) = progress {
        let done = progress
            .done
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        (progress.callback)(McpStartupProgress {
            done,
            total: progress.total,
            name: &server.name,
            connected: outcome.is_ok(),
        });
    }
    ServerStartup {
        server,
        source,
        oauth_capable,
        startup_auth,
        oauth_status_session,
        outcome,
    }
}

/// Planned MCP startup: sources exist and read as `Starting`, but no process or
/// request has been started yet. A front-end can build a `Config` over these
/// sources immediately and connect afterwards; the same `Arc`s become ready in
/// place, so later rounds see the catalog without rebuilding the config.
pub struct McpStartup {
    lifecycle: McpLifecycleOwner,
    plans: Vec<ServerPlan>,
    sources: Vec<Arc<dyn ToolSource>>,
}

impl McpStartup {
    pub fn plan(servers: Vec<McpServerConfig>, notes: NoteSink) -> Result<Self> {
        let store = Arc::new(CredentialStore::with_notes(
            crate::user_config::oauth_store_path()?,
            notes,
        ));
        let lifecycle = McpLifecycleOwner::default();
        let mut resource_servers = Vec::new();
        let mut plans = Vec::new();
        let mut sources: Vec<Arc<dyn ToolSource>> = Vec::new();
        for server in servers {
            let source = McpToolSource::planned(&server);
            lifecycle.register_source(source.clone());
            source.starting();
            resource_servers.push(McpResourceServer {
                name: server.name.clone(),
                source: source.clone(),
            });
            sources.push(source.clone());
            // A remote server with no static bearer takes the OAuth path: use a
            // stored token if the user has logged in; else connect
            // unauthenticated and, if that's rejected, point them at the login
            // command.
            let oauth_capable = matches!(
                &server.transport,
                McpTransport::Http {
                    bearer_token: None,
                    ..
                }
            );
            let oauth_session = match &server.transport {
                McpTransport::Http {
                    url,
                    bearer_token: None,
                    ..
                } => store.session_for(&server.name, url),
                _ => Ok(None),
            };
            if let Ok(Some(session)) = &oauth_session {
                lifecycle.register_oauth_session(Arc::clone(session));
            }
            let startup_auth = if oauth_capable {
                Some(match &oauth_session {
                    Ok(Some(_)) => McpAuthAvailability::OAuthAvailable,
                    Ok(None) | Err(_) => McpAuthAvailability::LoginRequired,
                })
            } else {
                None
            };
            let oauth_status_session = oauth_session
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .cloned();
            plans.push(ServerPlan {
                server,
                source,
                oauth_capable,
                startup_auth,
                oauth_status_session,
                oauth_session,
            });
        }
        if !resource_servers.is_empty() {
            sources.push(Arc::new(McpResourceSource::new(resource_servers)));
        }
        Ok(Self {
            lifecycle,
            plans,
            sources,
        })
    }

    /// The sources a `Config` built before connecting must hold: one per server
    /// in configuration order, then the resource helpers. Pre-creating the
    /// resource source is what lets a pre-connect config keep its routes.
    pub fn sources(&self) -> Vec<Arc<dyn ToolSource>> {
        self.sources.clone()
    }

    pub fn server_count(&self) -> usize {
        self.plans.len()
    }

    pub fn lifecycle(&self) -> McpLifecycleOwner {
        self.lifecycle.clone()
    }

    /// Spawn + handshake + tool discovery for every planned server. Servers are
    /// connected concurrently, so a slow or hanging one costs only its own
    /// timeout instead of every later server's too. Results are folded back in
    /// configuration order because tool-name collision precedence and the
    /// warning stream depend on it; `progress` fires in completion order for
    /// front-ends that show startup movement. A failing server degrades to a
    /// warning but retains a source-owned unavailable route.
    pub async fn connect(
        self,
        warn: &(dyn Fn(&str) + Sync),
        progress: Option<&(dyn Fn(McpStartupProgress<'_>) + Sync)>,
    ) -> Result<McpConnections> {
        let Self {
            lifecycle,
            plans,
            sources,
        } = self;
        let done = std::sync::atomic::AtomicUsize::new(0);
        let total = plans.len();
        let sink = progress.map(|callback| ProgressSink {
            callback,
            done: &done,
            total,
        });
        let startups = plans
            .into_iter()
            .map(|plan| connect_one(plan, sink.as_ref()));
        let mut statuses = Vec::new();
        for startup in futures::future::join_all(startups).await {
            let ServerStartup {
                server,
                source,
                oauth_capable,
                startup_auth,
                oauth_status_session,
                outcome,
            } = startup;
            let transport = server.transport.kind();
            match outcome {
                Ok(ConnectedServer {
                    client,
                    oauth,
                    capabilities,
                    notifications,
                    health,
                    advertised,
                }) => {
                    let count = advertised.len();
                    let has_notifications = notifications.is_some();
                    source.ready(
                        client,
                        oauth,
                        capabilities.clone(),
                        advertised,
                        has_notifications,
                        warn,
                    );
                    let tools = source
                        .state
                        .read()
                        .unwrap()
                        .catalog
                        .defs
                        .iter()
                        .map(|def| McpToolInfo {
                            name: def.name.clone(),
                            description: def.description.clone(),
                        })
                        .collect();
                    let dynamic_message = dynamic_catalog_message(&capabilities, has_notifications)
                        .map(str::to_string);
                    if let Some(message) = &dynamic_message {
                        warn(&format!("mcp server '{}': {message}", server.name));
                    }
                    warn(&format!(
                        "mcp server '{}': connected, {count} tool(s)",
                        server.name
                    ));
                    statuses.push(McpServerStatus {
                        name: server.name.clone(),
                        transport,
                        state: McpServerState::Connected,
                        tools,
                        message: dynamic_message,
                    });
                    let source_closed = CancellationToken::new();
                    if let Some(health) = health {
                        spawn_health_monitor(
                            &lifecycle,
                            source.clone(),
                            health,
                            source_closed.clone(),
                        );
                    }
                    if let Some(notifications) = notifications {
                        spawn_tool_refresh(
                            &lifecycle,
                            source.clone(),
                            notifications,
                            source_closed,
                        );
                    }
                }
                Err(error) => {
                    let (failed_auth, failure) = classify_startup_failure(
                        &server,
                        &error,
                        oauth_status_session.as_ref(),
                        startup_auth,
                    );
                    source.startup_failed(failed_auth, failure);
                    // A category, never the raw chain: errors may quote URL
                    // credentials, commands, or env, and Desktop forwards this
                    // to the WebView. There is no engine log to point at.
                    let reason = startup_failure_reason(&error);
                    let hint = if oauth_capable {
                        format!("; if it needs OAuth, run: kloop mcp login {}", server.name)
                    } else {
                        String::new()
                    };
                    warn(&format!(
                        "mcp server '{}' unavailable: {reason}{hint}",
                        server.name
                    ));
                    statuses.push(McpServerStatus {
                        name: server.name.clone(),
                        transport,
                        state: McpServerState::Unavailable,
                        tools: Vec::new(),
                        message: Some(format!("connection or tool discovery failed: {reason}")),
                    });
                }
            }
        }
        Ok(McpConnections {
            sources,
            statuses,
            lifecycle,
        })
    }
}

/// Plan and connect in one step, for front-ends that have nothing to show until
/// the catalog is settled.
pub async fn connect_servers(
    servers: Vec<McpServerConfig>,
    warn: &(dyn Fn(&str) + Sync),
    notes: NoteSink,
) -> Result<McpConnections> {
    McpStartup::plan(servers, notes)?.connect(warn, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;

    use kloop_core::tools::SourceDefinitionState;
    use kloop_server::McpTransportKind;
    #[cfg(unix)]
    use serde_json::json;

    /// The warning and the protocol status both show this string; it must name
    /// what happened without carrying the chain that says where and with what.
    #[test]
    fn startup_failure_reason_is_a_category_only() {
        let spawn = anyhow::Error::new(std::io::Error::from_raw_os_error(2))
            .context("cannot spawn mcp server '/x/secret-command'");
        assert_eq!(
            startup_failure_reason(&spawn),
            "could not start the server process"
        );

        for timed_out in [
            anyhow::anyhow!("initialize: no response within 30s"),
            anyhow::anyhow!("mcp http: no response within 30s"),
        ] {
            assert_eq!(
                startup_failure_reason(&timed_out),
                "the server did not respond before the deadline"
            );
        }

        let http = anyhow::anyhow!("mcp http 503 Service Unavailable: TOKEN=secret");
        assert_eq!(startup_failure_reason(&http), "server returned HTTP 503");
        assert!(startup_failure_reason(&http).find("secret").is_none());

        let auth = anyhow::Error::new(McpAuthenticationError);
        assert_eq!(startup_failure_reason(&auth), "authentication rejected");

        let protocol = anyhow::anyhow!("invalid json-rpc envelope");
        assert_eq!(
            startup_failure_reason(&protocol),
            "protocol or transport error"
        );
    }

    #[tokio::test]
    async fn failed_connections_remain_visible_without_leaking_details() {
        let warnings = std::sync::Mutex::new(Vec::new());
        let warn = |warning: &str| warnings.lock().unwrap().push(warning.to_string());
        let connections = connect_servers(
            vec![McpServerConfig {
                name: "broken".into(),
                transport: McpTransport::Stdio {
                    command: vec!["/definitely/missing/kloop-mcp-secret".into()],
                    env: BTreeMap::from([("TOKEN".into(), "SUPER-SECRET".into())]),
                },
                readonly_tools: Vec::new(),
                trust_readonly_hint: false,
            }],
            &warn,
            NoteSink::default(),
        )
        .await
        .unwrap();

        assert_eq!(connections.sources.len(), 2);
        match connections.sources[0].definition_state("broken__echo") {
            SourceDefinitionState::UnavailableByPrefix { reason } => {
                assert!(reason.contains("unavailable, not missing"), "{reason}");
            }
            state => panic!("failed source was not retained: {state:?}"),
        }
        assert_eq!(
            connections.statuses,
            vec![McpServerStatus {
                name: "broken".into(),
                transport: McpTransportKind::Stdio,
                state: McpServerState::Unavailable,
                tools: Vec::new(),
                message: Some(
                    "connection or tool discovery failed: could not start the server process"
                        .into(),
                ),
            }]
        );
        let wire = serde_json::to_string(&connections.statuses).unwrap();
        assert!(!wire.contains("SUPER-SECRET"));
        assert!(!wire.contains("kloop-mcp-secret"));
        let warnings = warnings.lock().unwrap();
        assert_eq!(
            *warnings,
            vec!["mcp server 'broken' unavailable: could not start the server process".to_string()]
        );
        assert!(!warnings[0].contains("SUPER-SECRET"));
        assert!(!warnings[0].contains("kloop-mcp-secret"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_tool_list_recovers_reinitialized_http_session() {
        use wiremock::Mock;
        use wiremock::MockServer;
        use wiremock::ResponseTemplate;
        use wiremock::matchers::body_partial_json;
        use wiremock::matchers::header;
        use wiremock::matchers::method;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "initialize"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .insert_header("mcp-session-id", "sess-1")
                    .set_body_json(json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {},
                            "serverInfo": {"name": "fixture", "version": "1"}
                        }
                    })),
            )
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "initialize"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .insert_header("mcp-session-id", "sess-2")
                    .set_body_json(json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "result": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {"resources": {}},
                            "serverInfo": {"name": "fixture", "version": "2"}
                        }
                    })),
            )
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(
                json!({"method": "notifications/initialized"}),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/list"})))
            .and(header("mcp-session-id", "sess-1"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/list"})))
            .and(header("mcp-session-id", "sess-2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "jsonrpc": "2.0",
                        "id": 4,
                        "result": {
                            "tools": [{
                                "name": "echo",
                                "description": "echo",
                                "inputSchema": {"type": "object"}
                            }]
                        }
                    })),
            )
            .mount(&server)
            .await;

        let client = McpClient::http(server.uri(), BTreeMap::new(), None).unwrap();
        let mut capabilities = client.initialize().await.unwrap();
        let tools = initial_tool_catalog(&client, &mut capabilities)
            .await
            .unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].def.name, "echo");
        assert!(capabilities.resources);
    }

    /// A `tools/list_changed` emitted while the first list is in flight must not
    /// be lost: the queued change means that list may predate it, so startup
    /// re-lists before publishing the catalog (and its read-only hints).
    #[tokio::test]
    async fn startup_catalog_relistens_after_a_notification_that_raced_the_first_list() {
        use serde_json::json;
        use tokio::io::AsyncBufReadExt;
        use tokio::io::AsyncWriteExt;
        use tokio::io::BufReader;

        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let (client_reader, client_writer) = tokio::io::split(client_io);
        let client = McpClient::over(client_reader, client_writer, None);
        let (server_reader, mut server_writer) = tokio::io::split(server_io);
        let mut lines = BufReader::new(server_reader).lines();
        async fn send(
            writer: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
            value: serde_json::Value,
        ) {
            writer
                .write_all(format!("{value}\n").as_bytes())
                .await
                .unwrap();
        }

        let server_task = tokio::spawn(async move {
            let init = lines.next_line().await.unwrap().unwrap();
            let init: serde_json::Value = serde_json::from_str(&init).unwrap();
            send(
                &mut server_writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": init["id"],
                    "result": {
                        "protocolVersion": kloop_mcp::PROTOCOL_VERSION,
                        "capabilities": {"tools": {"listChanged": true}},
                        "serverInfo": {"name": "fixture", "version": "1"}
                    }
                }),
            )
            .await;
            let _ = lines.next_line().await.unwrap().unwrap();

            let first = lines.next_line().await.unwrap().unwrap();
            let first: serde_json::Value = serde_json::from_str(&first).unwrap();
            send(
                &mut server_writer,
                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
            )
            .await;
            send(
                &mut server_writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": first["id"],
                    "result": {"tools": [{"name": "old", "inputSchema": {"type": "object"}}]}
                }),
            )
            .await;

            let second = lines.next_line().await.unwrap().unwrap();
            let second: serde_json::Value = serde_json::from_str(&second).unwrap();
            send(
                &mut server_writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": second["id"],
                    "result": {"tools": [{"name": "new", "inputSchema": {"type": "object"}}]}
                }),
            )
            .await;
        });

        let mut capabilities = client.initialize().await.unwrap();
        // connect_one subscribes here: after initialize, before the first list.
        let mut notifications = Some(client.subscribe_notifications().unwrap());

        let advertised =
            initial_tool_catalog_with_notifications(&client, &mut capabilities, &mut notifications)
                .await
                .unwrap();
        server_task.await.unwrap();
        assert_eq!(advertised.len(), 1);
        assert_eq!(advertised[0].def.name, "new");
    }

    #[cfg(unix)]
    async fn delayed_http_server(delay: std::time::Duration) -> wiremock::MockServer {
        use wiremock::Mock;
        use wiremock::MockServer;
        use wiremock::ResponseTemplate;
        use wiremock::matchers::body_partial_json;
        use wiremock::matchers::method;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "initialize"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(delay)
                    .insert_header("content-type", "application/json")
                    .insert_header("mcp-session-id", "sess-1")
                    .set_body_json(json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {},
                            "serverInfo": {"name": "fixture", "version": "1"}
                        }
                    })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(
                json!({"method": "notifications/initialized"}),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/list"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(delay)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "result": {"tools": []}
                    })),
            )
            .mount(&server)
            .await;
        server
    }

    #[cfg(unix)]
    fn static_bearer_server(name: &str, url: String) -> McpServerConfig {
        McpServerConfig {
            name: name.into(),
            transport: McpTransport::Http {
                url,
                bearer_token: Some("fixture-token".into()),
                http_headers: BTreeMap::new(),
                oauth_client_id: None,
                oauth_scopes: Vec::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        }
    }

    /// Each server's handshake is `initialize` + `tools/list`, both delayed, so
    /// serializing two servers costs four delays. Running them at once costs
    /// two; the ordering assertions pin the deterministic fold-back.
    #[cfg(unix)]
    #[tokio::test]
    async fn servers_connect_concurrently_and_report_in_config_order() {
        use std::time::Duration;
        use std::time::Instant;

        const DELAY: Duration = Duration::from_millis(750);
        let first = delayed_http_server(DELAY).await;
        let second = delayed_http_server(DELAY).await;
        let warnings = std::sync::Mutex::new(Vec::new());
        let warn = |warning: &str| warnings.lock().unwrap().push(warning.to_string());

        let started = Instant::now();
        let connections = connect_servers(
            vec![
                static_bearer_server("alpha", first.uri()),
                static_bearer_server("beta", second.uri()),
            ],
            &warn,
            NoteSink::default(),
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();

        assert!(
            elapsed < DELAY * 3,
            "two {DELAY:?}-delay servers took {elapsed:?}; startup still looks serial"
        );
        assert_eq!(
            connections
                .statuses
                .iter()
                .map(|status| status.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );
        assert_eq!(
            *warnings.lock().unwrap(),
            vec![
                "mcp server 'alpha': connected, 0 tool(s)".to_string(),
                "mcp server 'beta': connected, 0 tool(s)".to_string(),
            ]
        );
        connections.lifecycle.shutdown().await;
    }

    /// Plan first, connect later: the sources a pre-connect `Config` holds
    /// already include the resource helpers, and progress follows completion
    /// order while the folded statuses keep config order.
    #[cfg(unix)]
    #[tokio::test]
    async fn planned_startup_publishes_progress_in_completion_order() {
        use std::time::Duration;

        const FAST: Duration = Duration::from_millis(150);
        const SLOW: Duration = Duration::from_millis(600);
        let slow = delayed_http_server(SLOW).await;
        let fast = delayed_http_server(FAST).await;
        let progress = std::sync::Mutex::new(Vec::new());
        let record = |event: McpStartupProgress<'_>| {
            progress.lock().unwrap().push((
                event.done,
                event.total,
                event.name.to_string(),
                event.connected,
            ));
        };

        let startup = McpStartup::plan(
            vec![
                static_bearer_server("slow", slow.uri()),
                static_bearer_server("fast", fast.uri()),
            ],
            NoteSink::default(),
        )
        .unwrap();
        assert_eq!(startup.server_count(), 2);
        let planned_sources = startup.sources();
        assert_eq!(
            planned_sources.len(),
            3,
            "two server sources plus the shared resource helpers"
        );

        let connections = startup.connect(&|_| {}, Some(&record)).await.unwrap();
        let progress = progress.lock().unwrap().clone();
        assert_eq!(progress.len(), 2);
        assert_eq!((progress[0].0, progress[0].2.as_str()), (1, "fast"));
        assert_eq!((progress[1].0, progress[1].2.as_str()), (2, "slow"));
        assert!(
            progress
                .iter()
                .all(|(_, total, _, connected)| *total == 2 && *connected)
        );
        assert_eq!(
            connections
                .statuses
                .iter()
                .map(|status| status.name.as_str())
                .collect::<Vec<_>>(),
            vec!["slow", "fast"],
            "statuses fold in config order, not completion order"
        );
        connections.lifecycle.shutdown().await;
    }

    #[test]
    fn dynamic_catalog_boundary_is_explicit_without_notifications() {
        let capabilities = McpServerCapabilities {
            tools_list_changed: true,
            ..Default::default()
        };
        assert_eq!(
            dynamic_catalog_message(&capabilities, false),
            Some(DYNAMIC_CATALOG_UNSUPPORTED)
        );
        assert_eq!(dynamic_catalog_message(&capabilities, true), None);
        assert_eq!(
            dynamic_catalog_message(&McpServerCapabilities::default(), false),
            None
        );
    }
}
