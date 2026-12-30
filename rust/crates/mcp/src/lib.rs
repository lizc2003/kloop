//! kloop-mcp — MCP client speaking JSON-RPC 2.0 over one of two transports:
//! a child process's stdio (newline-delimited JSON, one object per line — NOT
//! LSP-style Content-Length framing) or streamable HTTP (one POST per request,
//! replies as `application/json` or a short-lived `text/event-stream`, with
//! `Mcp-Session-Id` sessions; plan 34). Servers that dropped the `initialize`
//! handshake (spec 2026-07-28) are spoken to without one; see `modern.rs`.
//!
//! This crate speaks the wire protocol only. Tool naming (`{server}__{tool}`),
//! config, secret resolution, and the `ToolSource` adapter live in the CLI;
//! core never depends on this crate.

mod error_body;
mod http;
mod modern;
pub mod oauth;
mod render;
mod sse;
mod stdio;

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use base64::Engine;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;

use crate::modern::ParamHeader;
use crate::modern::ResultKind;
use crate::oauth::OAuthSession;
use crate::stdio::StdioTransport;

pub use crate::render::content_blocks;
pub use crate::render::content_blocks_validated;
pub use crate::render::render_result;

/// Sent in `initialize`, which is always tried first. Servers negotiate back
/// the version they support; this client accepts whatever comes back
/// (minimal-client stance).
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// `npx -y ...` servers re-resolve against the registry on every start —
/// 13s cold-ish starts measured in the wild. 30s matches both reference
/// implementations' startup timeouts.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// tools/list can be slower on servers that generate schemas lazily.
pub(crate) const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// Matches the built-in bash tool's default budget.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Descriptions from OpenAPI-generated servers have been seen at 15-60KB;
/// cap them before they land in every sampling request (cc uses the same
/// limit).
const MAX_DESCRIPTION_CHARS: usize = 2048;
/// `initialize.instructions` is server-authored prose that rides the model
/// context. Cap it so one chatty server cannot crowd out the tool catalog.
const MAX_INSTRUCTIONS_BYTES: usize = 4 * 1024;
const INSTRUCTIONS_TRUNCATION_MARKER: &str = "\n…[instructions truncated]";
const MAX_LIST_PAGES: usize = 20;
const MAX_LIST_ITEMS: usize = 10_000;
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_WIRE_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CALL_CONTENTS: usize = 256;
const MAX_CALL_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_READ_CONTENTS: usize = 256;
const MAX_READ_BYTES: usize = 4 * 1024 * 1024;

/// Characters that render as nothing or reorder surrounding text: C0/C1
/// controls, zero-width spaces/joiners, bidi embeddings/overrides/isolates,
/// and the BOM. Shared by every place that scrubs server-authored text so the
/// three call sites cannot drift apart.
pub fn is_invisible_or_bidi(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

/// Media types the models accept as image blocks (Anthropic's set). A server
/// image with any other mime stays text: a bad block would fail the whole
/// request, so degrade rather than risk it.
pub fn is_supported_image_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Advisory tool annotations from `tools/list`. Only the hints kloop can act
/// on or display are kept: a missing value, a non-boolean value, or any other
/// annotation (including the server's own display title) is ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolAnnotations {
    pub read_only: Option<bool>,
    pub destructive: Option<bool>,
    pub open_world: Option<bool>,
}

impl ToolAnnotations {
    fn parse(value: &Value) -> Self {
        let annotations = value.as_object();
        let hint = |key: &str| {
            annotations
                .and_then(|annotations| annotations.get(key))
                .and_then(Value::as_bool)
        };
        Self {
            read_only: hint("readOnlyHint"),
            destructive: hint("destructiveHint"),
            open_world: hint("openWorldHint"),
        }
    }
}

/// One `tools/list` entry: the provider-facing definition plus the server's
/// advisory annotations. Annotations never reach a provider request; the CLI
/// catalog consumes them for approval display and the opt-in read-only path.
#[derive(Clone, Debug, PartialEq)]
pub struct McpToolDefinition {
    pub def: kloop_protocol::ToolDef,
    pub annotations: ToolAnnotations,
    /// Why this definition may not be offered at all. The catalog owner drops
    /// the tool and reports the reason.
    pub invalid: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpServerCapabilities {
    pub tools: bool,
    pub tools_list_changed: bool,
    pub resources: bool,
    pub resources_list_changed: bool,
    pub directory_read: bool,
    /// The server's own usage instructions, sanitized and bounded. Untrusted: callers render it with the tools, never in the
    /// system prompt. A non-string `instructions` value is ignored.
    pub instructions: Option<String>,
}

impl McpServerCapabilities {
    /// `initialize` and `server/discover` results share these two fields.
    fn from_result(result: &Value) -> Self {
        let capabilities = &result["capabilities"];
        McpServerCapabilities {
            tools: !capabilities["tools"].is_null(),
            tools_list_changed: capabilities["tools"]["listChanged"]
                .as_bool()
                .unwrap_or(false),
            resources: !capabilities["resources"].is_null(),
            resources_list_changed: capabilities["resources"]["listChanged"]
                .as_bool()
                .unwrap_or(false),
            directory_read:
                capabilities["extensions"]["io.modelcontextprotocol/skills"]["directoryRead"]
                    .as_bool()
                    .unwrap_or(false),
            instructions: sanitize_instructions(&result["instructions"]),
        }
    }
}

/// Keep `instructions` usable as one model-visible paragraph: only strings,
/// no control or bidirectional-override characters (newlines and tabs stay),
/// trimmed, and capped on a character boundary. The handshake never fails
/// because of this field.
fn sanitize_instructions(value: &Value) -> Option<String> {
    let raw = value.as_str()?;
    let mut clean = String::with_capacity(raw.len().min(MAX_INSTRUCTIONS_BYTES));
    for character in raw.chars() {
        if character == '\n' || character == '\t' || !is_invisible_or_bidi(character) {
            clean.push(character);
        }
    }
    let clean = clean.trim();
    if clean.is_empty() {
        return None;
    }
    if clean.len() <= MAX_INSTRUCTIONS_BYTES {
        return Some(clean.to_string());
    }
    let budget = MAX_INSTRUCTIONS_BYTES - INSTRUCTIONS_TRUNCATION_MARKER.len();
    let end = clean.floor_char_boundary(budget);
    Some(format!("{}{INSTRUCTIONS_TRUNCATION_MARKER}", &clean[..end]))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpNotification {
    ToolsListChanged,
    ResourcesListChanged,
    ResourceUpdated { uri: String },
}

/// A bounded, secret-free transport health snapshot. Persistent failures use the
/// `state` axis; catalog revalidation and auth recovery increment independent
/// revisions so coalesced watch updates cannot lose either edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpTransportHealth {
    pub state: McpTransportState,
    /// The tool catalog must be listed again: a re-established HTTP session, or
    /// a server that rejected the headers built from the current definitions.
    pub catalog_revision: u64,
    pub authentication_revision: u64,
}

impl McpTransportHealth {
    fn healthy() -> Self {
        Self {
            state: McpTransportState::Healthy,
            catalog_revision: 0,
            authentication_revision: 0,
        }
    }

    fn is_closed(self) -> bool {
        matches!(self.state, McpTransportState::Closed(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpTransportState {
    Healthy,
    Degraded(McpTransportFailure),
    Closed(McpTransportFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpTransportFailure {
    RequestTimeout,
    WriteFailed,
    ConnectionEof,
    ReadFailed,
    MessageTooLarge,
    ExplicitShutdown,
}

impl McpNotification {
    fn from_message(message: &Value) -> Option<Self> {
        match message["method"].as_str()? {
            "notifications/tools/list_changed" => Some(McpNotification::ToolsListChanged),
            "notifications/resources/list_changed" => Some(McpNotification::ResourcesListChanged),
            "notifications/resources/updated" => Some(McpNotification::ResourceUpdated {
                uri: message["params"]["uri"].as_str()?.to_string(),
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    pub description: Option<String>,
    pub mime_type: Option<String>,
    pub raw: Value,
}

impl McpResource {
    fn parse(value: &Value) -> Result<Self> {
        Ok(McpResource {
            uri: value["uri"]
                .as_str()
                .context("resource entry has no uri")?
                .to_string(),
            name: value["name"]
                .as_str()
                .context("resource entry has no name")?
                .to_string(),
            description: value["description"].as_str().map(str::to_string),
            mime_type: value["mimeType"].as_str().map(str::to_string),
            raw: value.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpResourceContent {
    pub uri: String,
    pub mime_type: Option<String>,
    pub text: Option<String>,
    pub blob: Option<String>,
    pub raw: Value,
}

impl McpResourceContent {
    fn parse(value: &Value) -> Result<Self> {
        let text = value["text"].as_str().map(str::to_string);
        let blob = value["blob"].as_str().map(str::to_string);
        if let Some(blob) = &blob {
            base64::engine::general_purpose::STANDARD
                .decode(blob)
                .context("resource content blob is not valid base64")?;
        }
        if text.is_none() && blob.is_none() {
            bail!("resource content has neither text nor blob");
        }
        Ok(McpResourceContent {
            uri: value["uri"]
                .as_str()
                .context("resource content has no uri")?
                .to_string(),
            mime_type: value["mimeType"].as_str().map(str::to_string),
            text,
            blob,
            raw: value.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpReadResourceResult {
    pub contents: Vec<McpResourceContent>,
    pub raw: Value,
}

#[derive(Debug)]
pub struct McpRpcError {
    pub code: i64,
    pub message: String,
}

impl McpRpcError {
    /// Build from a JSON-RPC `error` object. Shared by both transports so the
    /// fallbacks for a missing/non-integer `code` and missing `message` cannot
    /// drift apart.
    pub(crate) fn from_value(error: &Value) -> Self {
        Self {
            code: error["code"].as_i64().unwrap_or(0),
            message: error["message"].as_str().unwrap_or("unknown").to_string(),
        }
    }
}

impl std::fmt::Display for McpRpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "mcp error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for McpRpcError {}

pub(crate) fn is_method_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<McpRpcError>()
        .is_some_and(|error| error.code == -32601)
}

/// A non-success HTTP status, with the bounded and redacted reply as text.
#[derive(Debug)]
pub(crate) struct McpHttpStatusError {
    pub(crate) status: u16,
    pub(crate) message: String,
}

impl std::fmt::Display for McpHttpStatusError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for McpHttpStatusError {}

/// The server rejected a call because the headers built from our copy of the
/// tool definition do not match its own. The request is not replayed: the
/// transport asks for a new catalog instead.
#[derive(Debug)]
pub struct McpCatalogOutdated {
    pub message: String,
    /// The rejected request continued a call the server had already begun, so
    /// only this round is known not to have run.
    pub continued: bool,
}

impl std::fmt::Display for McpCatalogOutdated {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (outcome, advice) = if self.continued {
            (
                "the call had already begun and may have taken effect",
                "check what it did, and look the tool up again before calling it",
            )
        } else {
            (
                "the call did not run",
                "look the tool up again before retrying",
            )
        };
        write!(
            formatter,
            "the MCP server rejected the headers built from this tool's definition ({}); \
             {outcome}. The tool catalog is being listed again: {advice}",
            self.message
        )
    }
}

impl std::error::Error for McpCatalogOutdated {}

pub(crate) fn client_info() -> Value {
    json!({"name": "kloop", "version": env!("CARGO_PKG_VERSION")})
}

/// Build a JSON-RPC notification body. Shared by both transports' `notify`.
pub(crate) fn rpc_notification(method: &str, params: Option<Value>) -> Value {
    match params {
        Some(params) => json!({"jsonrpc": "2.0", "method": method, "params": params}),
        None => json!({"jsonrpc": "2.0", "method": method}),
    }
}

/// One tool call or resource read failed by itself: the MCP `isError` flag, a
/// server that wants input kloop cannot give, or an argument that cannot be
/// sent. Not evidence that the server or its transport is unhealthy.
#[derive(Debug)]
pub struct McpToolCallError {
    pub message: String,
}

impl std::fmt::Display for McpToolCallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for McpToolCallError {}

/// The HTTP transport established a new MCP session. The original operation was
/// not replayed because the new capability/catalog must be revalidated first.
#[derive(Clone, Debug)]
pub struct McpSessionReinitialized {
    pub capabilities: McpServerCapabilities,
}

impl std::fmt::Display for McpSessionReinitialized {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "MCP HTTP session was reinitialized; revalidate the server catalog before retrying",
        )
    }
}

impl std::error::Error for McpSessionReinitialized {}

/// A request was rejected for authentication. This contains no response body,
/// endpoint, header or credential data.
#[derive(Debug)]
pub struct McpAuthenticationError;

impl std::fmt::Display for McpAuthenticationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MCP authentication was rejected; authenticate before retrying")
    }
}

impl std::error::Error for McpAuthenticationError {}

/// A parsed JSON-RPC response plus the raw byte count of the wire message it
/// came from. Pagination and the tool-result budget need a size, but
/// re-serializing an already-validated reply costs another full copy; the
/// transport records the bytes it actually read instead.
#[derive(Clone, Debug)]
pub(crate) struct WireMessage {
    value: Value,
    wire_bytes: usize,
}

impl WireMessage {
    fn new(value: Value, wire_bytes: usize) -> Self {
        Self { value, wire_bytes }
    }
}

impl std::ops::Deref for WireMessage {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.value
    }
}

impl std::ops::DerefMut for WireMessage {
    fn deref_mut(&mut self) -> &mut Value {
        &mut self.value
    }
}

impl PartialEq<Value> for WireMessage {
    fn eq(&self, other: &Value) -> bool {
        &self.value == other
    }
}

/// A JSON-RPC message channel under [`McpClient`]: send a request and await its
/// response, or fire a notification. Stdio (a persistent read loop keyed by id)
/// and streamable HTTP (one POST per request) both implement it, so the
/// protocol layer — handshake, pagination, tools/call, content blocks — stays
/// transport-agnostic.
pub(crate) trait Transport: Send + Sync {
    fn request<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WireMessage>> + Send + 'a>>;

    /// A request of the handshake-free protocol; `params` already carries its
    /// `_meta`. Only HTTP frames it differently.
    fn request_modern<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        _param_headers: &'a [(String, String)],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WireMessage>> + Send + 'a>> {
        self.request(method, params, timeout)
    }

    /// The capabilities of the current session, once it is not the first one.
    fn recovered_capabilities(&self) -> Option<McpServerCapabilities> {
        None
    }

    /// Whether tool parameters can be repeated as headers. Without headers the
    /// annotations asking for it are ignored, as the spec allows.
    fn has_headers(&self) -> bool {
        false
    }

    fn subscribe(&self) -> Option<tokio::sync::broadcast::Receiver<McpNotification>> {
        None
    }

    fn tool_catalog_revision(&self) -> u64 {
        0
    }

    fn subscribe_tool_catalog(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }

    fn subscribe_health(&self) -> Option<tokio::sync::watch::Receiver<McpTransportHealth>> {
        None
    }

    fn notify<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

    fn abort(&self) {}

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

/// One connected MCP server. All methods take `&self`; concurrent calls are
/// multiplexed by the transport. Dropping the client tears the transport down
/// (stdio terminates the child's whole process tree and stops the reader task).
pub struct McpClient {
    transport: Box<dyn Transport>,
    capabilities: Mutex<McpServerCapabilities>,
    /// Set once the server turned out to have no handshake; holds for the
    /// lifetime of this connection.
    modern: AtomicBool,
    /// Parameters to repeat as headers, per raw tool name, from the last
    /// complete `tools/list`. Empty for handshake servers and over stdio.
    param_headers: Mutex<HashMap<String, Vec<ParamHeader>>>,
}

impl McpClient {
    /// Spawn `command` (argv; `env` is merged on top of the inherited
    /// environment) and speak MCP over its stdio. stderr goes to null: the
    /// TUI owns the terminal, and a chatty server would corrupt it.
    pub fn spawn(command: &[String], env: &BTreeMap<String, String>) -> Result<Self> {
        Ok(Self::from_transport(Box::new(StdioTransport::spawn(
            command, env,
        )?)))
    }

    /// Wire the client over any byte streams — the testing seam (duplex
    /// pipes in-process) and the guts of [`McpClient::spawn`].
    pub fn over(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
        child: Option<kloop_process_spawn::ProcessTreeChild>,
    ) -> Self {
        Self::from_transport(Box::new(StdioTransport::over(reader, writer, child)))
    }

    /// Speak MCP to a remote server over streamable HTTP. `headers` are extra
    /// static request headers (custom headers, or a static `Authorization:
    /// Bearer …` — the CLI resolves any secrets before they reach here).
    /// `oauth`, when present, injects (and refreshes) the bearer per request
    /// instead — the two auth modes are mutually exclusive by construction.
    /// Fails only if a header name/value is malformed.
    pub fn http(
        url: String,
        headers: BTreeMap<String, String>,
        oauth: Option<Arc<OAuthSession>>,
    ) -> Result<Self> {
        Ok(Self::from_transport(Box::new(http::HttpTransport::new(
            url, headers, oauth,
        )?)))
    }

    /// Wrap a pre-built transport. The HTTP module's tests also use it to
    /// inject a fast retry schedule.
    pub(crate) fn from_transport(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            capabilities: Mutex::new(McpServerCapabilities::default()),
            modern: AtomicBool::new(false),
            param_headers: Mutex::new(HashMap::new()),
        }
    }

    /// Connect: `initialize`, then the REQUIRED `notifications/initialized`
    /// (strict servers refuse further requests without it). A server that
    /// rejects `initialize` itself may have dropped the handshake, so it is
    /// asked once more the new way; if that fails too, the handshake error is
    /// the one reported.
    ///
    /// The spec suggests probing stdio servers the other way round. Some
    /// handshake servers never answer an unknown request, and that silence
    /// cannot be told from a slow `npx` start, so existing servers keep the
    /// exact sequence they always got.
    pub async fn initialize(&self) -> Result<McpServerCapabilities> {
        let handshake = self
            .transport
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": client_info(),
                }),
                HANDSHAKE_TIMEOUT,
            )
            .await;
        let (result, modern) = match handshake {
            Ok(result) => (result, false),
            Err(error) if modern::may_lack_handshake(&error) => match self.discover().await {
                Ok(result) => (result, true),
                Err(_) => return Err(error.context("mcp initialize failed")),
            },
            Err(error) => return Err(error.context("mcp initialize failed")),
        };
        let capabilities = McpServerCapabilities::from_result(&result);
        *self.capabilities.lock().unwrap() = capabilities.clone();
        self.modern.store(modern, Ordering::Release);
        if !modern {
            self.transport
                .notify("notifications/initialized", None)
                .await?;
        }
        Ok(capabilities)
    }

    async fn discover(&self) -> Result<WireMessage> {
        let result = self
            .request_modern("server/discover", json!({}), &[], HANDSHAKE_TIMEOUT)
            .await?;
        if !modern::supports_version(&result) {
            bail!(
                "the server does not support MCP {}",
                modern::PROTOCOL_VERSION
            );
        }
        Ok(result)
    }

    fn is_modern(&self) -> bool {
        self.modern.load(Ordering::Acquire)
    }

    /// One request in whichever protocol this connection settled on.
    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<WireMessage> {
        if self.is_modern() {
            self.request_modern(method, params, &[], timeout).await
        } else {
            self.transport.request(method, params, timeout).await
        }
    }

    /// One handshake-free request, followed through until the server gives a
    /// final result. Each round is a new request with its own id and deadline.
    async fn request_modern(
        &self,
        method: &str,
        params: Value,
        param_headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<WireMessage> {
        let mut params = modern::with_meta(params);
        for round in 0..=modern::MAX_STATE_RETRIES {
            let result = self
                .transport
                .request_modern(method, params.clone(), param_headers, timeout)
                .await
                .map_err(|error| match error.downcast::<McpCatalogOutdated>() {
                    Ok(outdated) => anyhow::Error::new(McpCatalogOutdated {
                        continued: round > 0,
                        ..outdated
                    }),
                    Err(error) => error,
                })?;
            match modern::result_kind(method, &result)? {
                ResultKind::Complete => return Ok(result),
                ResultKind::Continue(state) => params["requestState"] = Value::String(state),
            }
        }
        Err(anyhow::Error::new(McpToolCallError {
            message: format!(
                "the MCP server kept asking to continue this request; gave up after {} retries. \
                 It may already have taken effect",
                modern::MAX_STATE_RETRIES
            ),
        }))
    }

    /// What the server declared last: a recovered session replaces the answer
    /// of the first handshake.
    pub fn capabilities(&self) -> McpServerCapabilities {
        self.transport
            .recovered_capabilities()
            .unwrap_or_else(|| self.capabilities.lock().unwrap().clone())
    }

    pub fn subscribe_notifications(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<McpNotification>> {
        self.transport.subscribe()
    }

    /// 已由 transport 收到的工具目录变更版本，独立于刷新任务的消费进度。
    pub fn tool_catalog_revision(&self) -> u64 {
        self.transport.tool_catalog_revision()
    }

    /// `None` when no catalog change can arrive: over HTTP, and from a
    /// handshake-free server, which only announces changes to clients that
    /// subscribe (kloop does not).
    pub fn subscribe_tool_catalog(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        if self.is_modern() {
            return None;
        }
        self.transport.subscribe_tool_catalog()
    }

    pub fn subscribe_health(&self) -> Option<tokio::sync::watch::Receiver<McpTransportHealth>> {
        self.transport.subscribe_health()
    }

    /// Stop transport-owned tasks and child processes without waiting. The
    /// lifecycle owner uses this as its synchronous Drop fallback.
    pub fn abort(&self) {
        self.transport.abort();
    }

    /// Explicit transport shutdown. Stdio closes its reader, fails pending
    /// requests and reaps the child; request-scoped HTTP has nothing persistent.
    pub async fn shutdown(&self) {
        self.transport.shutdown().await;
    }

    /// Full tool list (follows `nextCursor` pagination). Names are the raw
    /// server-side names — namespacing is the caller's concern. The
    /// inputSchema passes through verbatim as the ToolDef schema; annotations
    /// ride alongside it and never enter the definition. A server that declares
    /// no tools may refuse the method; it simply has none (its resources still
    /// count).
    pub async fn list_tools(&self) -> Result<Vec<McpToolDefinition>> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();
        let mut total_bytes = 0;
        let wants_headers = self.is_modern() && self.transport.has_headers();
        let mut param_headers = HashMap::new();
        for _ in 0..MAX_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let result = match self.request("tools/list", params, LIST_TIMEOUT).await {
                Err(error) if !self.capabilities().tools && is_method_not_found(&error) => {
                    return Ok(Vec::new());
                }
                result => result?,
            };
            let listed = result["tools"]
                .as_array()
                .context("tools/list result has no tools array")?;
            total_bytes += result.wire_bytes;
            if total_bytes > MAX_LIST_BYTES || tools.len() + listed.len() > MAX_LIST_ITEMS {
                bail!("tools/list result exceeds the tool catalog budget");
            }
            for tool in listed {
                let name = tool["name"]
                    .as_str()
                    .context("tools/list entry has no name")?;
                let description: String = tool["description"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(MAX_DESCRIPTION_CHARS)
                    .collect();
                let schema = match &tool["inputSchema"] {
                    Value::Null => json!({"type": "object"}),
                    other => other.clone(),
                };
                let mut invalid = None;
                if wants_headers {
                    match modern::param_headers(&schema) {
                        // The catalog keeps the first of two equal names.
                        Ok(headers) => {
                            param_headers.entry(name.to_string()).or_insert(headers);
                        }
                        Err(reason) => invalid = Some(reason),
                    }
                }
                tools.push(McpToolDefinition {
                    def: kloop_protocol::ToolDef {
                        name: name.to_string(),
                        description,
                        schema,
                    },
                    annotations: ToolAnnotations::parse(&tool["annotations"]),
                    invalid,
                });
            }
            let Some(next) = result["nextCursor"].as_str() else {
                *self.param_headers.lock().unwrap() = param_headers;
                return Ok(tools);
            };
            if !seen_cursors.insert(next.to_string()) {
                bail!("tools/list repeated nextCursor '{next}'");
            }
            cursor = Some(next.to_string());
        }
        bail!("tools/list exceeds the {MAX_LIST_PAGES}-page limit")
    }

    async fn list_resources_method(
        &self,
        method: &str,
        base_params: &Value,
    ) -> Result<Vec<McpResource>> {
        let mut resources = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();
        let mut total_bytes = 0;
        for _ in 0..MAX_LIST_PAGES {
            let mut params = base_params.clone();
            let params_object = params
                .as_object_mut()
                .context("resource list params must be an object")?;
            if let Some(cursor) = &cursor {
                params_object.insert("cursor".into(), Value::String(cursor.clone()));
            }
            let result = self.request(method, params, LIST_TIMEOUT).await?;
            let listed = result["resources"]
                .as_array()
                .with_context(|| format!("{method} result has no resources array"))?;
            total_bytes += result.wire_bytes;
            if total_bytes > MAX_LIST_BYTES || resources.len() + listed.len() > MAX_LIST_ITEMS {
                bail!("{method} result exceeds the resource catalog budget");
            }
            for resource in listed {
                resources.push(McpResource::parse(resource)?);
            }
            let Some(next) = result["nextCursor"].as_str() else {
                return Ok(resources);
            };
            if !seen_cursors.insert(next.to_string()) {
                bail!("{method} repeated nextCursor '{next}'");
            }
            cursor = Some(next.to_string());
        }
        bail!("{method} exceeds the {MAX_LIST_PAGES}-page limit")
    }

    pub async fn list_resources(&self) -> Result<Vec<McpResource>> {
        self.list_resources_method("resources/list", &json!({}))
            .await
    }

    pub async fn read_resource(&self, uri: &str) -> Result<McpReadResourceResult> {
        let result = self
            .request("resources/read", json!({"uri": uri}), LIST_TIMEOUT)
            .await?;
        let listed = result["contents"]
            .as_array()
            .context("resources/read result has no contents array")?;
        if listed.len() > MAX_READ_CONTENTS || result.wire_bytes > MAX_READ_BYTES {
            bail!("resources/read result exceeds the resource content budget");
        }
        let contents = listed
            .iter()
            .map(McpResourceContent::parse)
            .collect::<Result<Vec<_>>>()?;
        Ok(McpReadResourceResult {
            contents,
            raw: result.value,
        })
    }

    pub async fn read_resource_directory(&self, uri: &str) -> Result<Vec<McpResource>> {
        self.list_resources_method("resources/directory/read", &json!({"uri": uri}))
            .await
    }

    /// One tools/call with the RAW tool name, returning the full structured
    /// `CallToolResult` (content blocks, `structuredContent`, `_meta`, …).
    /// `isError: true` (a successful JSON-RPC response marking a failed tool
    /// run) surfaces as Err with the rendered content, like a failing built-in.
    pub async fn call_tool_structured(&self, name: &str, arguments: &Value) -> Result<Value> {
        let params = json!({"name": name, "arguments": arguments});
        let result = if self.is_modern() {
            let headers = match self.param_headers.lock().unwrap().get(name) {
                Some(headers) => modern::mirrored_params(headers, arguments)?,
                None => Vec::new(),
            };
            self.request_modern("tools/call", params, &headers, CALL_TIMEOUT)
                .await?
        } else {
            self.transport
                .request("tools/call", params, CALL_TIMEOUT)
                .await?
        };
        validate_call_tool_result(&result, result.wire_bytes)?;
        if result["isError"].as_bool().unwrap_or(false) {
            return Err(anyhow::Error::new(McpToolCallError {
                message: render_result(&result),
            }));
        }
        Ok(result.value)
    }

    /// The same call flattened to the plain text a tool_result carries — the
    /// model-facing path. A program instead gets the structured result above.
    pub async fn call_tool(&self, name: &str, arguments: &Value) -> Result<String> {
        Ok(render_result(
            &self.call_tool_structured(name, arguments).await?,
        ))
    }
}

/// Decoded length of canonical standard base64 without allocating the decoded
/// bytes. Returns `None` for anything `STANDARD` would reject: wrong length,
/// non-alphabet characters, misplaced padding, or non-zero trailing bits.
fn base64_decoded_len(encoded: &str) -> Option<usize> {
    fn sextet(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let bytes = encoded.as_bytes();
    if bytes.is_empty() {
        return Some(0);
    }
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let padding = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let data_len = bytes.len() - padding;
    for &byte in &bytes[..data_len] {
        sextet(byte)?;
    }
    if padding == 2 && sextet(bytes[data_len - 1])? & 0x0F != 0 {
        return None;
    }
    if padding == 1 && sextet(bytes[data_len - 1])? & 0x03 != 0 {
        return None;
    }
    Some(bytes.len() / 4 * 3 - padding)
}

fn validate_call_tool_result(result: &Value, wire_bytes: usize) -> Result<()> {
    if wire_bytes > MAX_WIRE_MESSAGE_BYTES {
        bail!("tools/call result exceeds the tool result budget");
    }
    let content = result["content"]
        .as_array()
        .context("tools/call result has no content array")?;
    if content.len() > MAX_CALL_CONTENTS {
        bail!("tools/call result exceeds the content item budget");
    }
    for item in content {
        if item["type"] != "image" {
            continue;
        }
        let data = item["data"]
            .as_str()
            .context("tools/call image content has no base64 data")?;
        let decoded_len =
            base64_decoded_len(data).context("tools/call image data is not valid base64")?;
        if decoded_len > MAX_CALL_IMAGE_BYTES {
            bail!("tools/call image exceeds the decoded image budget");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn instructions(value: Value) -> Option<String> {
        McpServerCapabilities::from_result(&json!({"instructions": value})).instructions
    }

    #[test]
    fn non_string_instructions_are_ignored() {
        for value in [json!(42), json!(null), json!({"text": "x"}), json!(["x"])] {
            assert_eq!(instructions(value), None);
        }
    }

    #[test]
    fn instructions_strip_control_and_bidi_characters_but_keep_layout() {
        assert_eq!(
            instructions(json!("  a\u{0007}b\u{202E}c\u{2066}d\r\nnext\tline  ")),
            Some("abcd\nnext\tline".into())
        );
        assert_eq!(
            instructions(json!(
                "\u{061C}\u{200E}\u{200F}\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}\
                 \u{2066}\u{2067}\u{2068}\u{2069}"
            )),
            None
        );
        assert_eq!(instructions(json!(" \n\t ")), None);
    }

    #[test]
    fn instructions_are_capped_on_a_character_boundary() {
        let exact = "a".repeat(MAX_INSTRUCTIONS_BYTES);
        let exact = instructions(json!(exact)).unwrap();
        assert_eq!(exact.len(), MAX_INSTRUCTIONS_BYTES);
        assert!(!exact.ends_with(INSTRUCTIONS_TRUNCATION_MARKER));

        let oversized = instructions(json!("界".repeat(MAX_INSTRUCTIONS_BYTES))).unwrap();
        assert_eq!(oversized.len(), MAX_INSTRUCTIONS_BYTES);
        assert!(oversized.ends_with(INSTRUCTIONS_TRUNCATION_MARKER));
        let prefix = &oversized[..oversized.len() - INSTRUCTIONS_TRUNCATION_MARKER.len()];
        assert!(prefix.chars().all(|character| character == '界'));
        assert!(!oversized.contains('\u{FFFD}'));

        // A one-byte prefix shifts the budget inside the next `界`, so this
        // case actually exercises floor_char_boundary instead of landing on a
        // boundary by luck.
        let shifted =
            instructions(json!(format!("a{}", "界".repeat(MAX_INSTRUCTIONS_BYTES)))).unwrap();
        assert!(shifted.len() < MAX_INSTRUCTIONS_BYTES);
        assert!(shifted.ends_with(INSTRUCTIONS_TRUNCATION_MARKER));
        let prefix = &shifted[..shifted.len() - INSTRUCTIONS_TRUNCATION_MARKER.len()];
        assert!(prefix.starts_with('a'));
        assert!(prefix[1..].chars().all(|character| character == '界'));
        assert!(!shifted.contains('\u{FFFD}'));
    }

    #[test]
    fn base64_length_matches_the_decoder_for_valid_payloads() {
        for encoded in ["", "aGk=", "aGVsbG8=", "u+/A", "AAAA", "AA=="] {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            assert_eq!(
                base64_decoded_len(encoded),
                Some(decoded.len()),
                "{encoded}"
            );
        }
    }

    #[test]
    fn base64_length_rejects_what_the_decoder_rejects() {
        for encoded in [
            "aGk",         // missing padding
            "aGk==",       // non-canonical padding
            "not-base64!", // invalid characters
            "ab==",        // non-zero trailing bits
            "aab=",        // non-zero trailing bits
            "====",        // padding where data belongs
            "a===",        // split padding
        ] {
            assert!(
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .is_err(),
                "{encoded} should not decode"
            );
            assert_eq!(base64_decoded_len(encoded), None, "{encoded}");
        }
    }
}
