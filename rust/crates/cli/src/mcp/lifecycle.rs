//! MCP 就绪回执、健康监控与进程级生命周期所有权。

use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use kloop_core::tools::ToolSource;
use kloop_mcp::McpServerCapabilities;
use kloop_mcp::McpTransportFailure;
use kloop_mcp::McpTransportHealth;
use kloop_mcp::McpTransportState;
use kloop_mcp::oauth::OAuthSession;
use kloop_server::McpServerStatus;
use kloop_server::McpTransportKind;
use sha2::Digest;
use sha2::Sha256;
use tokio_util::sync::CancellationToken;

use super::config::McpServerConfig;
use super::config::McpTransport;
use super::tools::McpToolSource;

/// How long process/session shutdown waits for an in-flight OAuth refresh. The
/// token endpoint has its own 30s deadline; waiting that long at exit would be
/// worse than losing a rotated token, so this is deliberately short.
const REFRESH_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct McpEndpointBinding {
    transport: McpTransportKind,
    digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpLifecycleState {
    Planned,
    Starting,
    Ready,
    Degraded,
    Failed,
    Stale,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpAuthAvailability {
    NotApplicable,
    StaticCredentialConfigured,
    StaticCredentialAvailable,
    StaticCredentialUnavailable,
    Unauthenticated,
    LoginRequired,
    OAuthAvailable,
    ReauthenticationRequired,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct McpCapabilitySummary {
    tools: Option<bool>,
    tools_list_changed: Option<bool>,
    pub(super) resources: Option<bool>,
    resources_list_changed: Option<bool>,
    pub(super) directory_read: Option<bool>,
}

impl From<&McpServerCapabilities> for McpCapabilitySummary {
    fn from(capabilities: &McpServerCapabilities) -> Self {
        Self {
            tools: Some(true),
            tools_list_changed: Some(capabilities.tools_list_changed),
            resources: Some(capabilities.resources),
            resources_list_changed: Some(capabilities.resources_list_changed),
            directory_read: Some(capabilities.directory_read),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpRefreshState {
    Unavailable,
    StartupFixed,
    Idle,
    Refreshing,
    Retrying { attempt: u8 },
    RetryExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpHealthResult {
    Unknown,
    Healthy,
    Degraded,
    Failed,
    Stale,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpFailureKind {
    Startup,
    Authentication,
    TransportClosed,
    TransportRead,
    TransportWrite,
    RequestTimeout,
    RefreshInProgress,
    Refresh,
    Request,
    NotificationClosed,
    Shutdown,
}

impl McpFailureKind {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Startup => "startup handshake or tool discovery failed",
            Self::Authentication => "authentication is unavailable; reauthenticate before retrying",
            Self::TransportClosed => "transport connection closed",
            Self::TransportRead => "transport input failed",
            Self::TransportWrite => "transport output failed",
            Self::RequestTimeout => "the server did not respond before the request deadline",
            Self::RefreshInProgress => {
                "tool catalog refresh is in progress; retry after it settles"
            }
            Self::Refresh => {
                "tool catalog refresh failed; the last-known catalog is retained but stale"
            }
            Self::Request => {
                "an MCP request failed; the last-known catalog is retained but unavailable"
            }
            Self::NotificationClosed => "the transport notification channel closed",
            Self::Shutdown => "the MCP lifecycle owner shut the server down",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct McpReadinessReceipt {
    pub(super) server_identity: String,
    pub(super) endpoint: McpEndpointBinding,
    pub(super) auth: McpAuthAvailability,
    pub(super) capabilities: McpCapabilitySummary,
    pub(super) catalog_generation: u64,
    pub(super) readiness_revision: u64,
    pub(super) lifecycle: McpLifecycleState,
    pub(super) refresh: McpRefreshState,
    pub(super) last_health: McpHealthResult,
    pub(super) failure: Option<McpFailureKind>,
}

impl McpReadinessReceipt {
    pub(super) fn new(server: &McpServerConfig) -> Self {
        Self {
            server_identity: server.name.clone(),
            endpoint: endpoint_binding(server),
            auth: initial_auth_availability(server),
            capabilities: McpCapabilitySummary::default(),
            catalog_generation: 0,
            readiness_revision: 0,
            lifecycle: McpLifecycleState::Planned,
            refresh: McpRefreshState::Unavailable,
            last_health: McpHealthResult::Unknown,
            failure: None,
        }
    }

    pub(super) fn advance(&mut self) {
        self.readiness_revision = self
            .readiness_revision
            .checked_add(1)
            .expect("MCP readiness revision exhausted");
    }

    pub(super) fn is_ready(&self) -> bool {
        self.lifecycle == McpLifecycleState::Ready
    }
}

pub(super) fn endpoint_binding(server: &McpServerConfig) -> McpEndpointBinding {
    let mut digest = Sha256::new();
    let transport = server.transport.kind();
    match &server.transport {
        McpTransport::Stdio { command, env } => {
            digest.update(b"stdio\0");
            // Arguments may carry credentials. The executable identity and env
            // names bind the endpoint without creating a secret-derived oracle.
            if let Some(program) = command.first() {
                digest.update(program.len().to_be_bytes());
                digest.update(program.as_bytes());
            }
            for name in env.keys() {
                digest.update(name.len().to_be_bytes());
                digest.update(name.as_bytes());
            }
        }
        McpTransport::Http { url, .. } => {
            digest.update(b"http\0");
            if let Ok(parsed) = url::Url::parse(url) {
                digest.update(parsed.scheme().as_bytes());
                if let Some(host) = parsed.host_str() {
                    digest.update(host.as_bytes());
                }
                if let Some(port) = parsed.port_or_known_default() {
                    digest.update(port.to_be_bytes());
                }
                digest.update(b"http-origin\0");
            } else {
                digest.update(b"invalid-url");
            }
        }
    }
    McpEndpointBinding {
        transport,
        digest: digest.finalize().into(),
    }
}

fn initial_auth_availability(server: &McpServerConfig) -> McpAuthAvailability {
    match &server.transport {
        McpTransport::Stdio { .. } => McpAuthAvailability::NotApplicable,
        McpTransport::Http {
            bearer_token: Some(_),
            ..
        } => McpAuthAvailability::StaticCredentialConfigured,
        McpTransport::Http {
            bearer_token: None, ..
        } => McpAuthAvailability::Unauthenticated,
    }
}

struct McpLifecycleInner {
    cancel: CancellationToken,
    sources: Mutex<Vec<Arc<McpToolSource>>>,
    oauth_sessions: Mutex<Vec<Arc<OAuthSession>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Drop for McpLifecycleInner {
    fn drop(&mut self) {
        self.cancel.cancel();
        for task in self.tasks.get_mut().unwrap().drain(..) {
            task.abort();
        }
        for source in self.sources.get_mut().unwrap() {
            source.abort_client();
        }
    }
}

/// Process-level owner for every MCP monitor, refresh worker and transport.
/// Frontends call `shutdown`; Drop is only the synchronous error-path fallback.
#[derive(Clone)]
pub struct McpLifecycleOwner {
    inner: Arc<McpLifecycleInner>,
}

impl Default for McpLifecycleOwner {
    fn default() -> Self {
        Self {
            inner: Arc::new(McpLifecycleInner {
                cancel: CancellationToken::new(),
                sources: Mutex::new(Vec::new()),
                oauth_sessions: Mutex::new(Vec::new()),
                tasks: Mutex::new(Vec::new()),
            }),
        }
    }
}

impl McpLifecycleOwner {
    pub(super) fn register_source(&self, source: Arc<McpToolSource>) {
        self.inner.sources.lock().unwrap().push(source);
    }

    /// Register an OAuth session so shutdown can wait for a refresh that is
    /// already contacting the token endpoint.
    pub(super) fn register_oauth_session(&self, session: Arc<OAuthSession>) {
        self.inner.oauth_sessions.lock().unwrap().push(session);
    }

    pub(super) fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        self.inner.tasks.lock().unwrap().push(tokio::spawn(future));
    }

    pub(super) fn cancel_token(&self) -> CancellationToken {
        self.inner.cancel.clone()
    }

    pub async fn shutdown(&self) {
        self.shutdown_with_refresh_timeout(REFRESH_SHUTDOWN_TIMEOUT)
            .await;
    }

    async fn shutdown_with_refresh_timeout(&self, refresh_timeout: Duration) {
        // 关闭 transport 可能等待 stdio 子进程，先禁止所有会话发起刷新。
        let sessions = self.inner.oauth_sessions.lock().unwrap().clone();
        for session in &sessions {
            session.begin_shutdown();
        }
        self.inner.cancel.cancel();
        let sources = self.inner.sources.lock().unwrap().clone();
        for source in &sources {
            source.close(McpFailureKind::Shutdown);
        }
        for source in &sources {
            source.shutdown_client().await;
        }
        let deadline = tokio::time::Instant::now() + refresh_timeout;
        for session in sessions {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            session.wait_for_refreshes(remaining).await;
        }
        let tasks = std::mem::take(&mut *self.inner.tasks.lock().unwrap());
        for mut task in tasks {
            if tokio::time::timeout(Duration::from_secs(1), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

/// Runtime tool sources plus the immutable startup-discovery snapshot exposed
/// by the native protocol. Failed configured servers stay visible in statuses
/// and retain an unavailable ToolSource route.
pub struct McpConnections {
    pub sources: Vec<Arc<dyn ToolSource>>,
    pub statuses: Vec<McpServerStatus>,
    pub lifecycle: McpLifecycleOwner,
}

pub(super) fn failure_kind(failure: McpTransportFailure) -> McpFailureKind {
    match failure {
        McpTransportFailure::RequestTimeout => McpFailureKind::RequestTimeout,
        McpTransportFailure::WriteFailed => McpFailureKind::TransportWrite,
        McpTransportFailure::ConnectionEof => McpFailureKind::TransportClosed,
        McpTransportFailure::ReadFailed | McpTransportFailure::MessageTooLarge => {
            McpFailureKind::TransportRead
        }
        McpTransportFailure::ExplicitShutdown => McpFailureKind::Shutdown,
    }
}

pub(super) fn spawn_health_monitor(
    lifecycle: &McpLifecycleOwner,
    source: Arc<McpToolSource>,
    mut health: tokio::sync::watch::Receiver<McpTransportHealth>,
    source_closed: CancellationToken,
) {
    let cancel = lifecycle.cancel_token();
    lifecycle.spawn(async move {
        let mut seen = McpTransportHealth {
            state: McpTransportState::Healthy,
            catalog_revision: 0,
            authentication_revision: 0,
        };
        loop {
            let current = *health.borrow_and_update();
            if current.catalog_revision > seen.catalog_revision {
                source.refresh_with_retry().await;
            }
            if current.authentication_revision > seen.authentication_revision {
                source.authentication_refreshed().await;
            }
            source.transport_health(current.state).await;
            seen = current;
            if matches!(current.state, McpTransportState::Closed(_)) {
                source_closed.cancel();
                source.shutdown_client().await;
                break;
            }

            let changed = tokio::select! {
                _ = cancel.cancelled() => break,
                changed = health.changed() => changed,
            };
            if changed.is_err() {
                source.notification_closed().await;
                source_closed.cancel();
                source.shutdown_client().await;
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;

    use kloop_core::tools::SourceDefinitionState;
    use serde_json::json;

    use super::super::testutil::resource_pair;

    #[test]
    fn readiness_receipt_is_typed_monotonic_and_secret_free() {
        let server = McpServerConfig {
            name: "secure".into(),
            transport: McpTransport::Http {
                url: "https://user:URL_SECRET@example.com/mcp?token=QUERY_SECRET".into(),
                bearer_token: None,
                http_headers: BTreeMap::from([(
                    "Authorization".into(),
                    "Bearer HEADER_SECRET".into(),
                )]),
                oauth_client_id: None,
                oauth_scopes: Vec::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let source = McpToolSource::planned(&server);
        let planned = source.receipt();
        assert_eq!(planned.lifecycle, McpLifecycleState::Planned);
        assert_eq!(planned.readiness_revision, 0);
        assert_eq!(planned.endpoint.transport, McpTransportKind::Http);
        let rendered = format!("{planned:?}");
        for secret in ["URL_SECRET", "QUERY_SECRET", "HEADER_SECRET"] {
            assert!(
                !rendered.contains(secret),
                "receipt leaked {secret}: {rendered}"
            );
        }
        let mut other = server.clone();
        if let McpTransport::Http {
            url, http_headers, ..
        } = &mut other.transport
        {
            *url = "https://other:DIFFERENT_SECRET@example.com/mcp/OTHER_PATH_SECRET?token=OTHER"
                .into();
            *http_headers =
                BTreeMap::from([("Authorization".into(), "Bearer OTHER_HEADER_SECRET".into())]);
        }
        assert_eq!(
            endpoint_binding(&server),
            endpoint_binding(&other),
            "URL credentials/query/path and header values must not affect the binding digest"
        );
        let stdio_a = McpServerConfig {
            name: "stdio".into(),
            transport: McpTransport::Stdio {
                command: vec!["runner".into(), "--token=SECRET_A".into()],
                env: BTreeMap::from([("TOKEN".into(), "SECRET_A".into())]),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let mut stdio_b = stdio_a.clone();
        if let McpTransport::Stdio { command, env } = &mut stdio_b.transport {
            command[1] = "--token=SECRET_B".into();
            env.insert("TOKEN".into(), "SECRET_B".into());
        }
        assert_eq!(endpoint_binding(&stdio_a), endpoint_binding(&stdio_b));

        source.starting();
        let starting = source.receipt();
        assert_eq!(starting.lifecycle, McpLifecycleState::Starting);
        assert_eq!(starting.readiness_revision, 1);
        source.startup_failed(
            Some(McpAuthAvailability::LoginRequired),
            McpFailureKind::Startup,
        );
        let failed = source.receipt();
        assert_eq!(failed.lifecycle, McpLifecycleState::Failed);
        assert_eq!(failed.auth, McpAuthAvailability::LoginRequired);
        assert_eq!(failed.failure, Some(McpFailureKind::Startup));
        assert_eq!(failed.readiness_revision, 2);
        match source.definition_state("secure__unknown") {
            SourceDefinitionState::UnavailableByPrefix { reason } => {
                assert!(reason.contains("unavailable, not missing"), "{reason}");
                assert!(!reason.contains("URL_SECRET"), "{reason}");
            }
            state => panic!("unexpected route state: {state:?}"),
        }
        match source.definition_state("SECURE__UNKNOWN") {
            SourceDefinitionState::UnavailableByPrefix { .. } => {}
            state => panic!("case-insensitive unavailable route was {state:?}"),
        }
    }

    #[tokio::test]
    async fn health_monitor_processes_initial_closed_snapshot() {
        let (resource_server, _wire) = resource_pair("initial-closed");
        let source = resource_server.source;
        let client = source.state.read().unwrap().client.clone().unwrap();
        let lifecycle = McpLifecycleOwner::default();
        lifecycle.register_source(source.clone());
        let (_health_tx, health_rx) = tokio::sync::watch::channel(McpTransportHealth {
            state: McpTransportState::Closed(McpTransportFailure::ConnectionEof),
            catalog_revision: 0,
            authentication_revision: 0,
        });
        spawn_health_monitor(
            &lifecycle,
            source.clone(),
            health_rx,
            CancellationToken::new(),
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            while source.receipt().lifecycle != McpLifecycleState::Closed {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            source.receipt().failure,
            Some(McpFailureKind::TransportClosed)
        );
        assert!(client.call_tool("echo", &json!({})).await.is_err());
        lifecycle.shutdown().await;
    }

    #[tokio::test]
    async fn lifecycle_owner_explicit_shutdown_closes_routes() {
        let (resource_server, _wire) = resource_pair("shutdown");
        let source = resource_server.source;
        let lifecycle = McpLifecycleOwner::default();
        lifecycle.register_source(source.clone());
        assert_eq!(source.receipt().lifecycle, McpLifecycleState::Ready);

        lifecycle.shutdown().await;

        let closed = source.receipt();
        assert_eq!(closed.lifecycle, McpLifecycleState::Closed);
        assert_eq!(closed.last_health, McpHealthResult::Closed);
        assert_eq!(closed.failure, Some(McpFailureKind::Shutdown));
        match source.definition_state("shutdown__echo") {
            SourceDefinitionState::UnavailableByPrefix { reason } => {
                assert!(reason.contains("shut the server down"), "{reason}");
            }
            state => panic!("shutdown route was exposed as {state:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_gates_oauth_before_closing_routes() {
        use kloop_mcp::oauth::OAuthToken;

        let (resource_server, _wire) = resource_pair("shutdown-oauth-order");
        let source = resource_server.source;
        let lifecycle = McpLifecycleOwner::default();
        lifecycle.register_source(source.clone());
        let session = Arc::new(OAuthSession::new(
            kloop_mcp::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: "http://127.0.0.1:1/token".into(),
                client_id: "client".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "expired".into(),
                    refresh_token: None,
                    expires_at: Some(0),
                    scope: None,
                },
                resource: "https://example.com/mcp".into(),
            },
            None,
            Box::new(|_| {}),
        ));
        lifecycle.register_oauth_session(session.clone());

        // 让 shutdown 卡在关闭路由的写锁上，直到检查完 OAuth 门禁。
        let (held_tx, held_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let held_route = tokio::task::spawn_blocking(move || {
            let _state = source.state.read().unwrap();
            held_tx.send(()).unwrap();
            let _ = release_rx.blocking_recv();
        });
        held_rx.await.unwrap();

        let cancelled = lifecycle.cancel_token();
        let shutdown = tokio::spawn(async move { lifecycle.shutdown().await });
        tokio::time::timeout(Duration::from_secs(5), cancelled.cancelled())
            .await
            .expect("关停应在关闭路由前发出取消信号");
        let outcome = session.bearer().await.unwrap_err();
        release_tx.send(()).unwrap();
        held_route.await.unwrap();
        shutdown.await.unwrap();

        assert_eq!(
            outcome.to_string(),
            "OAuth session is shutting down; skipped token refresh"
        );
    }

    /// Shutdown must wait for a refresh that already reached the token
    /// endpoint: the provider may have rotated the refresh token, so exiting
    /// before the write loses the only usable credential.
    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_waits_for_an_in_flight_oauth_refresh() {
        use std::os::unix::fs::PermissionsExt as _;

        use kloop_mcp::oauth::OAuthSession;
        use sha2::Digest as _;
        use tokio::io::AsyncReadExt as _;
        use tokio::io::AsyncWriteExt as _;

        use crate::mcp_auth::CredentialStore;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 8192];
            let _ = stream.read(&mut request).await;
            let _ = started_tx.send(());
            let _ = release_rx.await;
            let body = r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":3600}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });

        let dir =
            std::env::temp_dir().join(format!("kloop-lifecycle-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let url = "https://mcp.example.com/mcp";
        let digest = Sha256::digest(url.as_bytes());
        let key = format!("gh|{}", kloop_protocol::hex_lower(&digest[..8]));
        let path = dir.join("mcp-oauth.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"version":1,"credentials":{{"{key}":{{"client_id":"c","token_endpoint":"{endpoint}","resource":"{url}","credential_id":"cred-1","access_token":"at-old","refresh_token":"rt-old","expires_at":0}}}}}}"#,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let store = Arc::new(CredentialStore::new(path.clone()));
        let session = store.session_for("gh", url).unwrap().unwrap();
        let lifecycle = McpLifecycleOwner::default();
        lifecycle.register_oauth_session(Arc::clone(&session));
        let mut caller = tokio::spawn({
            let session: Arc<OAuthSession> = session;
            async move { session.bearer().await }
        });
        tokio::select! {
            result = started_rx => result.expect("held token endpoint exited before receiving a request"),
            outcome = &mut caller => panic!("caller finished before reaching token endpoint: {outcome:?}"),
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("timed out waiting for token endpoint request"),
        }

        let shutdown = tokio::spawn({
            let lifecycle = lifecycle.clone();
            async move { lifecycle.shutdown().await }
        });
        // Release only after `shutdown` has started awaiting the refresh task.
        tokio::task::yield_now().await;
        assert!(!shutdown.is_finished());
        release_tx.send(()).unwrap();
        shutdown.await.unwrap();

        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(
            stored.contains("\"at-new\""),
            "shutdown returned before the rotated token was written: {stored}"
        );
        assert_eq!(caller.await.unwrap().unwrap(), "at-new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every registered OAuth session must be gated before the shared shutdown
    /// wait begins: if an earlier session consumes the whole wait budget, a
    /// later session's queued refresh still must not fire a new POST after its
    /// lock releases.
    #[tokio::test]
    async fn shutdown_gates_later_oauth_sessions_when_earlier_session_exhausts_budget() {
        use kloop_mcp::oauth::OAuthCredential;
        use kloop_mcp::oauth::OAuthSession;
        use kloop_mcp::oauth::OAuthToken;
        use kloop_mcp::oauth::RefreshLock;
        use kloop_mcp::oauth::StoreResult;
        use kloop_mcp::oauth::TokenStore;
        use tokio::io::AsyncReadExt as _;
        use wiremock::Mock;
        use wiremock::MockServer;
        use wiremock::ResponseTemplate;
        use wiremock::matchers::method;
        use wiremock::matchers::path;

        // Session A: its refresh reaches the token endpoint and stalls, so it
        // spends the entire shutdown refresh budget.
        let listener_a = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint_a = format!("http://{}/token", listener_a.local_addr().unwrap());
        let (started_a_tx, started_a_rx) = tokio::sync::oneshot::channel();
        let (_hold_a_tx, hold_a_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut stream, _) = listener_a.accept().await.unwrap();
            let mut request = [0u8; 8192];
            let _ = stream.read(&mut request).await;
            let _ = started_a_tx.send(());
            let _ = hold_a_rx.await;
        });
        let session_a = Arc::new(OAuthSession::new(
            kloop_mcp::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint_a,
                client_id: "client-a".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-a-old".into(),
                    refresh_token: Some("rt-a-old".into()),
                    expires_at: Some(0),
                    scope: None,
                },
                resource: "https://a.example.com/mcp".into(),
            },
            None,
            Box::new(|_| {}),
        ));

        // Session B: queued behind a cross-process lock until after shutdown
        // returns; its token endpoint must never receive a POST.
        struct GateStore {
            credential: OAuthCredential,
            queued: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
            release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        struct GateLock(OAuthCredential);
        impl RefreshLock for GateLock {
            fn load(&self) -> anyhow::Result<Option<OAuthCredential>> {
                Ok(Some(self.0.clone()))
            }
            fn store(
                &self,
                _expected: &OAuthCredential,
                _new: &OAuthCredential,
            ) -> anyhow::Result<StoreResult> {
                Ok(StoreResult::Stored)
            }
        }
        impl TokenStore for GateStore {
            fn lock_for_refresh(&self) -> anyhow::Result<Box<dyn RefreshLock>> {
                if let Some(tx) = self.queued.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release.lock().unwrap().take() {
                    let _ = rx.recv();
                }
                Ok(Box::new(GateLock(self.credential.clone())))
            }
        }

        let server_b = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server_b)
            .await;
        let endpoint_b = format!("{}/token", server_b.uri());
        let token_b = OAuthToken {
            access_token: "at-b-old".into(),
            refresh_token: Some("rt-b-old".into()),
            expires_at: Some(0),
            scope: None,
        };
        let (queued_b_tx, queued_b_rx) = tokio::sync::oneshot::channel();
        let (release_b_tx, release_b_rx) = std::sync::mpsc::channel();
        let store_b = Arc::new(GateStore {
            credential: OAuthCredential {
                resource: "https://b.example.com/mcp".into(),
                client_auth: Default::default(),
                credential_id: "cred-test".into(),
                token_endpoint: endpoint_b.clone(),
                client_id: "client-b".into(),
                token: token_b.clone(),
            },
            queued: Mutex::new(Some(queued_b_tx)),
            release: Mutex::new(Some(release_b_rx)),
        });
        let session_b = Arc::new(OAuthSession::new(
            kloop_mcp::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint_b,
                client_id: "client-b".into(),
                client_auth: Default::default(),
                token: token_b,
                resource: "https://b.example.com/mcp".into(),
            },
            Some(store_b),
            Box::new(|_| {}),
        ));

        let lifecycle = McpLifecycleOwner::default();
        lifecycle.register_oauth_session(Arc::clone(&session_a));
        lifecycle.register_oauth_session(Arc::clone(&session_b));

        let mut caller_a = tokio::spawn({
            let session_a = Arc::clone(&session_a);
            async move { session_a.bearer().await }
        });
        tokio::select! {
            result = started_a_rx => result.expect("endpoint A exited early"),
            outcome = &mut caller_a => panic!("caller A finished early: {outcome:?}"),
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("timed out waiting for endpoint A"),
        }
        let caller_b = tokio::spawn({
            let session_b = Arc::clone(&session_b);
            async move { session_b.bearer().await }
        });
        tokio::time::timeout(Duration::from_secs(5), queued_b_rx)
            .await
            .expect("session B did not queue on its refresh lock")
            .unwrap();

        // Session A exhausts the short shutdown budget, so the loop breaks
        // before calling wait_for_refreshes on session B.
        lifecycle
            .shutdown_with_refresh_timeout(Duration::from_millis(100))
            .await;

        // Now release session B's lock: because `begin_shutdown` gated every
        // session up front, B must abort without posting to its token endpoint.
        release_b_tx.send(()).unwrap();
        assert!(caller_b.await.unwrap().is_err());
        server_b.verify().await;
    }
}
