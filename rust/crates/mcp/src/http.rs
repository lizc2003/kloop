//! Streamable HTTP transport (MCP spec 2025-03-26 "Streamable HTTP", plus the
//! 2025-06-18 `MCP-Protocol-Version` header). One POST per JSON-RPC request to
//! a single endpoint; the server replies either as `application/json` (a single
//! message) or `text/event-stream` (a short-lived SSE stream that eventually
//! carries our response). Sessions ride the `Mcp-Session-Id` header: the server
//! assigns one on `initialize`, the client echoes it thereafter, and a `404`
//! for a session-bearing request means the session expired → re-handshake once.
//! Some servers answer `400` instead; that counts only when the body mentions
//! the session, since a 400 is otherwise an ordinary rejection.
//!
//! Servers of the 2026-07-28 revision have none of that: no session, a set of
//! headers derived from each body ([`modern_headers`]), and dropping the
//! response is the cancellation.
//!
//! Transport details (POST/Accept, session header, SSE framing) follow the
//! official spec; the two reference implementations are only cross-checks
//! (plan 10's lesson: a reference's framing can be wrong).

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use futures::StreamExt;
use reqwest::header::ACCEPT;
use reqwest::header::AUTHORIZATION;
use reqwest::header::CONTENT_TYPE;
use reqwest::header::HeaderMap;
use reqwest::header::HeaderName;
use reqwest::header::HeaderValue;
use serde_json::Value;
use serde_json::json;

use crate::McpAuthenticationError;
use crate::McpCatalogOutdated;
use crate::McpHttpStatusError;
use crate::McpRpcError;
use crate::McpSessionReinitialized;
use crate::Transport;
use crate::WireMessage;
use crate::error_body::read_error_body;
use crate::oauth::OAuthSession;
use crate::oauth::RefreshOutcome;
use crate::sse::SseParser;

/// codex's schedule: back off 250ms, then 1s, then one final attempt (3
/// tries total). Only reruns that cannot have executed the operation, and
/// transient network errors for idempotent methods, retry.
const DEFAULT_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(250), Duration::from_secs(1)];

/// `notifications/initialized` and re-handshake POSTs are quick; reuse the
/// handshake budget for them.
const NOTIFY_TIMEOUT: Duration = crate::HANDSHAKE_TIMEOUT;

/// A cancellation notice outlives the caller's request, so it gets its own
/// bound and is never retried.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_REASON_CANCELLED: &str = "request cancelled by the client";
const CANCEL_REASON_TIMEOUT: &str = "request timed out";

/// Bound connection setup even though each request already has a whole-request
/// deadline: a dead host fails fast instead of consuming that budget.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a failed attempt may be replayed. `tools/call` is not idempotent,
/// so it only replays when the server cannot have acted on the request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Replay {
    Idempotent,
    OnlyUnprocessed,
}

impl Replay {
    /// `tools/call` may create issues or send messages: a gateway 5xx or a
    /// broken reply must go to the model instead of being replayed.
    fn of(method: &str) -> Self {
        if method == "tools/call" {
            Replay::OnlyUnprocessed
        } else {
            Replay::Idempotent
        }
    }
}

/// One message to POST and which protocol frames it.
#[derive(Clone, Copy)]
struct Outgoing<'a> {
    body: &'a Value,
    /// The complete protocol headers of a handshake-free request. `None` means
    /// the connection's session and negotiated version apply.
    modern: Option<&'a HeaderMap>,
}

impl<'a> Outgoing<'a> {
    fn session(body: &'a Value) -> Self {
        Self { body, modern: None }
    }
}

/// The headers that repeat a handshake-free request's body. They are read from
/// that body, so the two cannot disagree.
pub(crate) fn modern_headers(
    method: &str,
    params: &Value,
    param_headers: &[(String, String)],
) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    let mut insert = |name: &str, value: &str| -> Result<()> {
        headers.insert(
            HeaderName::from_bytes(name.as_bytes())
                .with_context(|| format!("invalid mcp header name {name:?}"))?,
            HeaderValue::from_str(value)
                .with_context(|| format!("invalid value for mcp header {name:?}"))?,
        );
        Ok(())
    };
    insert("MCP-Protocol-Version", crate::modern::PROTOCOL_VERSION)?;
    insert("Mcp-Method", method)?;
    let name = match method {
        "tools/call" => params["name"].as_str(),
        "resources/read" => params["uri"].as_str(),
        _ => None,
    };
    if let Some(name) = name {
        insert("Mcp-Name", &crate::modern::encode_header_value(name))?;
    }
    for (name, value) in param_headers {
        insert(name, value)?;
    }
    Ok(headers)
}

pub(crate) struct HttpTransport {
    client: reqwest::Client,
    url: String,
    /// Caller-supplied extras (Authorization, custom headers), sent on every
    /// request. Content-Type/Accept/session/version are added per request.
    base_headers: HeaderMap,
    next_id: AtomicU64,
    /// Server-assigned session id (from the `initialize` response header),
    /// echoed on every subsequent request. `None` until assigned / after a
    /// session expires.
    session_id: Mutex<Option<String>>,
    /// Version negotiated in the `initialize` result body, echoed via
    /// `MCP-Protocol-Version` on later requests (spec 2025-06-18).
    protocol_version: Mutex<Option<String>>,
    /// The last `initialize` params, replayed to recover an expired session.
    init_params: Mutex<Option<Value>>,
    /// Capabilities returned by the most recent recovery initialize, shared with
    /// concurrent callers that observe the already-replaced session.
    reinit_capabilities: Mutex<Option<crate::McpServerCapabilities>>,
    /// Blocks request publication while a recovered session is being installed.
    session_gate: tokio::sync::RwLock<()>,
    /// Serializes session recovery so a burst of concurrent expiries re-handshakes
    /// once, not once per caller.
    reinit_lock: tokio::sync::Mutex<()>,
    /// OAuth (plan 34b): when set, the bearer is injected (and refreshed) per
    /// request from here instead of being a fixed `base_headers` entry. Absent
    /// for no-auth and static-bearer servers.
    oauth: Option<Arc<OAuthSession>>,
    /// Bounded lifecycle events (session reinitialize and OAuth refresh) for the
    /// adapter readiness owner. No URL, token, header or response body enters it.
    health: tokio::sync::watch::Sender<crate::McpTransportHealth>,
    health_publish_lock: Mutex<()>,
    session_revision: AtomicU64,
    authentication_revision: AtomicU64,
    revalidation_required: AtomicBool,
    catalog_revalidation_allowed: AtomicBool,
    retry_delays: Vec<Duration>,
}

impl HttpTransport {
    pub(crate) fn new(
        url: String,
        headers: BTreeMap<String, String>,
        oauth: Option<Arc<OAuthSession>>,
    ) -> Result<Self> {
        Self::with_retry(url, headers, oauth, DEFAULT_RETRY_DELAYS.to_vec())
    }

    fn with_retry(
        url: String,
        headers: BTreeMap<String, String>,
        oauth: Option<Arc<OAuthSession>>,
        retry_delays: Vec<Duration>,
    ) -> Result<Self> {
        let mut base_headers = HeaderMap::new();
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .with_context(|| format!("invalid mcp http header name '{name}'"))?;
            let value = HeaderValue::from_str(&value)
                .with_context(|| format!("invalid value for mcp http header '{name}'"))?;
            base_headers.insert(name, value);
        }
        let (health, _) = tokio::sync::watch::channel(crate::McpTransportHealth::healthy());
        Ok(HttpTransport {
            client: reqwest::Client::builder()
                .connect_timeout(HTTP_CONNECT_TIMEOUT)
                .build()
                .context("building the mcp http client")?,
            url,
            base_headers,
            next_id: AtomicU64::new(1),
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            init_params: Mutex::new(None),
            reinit_capabilities: Mutex::new(None),
            session_gate: tokio::sync::RwLock::new(()),
            reinit_lock: tokio::sync::Mutex::new(()),
            oauth,
            health,
            health_publish_lock: Mutex::new(()),
            session_revision: AtomicU64::new(0),
            authentication_revision: AtomicU64::new(0),
            revalidation_required: AtomicBool::new(false),
            catalog_revalidation_allowed: AtomicBool::new(false),
            retry_delays,
        })
    }

    fn advance_revision(revision: &AtomicU64, label: &str) -> u64 {
        revision
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(1)
            })
            .unwrap_or_else(|_| panic!("MCP HTTP {label} revision exhausted"))
            + 1
    }

    fn publish_catalog_outdated(&self) {
        let _publication = self.health_publish_lock.lock().unwrap();
        let catalog_revision = Self::advance_revision(&self.session_revision, "session");
        let current = *self.health.borrow();
        self.health.send_replace(crate::McpTransportHealth {
            catalog_revision,
            ..current
        });
    }

    fn mark_session_revalidation_required(&self) {
        self.revalidation_required.store(true, Ordering::Release);
        self.publish_catalog_outdated();
    }

    fn clear_recovered_session(&self) {
        *self.session_id.lock().unwrap() = None;
        *self.reinit_capabilities.lock().unwrap() = None;
        self.catalog_revalidation_allowed
            .store(false, Ordering::Release);
    }

    fn revalidation_error(&self, method: &str) -> Option<anyhow::Error> {
        if !self.revalidation_required.load(Ordering::Acquire) {
            return None;
        }
        if method == "tools/list" && self.catalog_revalidation_allowed.load(Ordering::Acquire) {
            return None;
        }
        match self.reinit_capabilities.lock().unwrap().clone() {
            Some(capabilities) => {
                Some(anyhow::Error::new(McpSessionReinitialized { capabilities }))
            }
            None => Some(anyhow!(
                "MCP session recovery did not complete; restart the server before retrying"
            )),
        }
    }

    fn publish_authentication_refreshed(&self) {
        let _publication = self.health_publish_lock.lock().unwrap();
        let authentication_revision =
            Self::advance_revision(&self.authentication_revision, "authentication");
        let current = *self.health.borrow();
        self.health.send_replace(crate::McpTransportHealth {
            authentication_revision,
            ..current
        });
    }

    /// POST one JSON-RPC message. `expect_id` is the request id whose response
    /// we await (`None` for a notification — the server 202s with no body). On
    /// an expired session the caller re-handshakes; retryable failures back
    /// off per the schedule under `replay`'s rules; the rest are terminal.
    async fn post_with_retry(
        &self,
        message: Outgoing<'_>,
        expect_id: Option<u64>,
        timeout: Duration,
        replay: Replay,
        cancel: Option<&CancelState>,
    ) -> std::result::Result<Option<WireMessage>, PostError> {
        let mut attempt = 0;
        loop {
            let error = match self.post_once(message, expect_id, timeout, cancel).await {
                Ok(v) => return Ok(v),
                Err(Attempt::SessionExpired) => return Err(PostError::SessionExpired),
                Err(Attempt::Unauthorized(bearer)) => {
                    return Err(PostError::Unauthorized(bearer));
                }
                Err(Attempt::Timeout(e)) => return Err(PostError::Timeout(e)),
                Err(Attempt::Fatal(e)) => return Err(PostError::Other(e)),
                Err(Attempt::NotProcessed(e)) => e,
                Err(Attempt::MaybeProcessed(e)) => {
                    if replay == Replay::OnlyUnprocessed {
                        return Err(PostError::Other(e));
                    }
                    e
                }
            };
            let Some(delay) = self.retry_delays.get(attempt).copied() else {
                return Err(PostError::Other(error));
            };
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }

    async fn post_once(
        &self,
        message: Outgoing<'_>,
        expect_id: Option<u64>,
        timeout: Duration,
        cancel: Option<&CancelState>,
    ) -> std::result::Result<Option<WireMessage>, Attempt> {
        match tokio::time::timeout(timeout, self.post_inner(message, expect_id, cancel)).await {
            Ok(result) => {
                // Any outcome other than the deadline below ended this attempt:
                // nothing stays in flight while we retry or refresh a token.
                if let Some(cancel) = cancel {
                    cancel.disarm();
                }
                result
            }
            Err(_) => Err(Attempt::Timeout(anyhow!(
                "mcp http: no response within {timeout:?}"
            ))),
        }
    }

    async fn post_inner(
        &self,
        message: Outgoing<'_>,
        expect_id: Option<u64>,
        cancel: Option<&CancelState>,
    ) -> std::result::Result<Option<WireMessage>, Attempt> {
        let mut req = self
            .client
            .post(&self.url)
            .headers(self.base_headers.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .json(message.body);
        // OAuth bearer, refreshed proactively if near expiry. Remembered with
        // the login identity so a 401 can refresh exactly the token that failed
        // (the herd-dedup key), and a cancellation can stay within that login.
        let used_bearer = match &self.oauth {
            Some(oauth) => {
                let (bearer, credential_id) =
                    oauth.request_bearer().await.map_err(Attempt::Fatal)?;
                req = req.header(AUTHORIZATION, format!("Bearer {bearer}"));
                Some((bearer, credential_id))
            }
            None => None,
        };
        let mut had_session = false;
        match message.modern {
            // Replaces a configured header of the same name: the server
            // compares these with the body.
            Some(headers) => req = req.headers(headers.clone()),
            None => {
                if let Some(sid) = self.session_id.lock().unwrap().as_deref() {
                    req = req.header("Mcp-Session-Id", sid);
                    had_session = true;
                }
                if let Some(ver) = self.protocol_version.lock().unwrap().clone() {
                    req = req.header("MCP-Protocol-Version", ver);
                }
            }
        }

        // From here to the reply there may be work on the server, so an
        // abandoned caller posts a cancellation. Everything before this point
        // (token acquisition, header assembly) has nothing to cancel.
        if let Some(cancel) = cancel {
            cancel.arm(
                used_bearer
                    .as_ref()
                    .map(|(bearer, credential_id)| AttemptCredential {
                        bearer: bearer.clone(),
                        credential_id: credential_id.clone(),
                    }),
            );
        }
        let resp = req.send().await.map_err(|e| {
            // A connection that never opened cannot have been processed;
            // anything later (reset while reading headers) may have been.
            let message = anyhow!("mcp http request failed: {e}");
            if e.is_connect() {
                Attempt::NotProcessed(message)
            } else {
                Attempt::MaybeProcessed(message)
            }
        })?;

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.lock().unwrap() = Some(sid.to_string());
        }

        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            // Most non-success statuses are a definite rejection, but a 408
            // and a 5xx (except an explicit 503) can come from an upstream that
            // is still running, so keep the cancellation armed until the body
            // is read (a stalled 504 body must still be able to cancel).
            let may_be_in_flight = code == 408 || ((500..600).contains(&code) && code != 503);
            if !may_be_in_flight && let Some(cancel) = cancel {
                cancel.disarm();
            }
            if code == 404 && had_session {
                return Err(Attempt::SessionExpired);
            }
            // With OAuth, a 401 means the token was rejected — refresh it once
            // and replay (handled in `request`). Without OAuth it's terminal.
            if code == 401
                && let Some((bearer, _)) = used_bearer
            {
                return Err(Attempt::Unauthorized(bearer));
            }
            if code == 401 {
                return Err(Attempt::Fatal(anyhow::Error::new(McpAuthenticationError)));
            }
            // `HeaderValue::to_str` rejects non-ASCII bytes that `HeaderValue::from_str`
            // accepts (obs-text), so decode the raw bytes the same lossy way as
            // the body; otherwise that credential would never be redacted.
            let secret_values: Vec<String> = self
                .base_headers
                .values()
                .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
                .collect();
            let mut secrets: Vec<&str> = secret_values.iter().map(String::as_str).collect();
            if let Some((bearer, _)) = &used_bearer {
                secrets.push(bearer);
            }
            let body = read_error_body(resp).await.map_err(Attempt::Fatal)?;
            if code == 400 && had_session && body.mentions_session() {
                return Err(Attempt::SessionExpired);
            }
            // A handshake-free server puts a method's own JSON-RPC error under
            // these two statuses; it is an answer, not a broken connection.
            if message.modern.is_some()
                && matches!(code, 400 | 404)
                && let Some(error) = body.rpc_error(&secrets)
            {
                return Err(Attempt::Fatal(anyhow::Error::new(error)));
            }
            let detail = body.detail_suffix(&secrets);
            let msg = anyhow::Error::new(McpHttpStatusError {
                status: code,
                message: format!("mcp http {status}{detail}"),
            });
            // 429/503 are explicit backpressure ("not processed"). Other
            // server errors may have run the operation, so only idempotent
            // methods replay them; 4xx is terminal.
            if code == 429 || code == 503 {
                return Err(Attempt::NotProcessed(msg));
            }
            if code == 408 || (500..600).contains(&code) {
                return Err(Attempt::MaybeProcessed(msg));
            }
            return Err(Attempt::Fatal(msg));
        }

        // A notification (no id awaited): a 202 with no body is the success.
        let Some(want) = expect_id else {
            return Ok(None);
        };

        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let (message, wire_bytes) = if ctype.contains("text/event-stream") {
            read_sse_message(resp, want).await?
        } else {
            let bytes = read_body_bounded(resp).await?;
            if bytes.is_empty() {
                return Err(Attempt::Fatal(anyhow!("mcp http: empty response body")));
            }
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|e| Attempt::Fatal(anyhow!("mcp http: invalid JSON response: {e}")))?;
            let message = pick_message(&value, want).ok_or_else(|| {
                Attempt::Fatal(anyhow!("mcp http: no response for request {want}"))
            })?;
            (message, bytes.len())
        };
        self.finish(message, wire_bytes).map(Some)
    }

    /// Extract the result from a JSON-RPC response, mirroring the stdio path: a
    /// JSON-RPC `error` object surfaces as a terminal error; the negotiated
    /// protocol version (present only on the `initialize` result) is captured.
    fn finish(
        &self,
        message: Value,
        wire_bytes: usize,
    ) -> std::result::Result<WireMessage, Attempt> {
        if let Some(err) = message.get("error") {
            return Err(Attempt::Fatal(anyhow::Error::new(McpRpcError::from_value(
                err,
            ))));
        }
        let result = message.get("result").cloned().unwrap_or(Value::Null);
        if let Some(ver) = result.get("protocolVersion").and_then(|v| v.as_str()) {
            *self.protocol_version.lock().unwrap() = Some(ver.to_string());
        }
        Ok(WireMessage::new(result, wire_bytes))
    }

    /// The request plus the OAuth 401 replay loop. Session expiry is returned
    /// to the caller because it owns the session gate and the re-handshake.
    async fn perform_operation(
        &self,
        message: Outgoing<'_>,
        id: u64,
        timeout: Duration,
        replay: Replay,
        cancel: Option<&CancelState>,
    ) -> std::result::Result<Option<WireMessage>, PostError> {
        let mut used_bearer = match self
            .post_with_retry(message, Some(id), timeout, replay, cancel)
            .await
        {
            Ok(value) => return Ok(value),
            Err(PostError::Unauthorized(bearer)) => bearer,
            Err(other) => return Err(other),
        };
        // `Unauthorized` is only produced when oauth is set.
        let oauth = self
            .oauth
            .as_ref()
            .expect("Unauthorized requires an OAuth session");
        let mut adopted_retry_used = false;
        loop {
            let outcome = oauth
                .refresh_after_401(&used_bearer)
                .await
                .map_err(PostError::Other)?;
            match self
                .post_with_retry(message, Some(id), timeout, replay, cancel)
                .await
            {
                Ok(value) => {
                    self.publish_authentication_refreshed();
                    return Ok(value);
                }
                Err(PostError::Unauthorized(retry_bearer))
                    if outcome == RefreshOutcome::Adopted && !adopted_retry_used =>
                {
                    // The first 401 only adopted another session's stored
                    // token (e.g. no `expires_in` or revoked early); give its
                    // refresh_token one real try before demanding a fresh login.
                    adopted_retry_used = true;
                    used_bearer = retry_bearer;
                }
                Err(PostError::Unauthorized(_)) => {
                    oauth.mark_relogin_required();
                    return Err(PostError::Other(anyhow::Error::new(McpAuthenticationError)));
                }
                Err(other) => return Err(other),
            }
        }
    }

    /// Replay the stored `initialize` handshake to recover an expired session.
    /// Serialized so a burst of expiries re-handshakes once: if another caller
    /// already refreshed the session (it differs from the one that failed),
    /// this is a no-op.
    async fn reinitialize(
        &self,
        failed_session: &Option<String>,
    ) -> Result<crate::McpServerCapabilities> {
        let _session = self.session_gate.write().await;
        let _guard = self.reinit_lock.lock().await;
        if *self.session_id.lock().unwrap() != *failed_session {
            return self
                .reinit_capabilities
                .lock()
                .unwrap()
                .clone()
                .context("MCP session changed without recovered capabilities");
        }
        self.revalidation_required.store(true, Ordering::Release);
        self.catalog_revalidation_allowed
            .store(false, Ordering::Release);
        *self.reinit_capabilities.lock().unwrap() = None;
        let params = self
            .init_params
            .lock()
            .unwrap()
            .clone()
            .context("mcp session expired but no initialize params to replay")?;
        *self.session_id.lock().unwrap() = None;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let init = json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": params});
        let result = self
            .post_with_retry(
                Outgoing::session(&init),
                Some(id),
                crate::HANDSHAKE_TIMEOUT,
                Replay::Idempotent,
                None,
            )
            .await
            .map_err(PostError::into_anyhow)
            .context("mcp re-initialize failed")?
            .context("mcp re-initialize produced no response")?;
        let capabilities = crate::McpServerCapabilities::from_result(&result);
        let notif = crate::rpc_notification("notifications/initialized", None);
        if let Err(error) = self
            .post_with_retry(
                Outgoing::session(&notif),
                None,
                NOTIFY_TIMEOUT,
                Replay::Idempotent,
                None,
            )
            .await
        {
            self.clear_recovered_session();
            return Err(error.into_anyhow());
        }
        *self.reinit_capabilities.lock().unwrap() = Some(capabilities.clone());
        self.catalog_revalidation_allowed
            .store(true, Ordering::Release);
        self.mark_session_revalidation_required();
        Ok(capabilities)
    }
}

/// What the current attempt actually put on the wire: active only from just
/// before `send()` until the reply (or the attempt) completes, with the bearer
/// and login identity that attempt used. A drop during token acquisition, a
/// 401 refresh or a retry backoff therefore cancels nothing, and the
/// cancellation POST never starts an OAuth refresh.
#[derive(Default)]
struct CancelState {
    active: AtomicBool,
    credential: Mutex<Option<AttemptCredential>>,
}

#[derive(Clone)]
struct AttemptCredential {
    bearer: String,
    credential_id: String,
}

impl CancelState {
    fn arm(&self, credential: Option<AttemptCredential>) {
        *self.credential.lock().unwrap() = credential;
        self.active.store(true, Ordering::Release);
    }

    fn disarm(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn in_flight(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

/// Captures what a cancellation POST needs so it can outlive the caller's
/// future. The active attempt is tracked by [`CancelState`]; the reason is a
/// timeout when the request's own deadline fired.
struct CancelGuard {
    request_id: u64,
    reason: &'static str,
    state: Arc<CancelState>,
    oauth: Option<Arc<OAuthSession>>,
    client: reqwest::Client,
    url: String,
    base_headers: HeaderMap,
    session_id: Option<String>,
    protocol_version: Option<String>,
}

impl CancelGuard {
    fn new(transport: &HttpTransport, request_id: u64, state: Arc<CancelState>) -> Self {
        Self {
            request_id,
            reason: CANCEL_REASON_CANCELLED,
            state,
            oauth: transport.oauth.clone(),
            client: transport.client.clone(),
            url: transport.url.clone(),
            base_headers: transport.base_headers.clone(),
            session_id: transport.session_id.lock().unwrap().clone(),
            protocol_version: transport.protocol_version.lock().unwrap().clone(),
        }
    }

    fn time_out(&mut self) {
        self.reason = CANCEL_REASON_TIMEOUT;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.state.in_flight() {
            return;
        }
        // Start with the bearer this attempt actually used: the MCP session
        // belongs to that login. A same-login rotation may have made it stale,
        // so a 401 falls back to the current token — but only while the session
        // still holds the same credential identity, otherwise the new token may
        // belong to another account (and a same-numbered request of its own).
        let credential = self.state.credential.lock().unwrap().clone();
        let oauth = self.oauth.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let body = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": self.request_id, "reason": self.reason},
        });
        let client = self.client.clone();
        let url = self.url.clone();
        let base_headers = self.base_headers.clone();
        let session_id = self.session_id.clone();
        let protocol_version = self.protocol_version.clone();
        handle.spawn(async move {
            // Best effort: the caller has already returned, and a cancellation
            // that cannot be delivered must not surface anywhere. Both attempts
            // share the one bound.
            let _ = tokio::time::timeout(CANCEL_TIMEOUT, async move {
                let Some(credential) = credential else {
                    // No OAuth: base headers carry any static Authorization.
                    let _ = send_cancel(
                        &client,
                        &url,
                        &base_headers,
                        session_id.as_deref(),
                        protocol_version.as_deref(),
                        &body,
                        None,
                    )
                    .await;
                    return;
                };
                let status = send_cancel(
                    &client,
                    &url,
                    &base_headers,
                    session_id.as_deref(),
                    protocol_version.as_deref(),
                    &body,
                    Some(&credential.bearer),
                )
                .await;
                // Read the fallback only after the old token was rejected: a
                // refresh that completed while the 401 was in flight is then
                // visible, and a re-login that switched accounts is not used.
                if status == Some(401)
                    && let Some(oauth) = oauth
                    && let Some(current) = oauth.current_access_token_for(&credential.credential_id)
                    && current != credential.bearer
                {
                    let _ = send_cancel(
                        &client,
                        &url,
                        &base_headers,
                        session_id.as_deref(),
                        protocol_version.as_deref(),
                        &body,
                        Some(&current),
                    )
                    .await;
                }
            })
            .await;
        });
    }
}

/// POST one cancellation notice; returns the HTTP status when a reply arrived.
/// Only delivery matters, so the body is dropped.
async fn send_cancel(
    client: &reqwest::Client,
    url: &str,
    base_headers: &HeaderMap,
    session_id: Option<&str>,
    protocol_version: Option<&str>,
    body: &Value,
    bearer: Option<&str>,
) -> Option<u16> {
    let mut request = client
        .post(url)
        .headers(base_headers.clone())
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json, text/event-stream")
        .json(body);
    if let Some(session) = session_id {
        request = request.header("Mcp-Session-Id", session);
    }
    if let Some(version) = protocol_version {
        request = request.header("MCP-Protocol-Version", version);
    }
    if let Some(bearer) = bearer {
        request = request.header(AUTHORIZATION, format!("Bearer {bearer}"));
    }
    request
        .send()
        .await
        .ok()
        .map(|response| response.status().as_u16())
}

impl Transport for HttpTransport {
    fn request<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WireMessage>> + Send + 'a>> {
        Box::pin(async move {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            if method == "initialize" {
                *self.init_params.lock().unwrap() = Some(params.clone());
            }
            if let Some(error) = self.revalidation_error(method) {
                return Err(error);
            }
            let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            let session_revision = self.session_revision.load(Ordering::Acquire);
            let session_guard = self.session_gate.read().await;
            if let Some(error) = self.revalidation_error(method) {
                return Err(error);
            }
            if self.session_revision.load(Ordering::Acquire) != session_revision {
                let capabilities = self
                    .reinit_capabilities
                    .lock()
                    .unwrap()
                    .clone()
                    .context("MCP session changed without recovered capabilities")?;
                return Err(anyhow::Error::new(McpSessionReinitialized { capabilities }));
            }
            let session_before = self.session_id.lock().unwrap().clone();
            let cancel_state = Arc::new(CancelState::default());
            let mut cancel = CancelGuard::new(self, id, cancel_state.clone());
            // initialize is never cancelled; every other method arms the
            // cancellation only while an attempt is actually on the wire.
            let cancel_arming = (method != "initialize").then_some(cancel_state.as_ref());
            let outcome = self
                .perform_operation(
                    Outgoing::session(&body),
                    id,
                    timeout,
                    Replay::of(method),
                    cancel_arming,
                )
                .await;
            if matches!(&outcome, Err(PostError::Timeout(_))) {
                // Only a deadline leaves the server possibly still working; a
                // reply (even an error) and an unreplayable attempt are done.
                cancel.time_out();
            }
            // "No such method" also settles what the catalog is, unless this
            // session declared tools: empty.
            let listed = match &outcome {
                Ok(result) => result.is_some(),
                Err(PostError::Other(error)) => {
                    crate::is_method_not_found(error)
                        && !self
                            .recovered_capabilities()
                            .is_some_and(|capabilities| capabilities.tools)
                }
                Err(_) => false,
            };
            if method == "tools/list" && listed {
                self.revalidation_required.store(false, Ordering::Release);
                self.catalog_revalidation_allowed
                    .store(false, Ordering::Release);
            }
            let result = match outcome {
                Ok(v) => v,
                Err(PostError::SessionExpired) => {
                    drop(session_guard);
                    let capabilities = self.reinitialize(&session_before).await?;
                    return Err(anyhow::Error::new(McpSessionReinitialized { capabilities }));
                }
                Err(other) => return Err(other.into_anyhow()),
            };
            result.context("mcp http: request produced no response")
        })
    }

    /// No session to gate on or recover, and nothing to post when the caller
    /// gives up: dropping this future closes the response, which is how the
    /// server learns of it.
    fn request_modern<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        param_headers: &'a [(String, String)],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WireMessage>> + Send + 'a>> {
        Box::pin(async move {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let headers = modern_headers(method, &params, param_headers)?;
            let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            let message = Outgoing {
                body: &body,
                modern: Some(&headers),
            };
            let error = match self
                .perform_operation(message, id, timeout, Replay::of(method), None)
                .await
            {
                Ok(result) => return result.context("mcp http: request produced no response"),
                Err(error) => error.into_anyhow(),
            };
            match error.downcast_ref::<McpRpcError>() {
                Some(rpc)
                    if method == "tools/call" && rpc.code == crate::modern::HEADER_MISMATCH =>
                {
                    let outdated = McpCatalogOutdated {
                        message: rpc.message.clone(),
                        continued: false,
                    };
                    self.publish_catalog_outdated();
                    Err(anyhow::Error::new(outdated))
                }
                _ => Err(error),
            }
        })
    }

    fn recovered_capabilities(&self) -> Option<crate::McpServerCapabilities> {
        self.reinit_capabilities.lock().unwrap().clone()
    }

    fn has_headers(&self) -> bool {
        true
    }

    fn subscribe_health(&self) -> Option<tokio::sync::watch::Receiver<crate::McpTransportHealth>> {
        Some(self.health.subscribe())
    }

    fn notify<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let body = crate::rpc_notification(method, params);
            self.post_with_retry(
                Outgoing::session(&body),
                None,
                NOTIFY_TIMEOUT,
                Replay::Idempotent,
                None,
            )
            .await
            .map_err(PostError::into_anyhow)?;
            Ok(())
        })
    }
}

/// Outcome of the full retry loop.
enum PostError {
    SessionExpired,
    /// A 401 under OAuth, carrying the bearer that was rejected so `request`
    /// can refresh exactly that token and replay.
    Unauthorized(String),
    /// The request ran out its deadline; the server may still be working.
    Timeout(anyhow::Error),
    Other(anyhow::Error),
}

impl PostError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            PostError::SessionExpired => anyhow!("mcp session expired"),
            PostError::Unauthorized(_) => anyhow::Error::new(McpAuthenticationError),
            PostError::Timeout(e) | PostError::Other(e) => e,
        }
    }
}

/// Outcome of one HTTP attempt.
enum Attempt {
    SessionExpired,
    /// A 401 under OAuth; carries the rejected bearer for the refresh dedup.
    Unauthorized(String),
    /// The server cannot have acted on the request (connect failure, 429/503).
    NotProcessed(anyhow::Error),
    /// The server may have acted on the request (other 5xx, a broken reply).
    MaybeProcessed(anyhow::Error),
    /// The attempt ran out the whole-request deadline.
    Timeout(anyhow::Error),
    Fatal(anyhow::Error),
}

async fn read_body_bounded(resp: reqwest::Response) -> std::result::Result<Vec<u8>, Attempt> {
    if resp
        .content_length()
        .is_some_and(|length| length > crate::MAX_WIRE_MESSAGE_BYTES as u64)
    {
        return Err(Attempt::Fatal(anyhow!(
            "mcp http: response exceeds the {}-byte wire limit",
            crate::MAX_WIRE_MESSAGE_BYTES
        )));
    }
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    loop {
        let next = stream.next().await;
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk
            .map_err(|error| Attempt::Fatal(anyhow!("mcp http: reading body failed: {error}")))?;
        if body.len().saturating_add(chunk.len()) > crate::MAX_WIRE_MESSAGE_BYTES {
            return Err(Attempt::Fatal(anyhow!(
                "mcp http: response exceeds the {}-byte wire limit",
                crate::MAX_WIRE_MESSAGE_BYTES
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Read an SSE response stream until the JSON-RPC message answering `want`
/// arrives. Server→client requests/notifications interleaved before it are
/// ignored (we advertise no capabilities). The stream is consumed
/// incrementally so keep-alives don't force buffering the whole body. The wire
/// cap counts `data` bytes only: a long-running call's keep-alive comments do
/// not eat the budget meant for its messages, while an unfinished frame may not
/// grow past the cap either.
async fn read_sse_message(
    resp: reqwest::Response,
    want: u64,
) -> std::result::Result<(Value, usize), Attempt> {
    let mut parser = SseParser::default();
    let mut stream = resp.bytes_stream();
    let mut data_bytes = 0usize;
    loop {
        let next = stream.next().await;
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk
            .map_err(|e| Attempt::Fatal(anyhow!("mcp http: reading event stream failed: {e}")))?;
        let payloads = parser.feed(&chunk).map_err(|content| {
            Attempt::Fatal(anyhow!(
                "mcp http: event stream frame exceeds the {}-byte wire limit ({content} bytes)",
                crate::MAX_WIRE_MESSAGE_BYTES
            ))
        })?;
        if parser.buffered_content_len() > crate::MAX_WIRE_MESSAGE_BYTES {
            return Err(Attempt::Fatal(anyhow!(
                "mcp http: event stream frame exceeds the {}-byte wire limit",
                crate::MAX_WIRE_MESSAGE_BYTES
            )));
        }
        for data in payloads {
            data_bytes = data_bytes.saturating_add(data.len());
            if data_bytes > crate::MAX_WIRE_MESSAGE_BYTES {
                return Err(Attempt::Fatal(anyhow!(
                    "mcp http: event stream exceeds the {}-byte wire limit",
                    crate::MAX_WIRE_MESSAGE_BYTES
                )));
            }
            let Ok(value) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            if let Some(message) = pick_message(&value, want) {
                return Ok((message, data.len()));
            }
        }
    }
    Err(Attempt::Fatal(anyhow!(
        "mcp http: event stream ended before responding to request {want}"
    )))
}

/// Pick the JSON-RPC message answering `want` from a single message or a batch
/// array. A response carries `result` or `error`; server-initiated requests
/// (which have a `method`) are skipped. Streamable HTTP has no long-lived
/// notification stream here, so the catalog stays startup-fixed and the
/// refusal/short-circuit parity with stdio is deliberately not attempted.
fn pick_message(value: &Value, want: u64) -> Option<Value> {
    let matches = |m: &Value| -> bool {
        m.get("method").is_none()
            && m["id"].as_u64() == Some(want)
            && (m.get("result").is_some() || m.get("error").is_some())
    };
    match value {
        Value::Array(items) => items.iter().find(|m| matches(m)).cloned(),
        m if matches(m) => Some(m.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::McpClient;
    use crate::oauth::OAuthToken;
    use serde_json::json;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::Request;
    use wiremock::Respond;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::body_partial_json;
    use wiremock::matchers::header;
    use wiremock::matchers::method;
    use wiremock::matchers::path;

    fn client(url: String, headers: BTreeMap<String, String>) -> McpClient {
        client_with_oauth(url, headers, None)
    }

    fn client_with_oauth(
        url: String,
        headers: BTreeMap<String, String>,
        oauth: Option<std::sync::Arc<OAuthSession>>,
    ) -> McpClient {
        // Zero backoff keeps the retry tests fast.
        let transport =
            HttpTransport::with_retry(url, headers, oauth, vec![Duration::ZERO, Duration::ZERO])
                .unwrap();
        McpClient::from_transport(Box::new(transport))
    }

    fn init_result() -> Value {
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "serverInfo": {"name": "mock", "version": "0"},
        })
    }

    /// Wraps `result` in a JSON-RPC response that echoes the POST's own id —
    /// real servers correlate by id, and a fixed id would break the client's
    /// response routing across incrementing request ids. Optionally sets the
    /// `Mcp-Session-Id` response header.
    struct RpcResult {
        result: Value,
        session: Option<&'static str>,
    }

    impl RpcResult {
        fn new(result: Value) -> Self {
            RpcResult {
                result,
                session: None,
            }
        }
        fn with_session(result: Value, session: &'static str) -> Self {
            RpcResult {
                result,
                session: Some(session),
            }
        }
    }

    impl Respond for RpcResult {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or(json!({}));
            let id = body.get("id").cloned().unwrap_or(json!(1));
            let mut t =
                ResponseTemplate::new(200).insert_header("content-type", "application/json");
            if let Some(s) = self.session {
                t = t.insert_header("mcp-session-id", s);
            }
            t.set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": self.result.clone()}))
        }
    }

    /// Full handshake + paginated tools/list over HTTP, asserting the session
    /// id (from the initialize response header) and the negotiated protocol
    /// version are echoed on the follow-up requests.
    #[tokio::test]
    async fn handshake_and_paginated_list_echo_session_and_version() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "initialize"})))
            .respond_with(RpcResult::with_session(init_result(), "sess-1"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(
                json!({"method": "notifications/initialized"}),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        // Page 2 (carries the cursor) — must also carry the session + version.
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"params": {"cursor": "page-2"}})))
            .and(header("mcp-session-id", "sess-1"))
            .and(header("mcp-protocol-version", "2025-06-18"))
            .respond_with(RpcResult::new(json!({"tools": [
                {"name": "echo", "description": "d", "inputSchema": {"type": "object"}}
            ]})))
            .with_priority(1)
            .mount(&server)
            .await;
        // Page 1 (no cursor) — session echoed, no cursor yet.
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/list"})))
            .and(header("mcp-session-id", "sess-1"))
            .respond_with(RpcResult::new(
                json!({"tools": [{"name": "bare"}], "nextCursor": "page-2"}),
            ))
            .with_priority(2)
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        client.initialize().await.unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].def.name, "bare");
        assert_eq!(tools[1].def.name, "echo");
    }

    /// tools/call over an SSE response: the JSON-RPC response arrives as an
    /// `event: message` frame after a keep-alive comment, and an image content
    /// block renders through to the flattened text. (No prior initialize, so
    /// this call's id is 1 — matching the static frame.)
    #[tokio::test]
    async fn call_tool_over_sse_response() {
        let server = MockServer::start().await;
        let sse = "\
: keep-alive\n\n\
event: message\n\
data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"},{\"type\":\"image\",\"data\":\"aGk=\",\"mimeType\":\"image/png\"}]}}\n\n";
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(sse.as_bytes().to_vec(), "text/event-stream"),
            )
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        let structured = client
            .call_tool_structured("echo", &json!({"x": 1}))
            .await
            .unwrap();
        assert_eq!(crate::render_result(&structured), "hi\n[image: image/png]");
        let blocks = crate::content_blocks(&structured["content"]).unwrap();
        assert!(matches!(
            blocks[1],
            kloop_protocol::ContentBlock::Image { .. }
        ));
    }

    /// A bearer/custom header supplied to the transport rides every request.
    #[tokio::test]
    async fn base_headers_are_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("authorization", "Bearer secret-token"))
            .respond_with(RpcResult::new(json!({"tools": []})))
            .mount(&server)
            .await;

        let headers = BTreeMap::from([("Authorization".into(), "Bearer secret-token".into())]);
        let client = client(server.uri(), headers);
        // No matching mock without the header ⇒ this only succeeds if it was sent.
        assert_eq!(client.list_tools().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn oversized_http_body_is_rejected_before_json_parsing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                vec![b'x'; crate::MAX_WIRE_MESSAGE_BYTES + 1],
                "application/json",
            ))
            .expect(1)
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        let error = client.list_tools().await.unwrap_err();
        assert!(error.to_string().contains("wire limit"), "{error:#}");
        server.verify().await;
    }

    /// 503 twice, then success — the backoff schedule retries (3 tries total).
    #[tokio::test]
    async fn retries_5xx_then_succeeds() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(RpcResult::new(json!({"tools": []})))
            .with_priority(2)
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        assert!(client.list_tools().await.is_ok());
    }

    /// A non-2xx body is attacker-controlled: it must not leak the bearer or grow
    /// without bound in the error the model sees.
    #[tokio::test]
    async fn error_body_is_bounded_and_redacted() {
        const SECRET: &str = "sk-super-secret";
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": format!("rejected bearer {SECRET}"),
                "message": "x".repeat(8_000),
            })))
            .mount(&server)
            .await;

        let client = client(
            server.uri(),
            BTreeMap::from([("Authorization".to_string(), format!("Bearer {SECRET}"))]),
        );
        let error = client.list_tools().await.unwrap_err();
        let message = format!("{error:#}");
        assert!(!message.contains(SECRET), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
        assert!(
            message.chars().count() < 5_000,
            "{}",
            message.chars().count()
        );
    }

    /// A non-ASCII static header value is valid obs-text, but `to_str` cannot
    /// read it; the error body must still redact it.
    #[tokio::test]
    async fn non_ascii_static_header_secret_is_redacted() {
        const SECRET: &str = "sk-秘密-ключ";
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"error": format!("rejected {SECRET}")})),
            )
            .mount(&server)
            .await;

        let client = client(
            server.uri(),
            BTreeMap::from([("X-Api-Key".to_string(), SECRET.to_string())]),
        );
        let error = client.list_tools().await.unwrap_err();
        let message = format!("{error:#}");
        assert!(!message.contains(SECRET), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
    }

    #[tokio::test]
    async fn json_like_text_with_static_credentials_only_shows_status() {
        let secret = r"abc\/def";
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(400).set_body_string(format!(r#""rejected" {secret}"#)),
            )
            .mount(&server)
            .await;

        let client = client(
            server.uri(),
            BTreeMap::from([("X-Api-Key".to_string(), secret.to_string())]),
        );
        let error = client.list_tools().await.unwrap_err();
        assert_eq!(format!("{error:#}"), "mcp http 400 Bad Request");
    }

    #[tokio::test]
    async fn plain_text_error_with_tenant_header_keeps_detail() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("X-Tenant", "acme"))
            .respond_with(
                ResponseTemplate::new(500)
                    .set_body_string("upstream database unavailable for tenant acme"),
            )
            .mount(&server)
            .await;

        let client = client(
            server.uri(),
            BTreeMap::from([("X-Tenant".to_string(), "acme".to_string())]),
        );
        let error = client.list_tools().await.unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "mcp http 500 Internal Server Error: upstream database unavailable for tenant [redacted]"
        );
    }

    /// A 502 may have run the operation already, so a non-idempotent
    /// `tools/call` is not replayed; the failure goes back to the model.
    #[tokio::test]
    async fn tools_call_is_not_replayed_after_a_gateway_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .respond_with(ResponseTemplate::new(502).set_body_string("bad gateway"))
            .expect(1)
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        let error = client
            .call_tool("create_issue", &json!({}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("502"), "{error:#}");
        server.verify().await;
    }

    /// 503 is explicit backpressure: the server did not process the call, so
    /// even `tools/call` retries it.
    #[tokio::test]
    async fn tools_call_retries_an_unprocessed_503() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .respond_with(RpcResult::new(
                json!({"content": [{"type": "text", "text": "created"}]}),
            ))
            .with_priority(2)
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        assert_eq!(
            client.call_tool("create_issue", &json!({})).await.unwrap(),
            "created"
        );
    }

    /// Keep-alive comments may run for as long as a slow tool does; they must
    /// not consume the wire budget that bounds actual message data.
    #[tokio::test]
    async fn sse_keep_alives_do_not_consume_the_wire_cap() {
        let server = MockServer::start().await;
        let keep_alive = b": keep-alive\n\n";
        let mut body = Vec::with_capacity(crate::MAX_WIRE_MESSAGE_BYTES + 1024);
        while body.len() <= crate::MAX_WIRE_MESSAGE_BYTES {
            body.extend_from_slice(keep_alive);
        }
        body.extend_from_slice(
            b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n\n",
        );
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        assert_eq!(client.call_tool("slow", &json!({})).await.unwrap(), "hi");
    }

    /// 401 is terminal — one request, no retry, surfaced as an error.
    #[tokio::test]
    async fn does_not_retry_401() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .expect(1)
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        let err = client.list_tools().await.unwrap_err();
        assert!(err.downcast_ref::<McpAuthenticationError>().is_some());
        server.verify().await;
    }

    #[tokio::test]
    async fn coalesced_health_snapshot_preserves_concurrent_session_and_auth_revisions() {
        let transport = Arc::new(
            HttpTransport::with_retry(
                "https://example.com/mcp".into(),
                BTreeMap::new(),
                None,
                Vec::new(),
            )
            .unwrap(),
        );
        let mut health = transport.subscribe_health().unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(33));
        let mut tasks = Vec::new();
        for index in 0..32 {
            let transport = transport.clone();
            let barrier = barrier.clone();
            tasks.push(std::thread::spawn(move || {
                barrier.wait();
                if index % 2 == 0 {
                    transport.publish_catalog_outdated();
                } else {
                    transport.publish_authentication_refreshed();
                }
            }));
        }
        barrier.wait();
        for task in tasks {
            task.join().unwrap();
        }
        health.changed().await.unwrap();
        let current = *health.borrow_and_update();
        assert_eq!(current.catalog_revision, 16);
        assert_eq!(current.authentication_revision, 16);
        assert_eq!(current.state, crate::McpTransportState::Healthy);
    }

    /// A session-bearing request that 404s triggers exactly one re-handshake and
    /// returns a typed revalidation outcome without replaying the operation.
    #[tokio::test]
    async fn session_expiry_reinitializes_once() {
        let server = MockServer::start().await;
        // First initialize → sess-1; second (recovery) → sess-2.
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "initialize"})))
            .respond_with(RpcResult::with_session(init_result(), "sess-1"))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "initialize"})))
            .respond_with(RpcResult::with_session(
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {
                        "resources": {},
                        "extensions": {
                            "io.modelcontextprotocol/skills": {"directoryRead": true}
                        }
                    },
                    "serverInfo": {"name": "mock", "version": "1"}
                }),
                "sess-2",
            ))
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
        // tools/call under the stale session → 404; under the fresh one → ok.
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .and(header("mcp-session-id", "sess-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("session expired"))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .and(header("mcp-session-id", "sess-2"))
            .respond_with(RpcResult::new(
                json!({"content": [{"type": "text", "text": "recovered"}]}),
            ))
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/list"})))
            .and(header("mcp-session-id", "sess-2"))
            .respond_with(RpcResult::new(json!({"tools": []})))
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        let mut health = client.subscribe_health().unwrap();
        client.initialize().await.unwrap();
        let error = client.call_tool("echo", &json!({})).await.unwrap_err();
        let recovered = error
            .downcast_ref::<McpSessionReinitialized>()
            .unwrap_or_else(|| panic!("got: {error:#}"));
        assert!(recovered.capabilities.resources);
        assert!(recovered.capabilities.directory_read);
        health.changed().await.unwrap();
        let current = *health.borrow_and_update();
        assert_eq!(current.catalog_revision, 1);
        assert_eq!(current.authentication_revision, 0);
        assert_eq!(current.state, crate::McpTransportState::Healthy);

        let blocked = client.call_tool("echo", &json!({})).await.unwrap_err();
        assert!(blocked.downcast_ref::<McpSessionReinitialized>().is_some());
        assert!(client.list_tools().await.unwrap().is_empty());
        let out = client.call_tool("echo", &json!({})).await.unwrap();
        assert_eq!(out, "recovered");
    }

    /// A server without tools answers the listing that ends a session recovery
    /// with "no such method". That must unblock its resources all the same, and
    /// what counts is what the new session declares, not the first one.
    #[tokio::test]
    async fn session_recovery_goes_by_the_new_capabilities() {
        for (tools_before, tools_after) in [(false, false), (true, false), (false, true)] {
            recover_session(tools_before, tools_after).await;
        }
    }

    async fn recover_session(tools_before: bool, tools_after: bool) {
        let server = MockServer::start().await;
        let sessions = AtomicU64::new(0);
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let reply = |field: &str, value: Value| {
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"jsonrpc": "2.0", "id": body["id"], field: value}))
                };
                let session = request.headers.get("mcp-session-id");
                match body["method"].as_str().unwrap() {
                    "initialize" => {
                        let session = sessions.fetch_add(1, Ordering::SeqCst);
                        let has_tools = [tools_before, tools_after][session as usize];
                        let capabilities = if has_tools {
                            json!({"resources": {}, "tools": {}})
                        } else {
                            json!({"resources": {}})
                        };
                        reply(
                            "result",
                            json!({"protocolVersion": "2025-06-18", "capabilities": capabilities}),
                        )
                        .insert_header("mcp-session-id", format!("s{session}").as_str())
                    }
                    "tools/list" => reply("error", json!({"code": -32601, "message": "no"})),
                    "resources/read" if session.is_some_and(|session| session == "s0") => {
                        ResponseTemplate::new(404)
                    }
                    "resources/read" => reply(
                        "result",
                        json!({"contents": [{"uri": "x:/a", "text": "ok"}]}),
                    ),
                    _ => ResponseTemplate::new(202),
                }
            })
            .mount(&server)
            .await;
        let client = client(server.uri(), BTreeMap::new());
        client.initialize().await.unwrap();
        assert_eq!(client.list_tools().await.is_err(), tools_before);
        let expired = client.read_resource("x:/a").await.unwrap_err();
        assert!(expired.downcast_ref::<McpSessionReinitialized>().is_some());
        assert_eq!(client.list_tools().await.is_err(), tools_after);
        // A listing that failed leaves the recovery unfinished.
        assert_eq!(client.read_resource("x:/a").await.is_err(), tools_after);
    }

    /// Some servers reject a stale session with a 400. Only a session-bearing
    /// request whose error body mentions the session re-handshakes; every other
    /// 400 keeps its own message.
    #[tokio::test]
    async fn only_a_session_400_on_a_live_session_reinitializes() {
        let session_error = json!({
            "jsonrpc": "2.0",
            "error": {"code": -32000, "message": "Bad Request: No valid session ID provided"},
            "id": null
        });
        let other_error = json!({"error": "missing field", "session_id": "sess-1"});
        for (session, error_body, handshakes) in [
            (Some("sess-1"), &session_error, 2),
            (Some("sess-1"), &other_error, 1),
            (None, &session_error, 1),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(body_partial_json(json!({"method": "initialize"})))
                .respond_with(match session {
                    Some(session) => RpcResult::with_session(init_result(), session),
                    None => RpcResult::new(init_result()),
                })
                .expect(handshakes)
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
                .and(body_partial_json(json!({"method": "tools/call"})))
                .respond_with(ResponseTemplate::new(400).set_body_json(error_body))
                .expect(1)
                .mount(&server)
                .await;

            let client = client(server.uri(), BTreeMap::new());
            client.initialize().await.unwrap();
            let error = client.call_tool("echo", &json!({})).await.unwrap_err();
            let recovered = error.downcast_ref::<McpSessionReinitialized>().is_some();
            assert_eq!(recovered, handshakes == 2, "{error:#}");
            if !recovered {
                assert!(error.to_string().contains("mcp http 400"), "{error:#}");
            }
        }
    }

    #[tokio::test]
    async fn failed_initialized_notification_keeps_recovered_session_blocked() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "initialize"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .insert_header("mcp-session-id", "sess-2")
                    .set_body_json(json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": init_result()
                    })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(
                json!({"method": "notifications/initialized"}),
            ))
            .respond_with(ResponseTemplate::new(500))
            .expect(2)
            .mount(&server)
            .await;

        let transport =
            HttpTransport::with_retry(server.uri(), BTreeMap::new(), None, vec![Duration::ZERO])
                .unwrap();
        *transport.session_id.lock().unwrap() = Some("sess-1".into());
        *transport.init_params.lock().unwrap() = Some(json!({
            "protocolVersion": crate::PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "kloop", "version": "test"}
        }));
        let mut health = transport.subscribe_health().unwrap();
        let error = transport
            .reinitialize(&Some("sess-1".into()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("mcp http 500"), "{error:#}");
        assert!(transport.revalidation_required.load(Ordering::Acquire));
        assert!(
            !transport
                .catalog_revalidation_allowed
                .load(Ordering::Acquire)
        );
        assert!(transport.session_id.lock().unwrap().is_none());
        assert!(transport.reinit_capabilities.lock().unwrap().is_none());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), health.changed())
                .await
                .is_err(),
            "failed initialized notification must not publish a session revision"
        );
        let blocked = transport
            .request("tools/call", json!({}), Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(blocked.to_string().contains("recovery did not complete"));
        server.verify().await;
    }
    /// An OAuth server: the stale bearer 401s, the transport refreshes it once
    /// (POST /token), and the replayed request carries the fresh bearer.
    #[tokio::test]
    async fn oauth_401_refreshes_bearer_and_replays() {
        let server = MockServer::start().await;
        let base = server.uri();
        // Refresh endpoint mints a new access token (form-encoded body).
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(wiremock::matchers::body_string_contains(
                "grant_type=refresh_token",
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": "at-new", "expires_in": 3600})),
            )
            .mount(&server)
            .await;
        // The MCP endpoint: stale bearer → 401, fresh bearer → result.
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .respond_with(ResponseTemplate::new(401).set_body_string("expired token"))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-new"))
            .respond_with(RpcResult::new(
                json!({"content": [{"type": "text", "text": "authed"}]}),
            ))
            .with_priority(2)
            .mount(&server)
            .await;

        let session = Arc::new(OAuthSession::new(
            crate::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: format!("{base}/token"),
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-old".into(),
                    refresh_token: Some("rt-1".into()),
                    expires_at: None, // not proactively refreshed — force the 401 path
                    scope: None,
                },
                resource: format!("{base}/mcp"),
            },
            None,
            Box::new(|_| {}),
        ));
        let client = client_with_oauth(format!("{base}/mcp"), BTreeMap::new(), Some(session));
        let mut health = client.subscribe_health().unwrap();
        let out = client.call_tool("echo", &json!({})).await.unwrap();
        assert_eq!(out, "authed");
        health.changed().await.unwrap();
        let current = *health.borrow_and_update();
        assert_eq!(current.catalog_revision, 0);
        assert_eq!(current.authentication_revision, 1);
        assert_eq!(current.state, crate::McpTransportState::Healthy);
    }

    #[tokio::test]
    async fn oauth_fresh_bearer_rejected_marks_relogin_without_success_event() {
        let server = MockServer::start().await;
        let base = server.uri();
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": "at-new", "expires_in": 3600})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .mount(&server)
            .await;

        let session = Arc::new(OAuthSession::new(
            crate::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: format!("{base}/token"),
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-old".into(),
                    refresh_token: Some("rt-1".into()),
                    expires_at: None,
                    scope: None,
                },
                resource: format!("{base}/mcp"),
            },
            None,
            Box::new(|_| {}),
        ));
        let client = client_with_oauth(
            format!("{base}/mcp"),
            BTreeMap::new(),
            Some(session.clone()),
        );
        let mut health = client.subscribe_health().unwrap();
        let error = client.call_tool("echo", &json!({})).await.unwrap_err();
        assert!(error.downcast_ref::<McpAuthenticationError>().is_some());
        assert!(session.needs_relogin());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), health.changed())
                .await
                .is_err(),
            "failed replay must not publish a successful auth revision"
        );
    }

    /// A 401 that only adopted another session's already-invalidated token
    /// (with no `expires_in`) must still get one real token-endpoint refresh
    /// using the adopted credential's `refresh_token` instead of marking
    /// relogin immediately.
    #[tokio::test]
    async fn oauth_401_adopted_stale_token_still_gets_one_real_refresh() {
        use crate::oauth::OAuthCredential;
        use crate::oauth::TokenStore;
        use crate::oauth::test_store::MemoryStore;
        use wiremock::matchers::body_string_contains;

        let server = MockServer::start().await;
        let base = server.uri();
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("refresh_token=rt-peer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-fresh",
                "refresh_token": "rt-fresh",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .respond_with(ResponseTemplate::new(401).set_body_string("stale"))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-peer"))
            .respond_with(ResponseTemplate::new(401).set_body_string("peer token revoked"))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-fresh"))
            .respond_with(RpcResult::new(
                json!({"content": [{"type": "text", "text": "authed"}]}),
            ))
            .with_priority(2)
            .mount(&server)
            .await;

        let endpoint = format!("{base}/token");
        let store = MemoryStore::new(Some(OAuthCredential {
            resource: format!("{base}/mcp"),
            client_auth: Default::default(),
            credential_id: "cred-test".into(),
            token_endpoint: endpoint.clone(),
            client_id: "client-1".into(),
            token: OAuthToken {
                access_token: "at-peer".into(),
                refresh_token: Some("rt-peer".into()),
                expires_at: None, // no expires_in: bearer() cannot see staleness up front
                scope: None,
            },
        }));
        let session = Arc::new(OAuthSession::new(
            crate::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint,
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-old".into(),
                    refresh_token: Some("rt-old".into()),
                    expires_at: None,
                    scope: None,
                },
                resource: format!("{base}/mcp"),
            },
            Some(Arc::new(store.clone()) as Arc<dyn TokenStore>),
            Box::new(|_| {}),
        ));
        let client = client_with_oauth(
            format!("{base}/mcp"),
            BTreeMap::new(),
            Some(session.clone()),
        );

        let out = client.call_tool("echo", &json!({})).await.unwrap();
        assert_eq!(out, "authed");
        assert!(!session.needs_relogin());
        let stored = store.stored().unwrap();
        assert_eq!(stored.token.access_token, "at-fresh");
        assert_eq!(stored.token.refresh_token.as_deref(), Some("rt-fresh"));
        server.verify().await;
    }

    /// Answers 401 only after the test releases it, so a refresh can be made to
    /// finish between the first cancellation POST and its rejection without a
    /// timing race.
    struct HeldRejection {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl Respond for HeldRejection {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            if let Some(started) = self.started.lock().unwrap().take() {
                let _ = started.send(());
            }
            if let Some(release) = self.release.lock().unwrap().take() {
                let _ = release.recv();
            }
            ResponseTemplate::new(401)
        }
    }

    /// Poll the mock server until a cancellation notification shows up.
    async fn await_cancel(server: &MockServer) -> Request {
        for _ in 0..300 {
            let requests = server.received_requests().await.unwrap_or_default();
            if let Some(request) = requests.into_iter().find(|request| {
                serde_json::from_slice::<Value>(&request.body)
                    .map(|body| body["method"] == "notifications/cancelled")
                    .unwrap_or(false)
            }) {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no cancellation notification received");
    }

    /// Poll until a cancellation notification carrying `bearer` shows up.
    async fn await_cancel_with_bearer(server: &MockServer, bearer: &str) -> Request {
        for _ in 0..300 {
            let requests = server.received_requests().await.unwrap_or_default();
            if let Some(request) = requests.into_iter().find(|request| {
                let cancel = serde_json::from_slice::<Value>(&request.body)
                    .map(|body| body["method"] == "notifications/cancelled")
                    .unwrap_or(false);
                cancel
                    && request
                        .headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        == Some(bearer)
            }) {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no cancellation with {bearer}");
    }

    async fn no_cancel_notification(server: &MockServer) -> bool {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .all(|request| {
                serde_json::from_slice::<Value>(&request.body)
                    .map(|body| body["method"] != "notifications/cancelled")
                    .unwrap_or(true)
            })
    }

    /// Dropping the caller's future (Esc, a parent deadline) POSTs a
    /// cancellation for that request id, carrying the session, protocol and
    /// bearer the request used, and a reason that says the client gave up.
    #[tokio::test]
    async fn abandoned_request_posts_cancelled_notification_with_its_headers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .respond_with(ResponseTemplate::new(202).set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(
                json!({"method": "notifications/cancelled"}),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;

        let session = std::sync::Arc::new(OAuthSession::new(
            crate::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: format!("{}/token", server.uri()),
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-cancel".into(),
                    refresh_token: None,
                    expires_at: None,
                    scope: None,
                },
                resource: format!("{}/mcp", server.uri()),
            },
            None,
            Box::new(|_| {}),
        ));
        let transport =
            HttpTransport::with_retry(server.uri(), BTreeMap::new(), Some(session), Vec::new())
                .unwrap();
        *transport.session_id.lock().unwrap() = Some("sess-9".into());
        *transport.protocol_version.lock().unwrap() = Some("2025-06-18".into());
        let call = transport.request(
            "tools/call",
            json!({"name": "slow", "arguments": {}}),
            Duration::from_secs(60),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), call)
                .await
                .is_err(),
            "the call must still be waiting when the caller is dropped"
        );

        let cancel = await_cancel(&server).await;
        let body: Value = serde_json::from_slice(&cancel.body).unwrap();
        assert_eq!(body["method"], "notifications/cancelled");
        assert_eq!(body["params"]["requestId"], 1);
        assert_eq!(body["params"]["reason"], "request cancelled by the client");
        assert_eq!(
            cancel
                .headers
                .get("mcp-session-id")
                .and_then(|value| value.to_str().ok()),
            Some("sess-9")
        );
        assert_eq!(
            cancel
                .headers
                .get("mcp-protocol-version")
                .and_then(|value| value.to_str().ok()),
            Some("2025-06-18")
        );
        assert_eq!(
            cancel
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer at-cancel")
        );
    }

    /// A request deadline also cancels server-side work, with a reason that
    /// names the timeout — and the caller is not held up while the detached
    /// cancellation POST is still trying to reach a stalled server.
    #[tokio::test]
    async fn timed_out_request_posts_cancelled_notification_without_blocking_the_caller() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(202).set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;

        let transport =
            HttpTransport::with_retry(server.uri(), BTreeMap::new(), None, Vec::new()).unwrap();
        let started = std::time::Instant::now();
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            transport.request("tools/call", json!({}), Duration::from_millis(50)),
        )
        .await
        .expect("the caller must not wait for the cancellation POST")
        .unwrap_err();
        assert!(error.to_string().contains("no response"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(1));

        let cancel = await_cancel(&server).await;
        let body: Value = serde_json::from_slice(&cancel.body).unwrap();
        assert_eq!(body["params"]["requestId"], 1);
        assert_eq!(body["params"]["reason"], "request timed out");
    }

    /// `initialize` must never be cancelled.
    #[tokio::test]
    async fn abandoned_initialize_posts_no_cancelled_notification() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(202).set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;

        let transport =
            HttpTransport::with_retry(server.uri(), BTreeMap::new(), None, Vec::new()).unwrap();
        let init = transport.request("initialize", json!({}), Duration::from_secs(60));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), init)
                .await
                .is_err()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(no_cancel_notification(&server).await);
    }

    /// A call that completes normally leaves nothing to cancel.
    #[tokio::test]
    async fn completed_http_call_posts_no_cancelled_notification() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(RpcResult::new(
                json!({"content": [{"type": "text", "text": "ok"}]}),
            ))
            .mount(&server)
            .await;

        let client = client(server.uri(), BTreeMap::new());
        assert_eq!(client.call_tool("echo", &json!({})).await.unwrap(), "ok");
        // Give a (regressed) detached cancellation a chance to reach the server.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(no_cancel_notification(&server).await);
    }

    /// A long call can outlive the token it was sent with. The rejection of the
    /// old bearer is held until a refresh finishes, proving the fallback reads
    /// the token after the 401 instead of snapshotting it at drop time.
    #[tokio::test]
    async fn cancelled_request_uses_a_refresh_that_finishes_during_the_401() {
        let server = MockServer::start().await;
        let token_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-new",
                "refresh_token": "rt-new",
                "expires_in": 3600,
            })))
            .expect(1)
            .mount(&token_server)
            .await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        // The old bearer was rotated: a cancellation with it is rejected, so
        // the client retries once with the session's current token.
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .and(body_partial_json(
                json!({"method": "notifications/cancelled"}),
            ))
            .respond_with(HeldRejection {
                started: std::sync::Mutex::new(Some(started_tx)),
                release: std::sync::Mutex::new(Some(release_rx)),
            })
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .respond_with(ResponseTemplate::new(202).set_delay(Duration::from_secs(30)))
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-new"))
            .and(body_partial_json(
                json!({"method": "notifications/cancelled"}),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;

        let session = std::sync::Arc::new(OAuthSession::new(
            crate::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: format!("{}/token", token_server.uri()),
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-old".into(),
                    refresh_token: Some("rt-old".into()),
                    expires_at: None,
                    scope: None,
                },
                resource: format!("{}/mcp", server.uri()),
            },
            None,
            Box::new(|_| {}),
        ));
        let transport = HttpTransport::with_retry(
            format!("{}/mcp", server.uri()),
            BTreeMap::new(),
            Some(session.clone()),
            Vec::new(),
        )
        .unwrap();
        let mut call = transport.request("tools/call", json!({}), Duration::from_secs(60));
        let early = tokio::time::timeout(Duration::from_millis(100), call.as_mut()).await;
        assert!(
            early.is_err(),
            "the call must still be in flight: {early:?}"
        );
        // Abandon the call and wait until its old-token cancellation is being
        // held; only then rotate the token and let the 401 through.
        drop(call);
        tokio::time::timeout(Duration::from_secs(2), started_rx)
            .await
            .expect("the first cancellation must be attempted")
            .unwrap();
        session.refresh_after_401("at-old").await.unwrap();
        release_tx.send(()).unwrap();

        let cancel = await_cancel_with_bearer(&server, "Bearer at-new").await;
        let body: Value = serde_json::from_slice(&cancel.body).unwrap();
        assert_eq!(body["params"]["requestId"], 1);
    }

    /// Re-logging in to another account replaces the session credential while
    /// an old call is in flight. The MCP session still belongs to the old
    /// account, so the cancellation keeps the bearer that call was sent with
    /// instead of mixing the new token with the old session id.
    #[tokio::test]
    async fn cancelled_request_keeps_its_bearer_across_an_account_switch() {
        use crate::oauth::OAuthCredential;
        use crate::oauth::TokenStore;
        use crate::oauth::test_store::MemoryStore;

        let server = MockServer::start().await;
        let base = server.uri();
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .and(body_partial_json(json!({"method": "tools/call"})))
            .respond_with(ResponseTemplate::new(202).set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .and(body_partial_json(
                json!({"method": "notifications/cancelled"}),
            ))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-other"))
            .and(body_partial_json(
                json!({"method": "notifications/cancelled"}),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;

        let endpoint = format!("{base}/token");
        let store = MemoryStore::new(Some(OAuthCredential {
            resource: format!("{base}/mcp"),
            client_auth: Default::default(),
            credential_id: "cred-other".into(),
            token_endpoint: endpoint.clone(),
            client_id: "client-1".into(),
            token: OAuthToken {
                access_token: "at-other".into(),
                refresh_token: Some("rt-other".into()),
                expires_at: None,
                scope: None,
            },
        }));
        let session = std::sync::Arc::new(OAuthSession::new(
            crate::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint,
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-old".into(),
                    refresh_token: Some("rt-old".into()),
                    expires_at: None,
                    scope: None,
                },
                resource: format!("{base}/mcp"),
            },
            Some(std::sync::Arc::new(store) as std::sync::Arc<dyn TokenStore>),
            Box::new(|_| {}),
        ));
        let transport = HttpTransport::with_retry(
            format!("{base}/mcp"),
            BTreeMap::new(),
            Some(session.clone()),
            Vec::new(),
        )
        .unwrap();
        let mut call = transport.request("tools/call", json!({}), Duration::from_secs(60));
        let early = tokio::time::timeout(Duration::from_millis(100), call.as_mut()).await;
        assert!(
            early.is_err(),
            "the call must still be in flight: {early:?}"
        );
        // A fresh login lands in the store and is adopted as a new credential.
        session.refresh_after_401("at-old").await.unwrap();
        drop(call);

        // The old bearer is tried (and rejected), but the adopted credential
        // has a different identity, so the fallback is not attempted at all.
        await_cancel_with_bearer(&server, "Bearer at-old").await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let requests = server.received_requests().await.unwrap_or_default();
        assert!(
            requests.iter().all(|request| {
                let cancel = serde_json::from_slice::<Value>(&request.body)
                    .map(|body| body["method"] == "notifications/cancelled")
                    .unwrap_or(false);
                !cancel
                    || request
                        .headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        != Some("Bearer at-other")
            }),
            "a switched-account token must not cancel with the old session id"
        );
    }

    /// Another process refreshed the same account and wrote the store. The
    /// token the request used may now be expired, so a rejected (401) first
    /// attempt retries with the adopted token instead of losing the cancel.
    #[tokio::test]
    async fn cancelled_request_falls_back_to_a_peer_refreshed_token() {
        use crate::oauth::OAuthCredential;
        use crate::oauth::TokenStore;
        use crate::oauth::test_store::MemoryStore;

        let server = MockServer::start().await;
        let base = server.uri();
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .and(body_partial_json(
                json!({"method": "notifications/cancelled"}),
            ))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-old"))
            .respond_with(ResponseTemplate::new(202).set_delay(Duration::from_secs(30)))
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .and(header("authorization", "Bearer at-peer"))
            .and(body_partial_json(
                json!({"method": "notifications/cancelled"}),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;

        let endpoint = format!("{base}/token");
        let store = MemoryStore::new(Some(OAuthCredential {
            resource: format!("{base}/mcp"),
            client_auth: Default::default(),
            credential_id: "cred-test".into(),
            token_endpoint: endpoint.clone(),
            client_id: "client-1".into(),
            token: OAuthToken {
                access_token: "at-peer".into(),
                refresh_token: Some("rt-peer".into()),
                expires_at: None,
                scope: None,
            },
        }));
        let session = std::sync::Arc::new(OAuthSession::new(
            crate::oauth::OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint,
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: OAuthToken {
                    access_token: "at-old".into(),
                    refresh_token: Some("rt-old".into()),
                    expires_at: None,
                    scope: None,
                },
                resource: format!("{base}/mcp"),
            },
            Some(std::sync::Arc::new(store) as std::sync::Arc<dyn TokenStore>),
            Box::new(|_| {}),
        ));
        let transport = HttpTransport::with_retry(
            format!("{base}/mcp"),
            BTreeMap::new(),
            Some(session.clone()),
            Vec::new(),
        )
        .unwrap();
        let mut call = transport.request("tools/call", json!({}), Duration::from_secs(60));
        let early = tokio::time::timeout(Duration::from_millis(100), call.as_mut()).await;
        assert!(
            early.is_err(),
            "the call must still be in flight: {early:?}"
        );
        session.refresh_after_401("at-old").await.unwrap();
        drop(call);

        let cancel = await_cancel_with_bearer(&server, "Bearer at-peer").await;
        let body: Value = serde_json::from_slice(&cancel.body).unwrap();
        assert_eq!(body["params"]["requestId"], 1);
    }
}
