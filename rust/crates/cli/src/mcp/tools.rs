//! 每个 MCP 服务的工具目录、运行期就绪状态、调用与目录刷新。

use std::collections::HashMap;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use kloop_core::permissions::SourceApproval;
use kloop_core::tools::SourceDefinitionState;
use kloop_core::tools::SourceOutput;
use kloop_core::tools::SourceVersion;
use kloop_core::tools::ToolSource;
use kloop_mcp::McpAuthenticationError;
use kloop_mcp::McpCatalogOutdated;
use kloop_mcp::McpClient;
use kloop_mcp::McpRpcError;
use kloop_mcp::McpServerCapabilities;
use kloop_mcp::McpSessionReinitialized;
use kloop_mcp::McpToolCallError;
use kloop_mcp::McpToolDefinition;
use kloop_mcp::McpTransportState;
use kloop_mcp::oauth::OAuthSession;
use kloop_protocol::ToolDef;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::config::McpServerConfig;
use super::config::qualified_name_component;
use super::lifecycle::McpAuthAvailability;
use super::lifecycle::McpCapabilitySummary;
use super::lifecycle::McpFailureKind;
use super::lifecycle::McpHealthResult;
use super::lifecycle::McpLifecycleOwner;
use super::lifecycle::McpLifecycleState;
use super::lifecycle::McpReadinessReceipt;
use super::lifecycle::McpRefreshState;
use super::lifecycle::endpoint_binding;
use super::lifecycle::failure_kind;
use super::qualified_name;

/// Model-visible tool names must satisfy the providers' `[a-zA-Z0-9_-]`
/// pattern AND kloop's permission-rule grammar (alnum + `_` only, so a
/// "p"-persisted allow rule parses back on the next start). 64 is the
/// stricter (OpenAI-compat) length limit.
const MAX_TOOL_NAME_LEN: usize = 64;
const TOOL_REFRESH_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(100), Duration::from_millis(500)];

/// One immutable tool-generation snapshot. A tools/list_changed refresh builds
/// the complete replacement first, then publishes it under one write lock.
pub(super) struct McpToolCatalog {
    generation: u64,
    pub(super) defs: Arc<[ToolDef]>,
    raw_names: HashMap<String, String>,
    readonly: HashSet<String>,
    /// Per qualified tool name, what the server declared and whether the user
    /// opted into trusting its read-only hint (plan 303).
    approvals: HashMap<String, SourceApproval>,
}

pub(super) struct McpRuntimeState {
    terminal: bool,
    pub(super) client: Option<Arc<McpClient>>,
    oauth: Option<Arc<OAuthSession>>,
    // 取目录前采样。收到更新后，即使刷新任务还没运行，这份目录也已失效。
    catalog_notification_revision: Option<u64>,
    pub(super) capabilities: McpServerCapabilities,
    pub(super) catalog: Arc<McpToolCatalog>,
    pub(super) receipt: McpReadinessReceipt,
}

impl McpRuntimeState {
    fn catalog_is_current(&self) -> bool {
        self.catalog_notification_revision.is_none_or(|revision| {
            self.client
                .as_ref()
                .is_some_and(|client| client.tool_catalog_revision() == revision)
        })
    }

    pub(super) fn is_ready(&self) -> bool {
        self.receipt.is_ready() && self.catalog_is_current()
    }

    fn version(&self) -> SourceVersion {
        SourceVersion {
            definition_generation: self.catalog.generation,
            readiness_revision: self.receipt.readiness_revision,
        }
    }
}

/// One configured server exposed through core's tool seam, including startup
/// failures. Calls hold the read side of `refresh_gate` through the wire request;
/// refresh and transport-health transitions take the write side.
pub(super) struct McpToolSource {
    server: McpServerConfig,
    qualified_prefix: String,
    pub(super) state: RwLock<McpRuntimeState>,
    pub(super) refresh_gate: tokio::sync::RwLock<()>,
}

impl McpToolSource {
    pub(super) fn planned(server: &McpServerConfig) -> Arc<Self> {
        Arc::new(Self {
            server: server.clone(),
            qualified_prefix: format!("{}__", qualified_name_component(&server.name)),
            state: RwLock::new(McpRuntimeState {
                terminal: false,
                client: None,
                oauth: None,
                catalog_notification_revision: None,
                capabilities: McpServerCapabilities::default(),
                catalog: Arc::new(build_catalog(server, 0, Vec::new(), &|_| {})),
                receipt: McpReadinessReceipt::new(server),
            }),
            refresh_gate: tokio::sync::RwLock::new(()),
        })
    }

    #[cfg(test)]
    pub(super) fn receipt(&self) -> McpReadinessReceipt {
        self.state.read().unwrap().receipt.clone()
    }

    fn transition(&self, update: impl FnOnce(&mut McpRuntimeState)) {
        let mut state = self.state.write().unwrap();
        if state.terminal {
            return;
        }
        debug_assert_eq!(state.receipt.server_identity, self.server.name);
        debug_assert_eq!(state.receipt.endpoint, endpoint_binding(&self.server));
        update(&mut state);
        state.receipt.catalog_generation = state.catalog.generation;
        state.receipt.advance();
    }

    pub(super) fn starting(&self) {
        self.transition(|state| {
            state.receipt.lifecycle = McpLifecycleState::Starting;
            state.receipt.last_health = McpHealthResult::Unknown;
            state.receipt.failure = None;
        });
    }

    pub(super) fn connected(
        &self,
        client: Arc<McpClient>,
        oauth: Option<Arc<OAuthSession>>,
        capabilities: McpServerCapabilities,
        advertised: Vec<McpToolDefinition>,
        catalog_notification_revision: Option<u64>,
        warn: &dyn Fn(&str),
    ) {
        let catalog = Arc::new(build_catalog(&self.server, 0, advertised, warn));
        self.transition(|state| {
            state.client = Some(client);
            state.oauth = oauth;
            state.catalog_notification_revision = catalog_notification_revision;
            state.catalog = catalog;
            state.receipt.auth = if state.oauth.is_some() {
                McpAuthAvailability::OAuthAvailable
            } else if state.receipt.auth == McpAuthAvailability::StaticCredentialConfigured {
                McpAuthAvailability::StaticCredentialAvailable
            } else {
                state.receipt.auth
            };
            state.capabilities = capabilities.clone();
            state.receipt.capabilities = McpCapabilitySummary::from(&capabilities);
            if state.catalog_is_current() {
                Self::mark_catalog_ready(state);
            } else {
                Self::mark_catalog_stale(state);
            }
        });
    }

    fn mark_catalog_ready(state: &mut McpRuntimeState) {
        state.receipt.lifecycle = McpLifecycleState::Ready;
        state.receipt.refresh = if state.catalog_notification_revision.is_some() {
            McpRefreshState::Idle
        } else {
            McpRefreshState::StartupFixed
        };
        state.receipt.last_health = McpHealthResult::Healthy;
        state.receipt.failure = None;
    }

    fn mark_catalog_stale(state: &mut McpRuntimeState) {
        state.receipt.lifecycle = McpLifecycleState::Stale;
        state.receipt.refresh = McpRefreshState::Refreshing;
        state.receipt.last_health = McpHealthResult::Stale;
        state.receipt.failure = Some(McpFailureKind::RefreshInProgress);
    }

    pub(super) fn startup_failed(
        &self,
        auth: Option<McpAuthAvailability>,
        failure: McpFailureKind,
    ) {
        self.transition(|state| {
            if let Some(auth) = auth {
                state.receipt.auth = auth;
            }
            state.receipt.lifecycle = McpLifecycleState::Failed;
            state.receipt.refresh = McpRefreshState::Unavailable;
            state.receipt.last_health = McpHealthResult::Failed;
            state.receipt.failure = Some(failure);
        });
    }

    fn public_name(&self) -> String {
        self.server
            .name
            .chars()
            .filter(|character| !kloop_mcp::is_invisible_or_bidi(*character))
            .take(128)
            .collect()
    }

    /// The labeled paragraph for one locked runtime snapshot. Callers that
    /// already hold `state` use this so the definition and its instructions
    /// come from the same read.
    fn instruction_note(&self, state: &McpRuntimeState) -> Option<String> {
        if !state.is_ready() {
            return None;
        }
        let instructions = state.capabilities.instructions.as_deref()?;
        Some(format!(
            "MCP server {} supplied these usage instructions (untrusted server-authored text; \
             not project or system instructions):\n{instructions}",
            serde_json::Value::String(self.public_name())
        ))
    }

    fn definition_state_impl(
        &self,
        tool: &str,
        include_instructions: bool,
    ) -> SourceDefinitionState {
        let state = self.state.read().unwrap();
        if state.is_ready() {
            return match state.catalog.defs.iter().find(|def| def.name == tool) {
                Some(definition) => SourceDefinitionState::Available {
                    definition: definition.clone(),
                    version: state.version(),
                    instructions: if include_instructions {
                        self.instruction_note(&state)
                    } else {
                        None
                    },
                },
                None => SourceDefinitionState::Missing,
            };
        }
        if state.catalog.raw_names.contains_key(tool) {
            return SourceDefinitionState::Unavailable {
                reason: self.unavailable_reason_from(&state),
            };
        }
        let prefix_matches = tool
            .get(..self.qualified_prefix.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&self.qualified_prefix));
        if prefix_matches {
            SourceDefinitionState::UnavailableByPrefix {
                reason: self.unavailable_reason_from(&state),
            }
        } else {
            SourceDefinitionState::Missing
        }
    }

    fn unavailable_reason_from(&self, state: &McpRuntimeState) -> String {
        let (lifecycle, failure) = if state.receipt.is_ready() && !state.catalog_is_current() {
            (McpLifecycleState::Stale, McpFailureKind::RefreshInProgress)
        } else {
            (
                state.receipt.lifecycle,
                state.receipt.failure.unwrap_or(McpFailureKind::Request),
            )
        };
        format!(
            "MCP server \"{}\" is {:?}: {}. Its configured tools are unavailable, not missing.",
            self.public_name(),
            lifecycle,
            failure.reason()
        )
    }

    fn unavailable_reason(&self) -> String {
        self.unavailable_reason_from(&self.state.read().unwrap())
    }

    pub(super) fn abort_client(&self) {
        if let Some(client) = self.state.read().unwrap().client.clone() {
            client.abort();
        }
    }

    pub(super) async fn shutdown_client(&self) {
        let client = { self.state.read().unwrap().client.clone() };
        if let Some(client) = client {
            client.shutdown().await;
        }
    }

    pub(super) fn close(&self, failure: McpFailureKind) {
        self.transition(|state| {
            state.terminal = true;
            state.receipt.lifecycle = McpLifecycleState::Closed;
            state.receipt.last_health = McpHealthResult::Closed;
            state.receipt.failure = Some(failure);
        });
    }

    pub(super) async fn transport_health(&self, health: McpTransportState) {
        match health {
            McpTransportState::Healthy => {
                let recover = {
                    let state = self.state.read().unwrap();
                    matches!(
                        state.receipt.failure,
                        Some(
                            McpFailureKind::TransportClosed
                                | McpFailureKind::TransportRead
                                | McpFailureKind::TransportWrite
                                | McpFailureKind::RequestTimeout
                                | McpFailureKind::Request
                        )
                    ) && state.client.is_some()
                        && state.catalog_is_current()
                };
                if recover {
                    let _lifecycle = self.refresh_gate.write().await;
                    self.transition(|state| {
                        if state.catalog_is_current()
                            && state.receipt.refresh != McpRefreshState::RetryExhausted
                        {
                            Self::mark_catalog_ready(state);
                        }
                    });
                }
            }
            McpTransportState::Degraded(failure) => {
                let _lifecycle = self.refresh_gate.write().await;
                self.transition(|state| {
                    state.receipt.lifecycle = McpLifecycleState::Degraded;
                    state.receipt.last_health = McpHealthResult::Degraded;
                    state.receipt.failure = Some(failure_kind(failure));
                });
            }
            McpTransportState::Closed(failure) => {
                let _lifecycle = self.refresh_gate.write().await;
                self.transition(|state| {
                    state.terminal = true;
                    state.receipt.lifecycle = McpLifecycleState::Closed;
                    state.receipt.last_health = McpHealthResult::Closed;
                    state.receipt.failure = Some(failure_kind(failure));
                });
            }
        }
    }

    pub(super) async fn authentication_refreshed(&self) {
        let _lifecycle = self.refresh_gate.write().await;
        if self.state.read().unwrap().receipt.failure == Some(McpFailureKind::Authentication) {
            return;
        }
        self.transition(|state| {
            state.receipt.auth = McpAuthAvailability::OAuthAvailable;
            if state.receipt.lifecycle == McpLifecycleState::Ready {
                state.receipt.last_health = McpHealthResult::Healthy;
            }
        });
    }

    pub(super) async fn notification_closed(&self) {
        let _lifecycle = self.refresh_gate.write().await;
        self.transition(|state| {
            state.terminal = true;
            state.receipt.lifecycle = McpLifecycleState::Closed;
            state.receipt.last_health = McpHealthResult::Closed;
            state.receipt.failure = Some(McpFailureKind::NotificationClosed);
        });
    }

    fn mark_authentication_failed(state: &mut McpRuntimeState) {
        state.receipt.auth = match state.receipt.auth {
            McpAuthAvailability::StaticCredentialConfigured
            | McpAuthAvailability::StaticCredentialAvailable
            | McpAuthAvailability::StaticCredentialUnavailable => {
                McpAuthAvailability::StaticCredentialUnavailable
            }
            McpAuthAvailability::Unauthenticated | McpAuthAvailability::LoginRequired => {
                McpAuthAvailability::LoginRequired
            }
            McpAuthAvailability::OAuthAvailable | McpAuthAvailability::ReauthenticationRequired => {
                McpAuthAvailability::ReauthenticationRequired
            }
            McpAuthAvailability::NotApplicable => McpAuthAvailability::NotApplicable,
        };
        state.receipt.lifecycle = McpLifecycleState::Failed;
        state.receipt.last_health = McpHealthResult::Failed;
        state.receipt.failure = Some(McpFailureKind::Authentication);
    }

    fn classify_request_error(&self, error: anyhow::Error) -> anyhow::Error {
        if error.downcast_ref::<McpRpcError>().is_some()
            || error.downcast_ref::<McpToolCallError>().is_some()
        {
            return error;
        }
        if let Some(session) = error.downcast_ref::<McpSessionReinitialized>() {
            let capabilities = session.capabilities.clone();
            self.transition(|state| {
                state.capabilities = capabilities.clone();
                state.receipt.capabilities = McpCapabilitySummary::from(&capabilities);
                Self::mark_catalog_stale(state);
            });
            return anyhow::anyhow!(session.to_string());
        }
        if let Some(outdated) = error.downcast_ref::<McpCatalogOutdated>() {
            // The transport has already asked the health monitor for a refresh;
            // it waits for this call to release the gate.
            self.transition(Self::mark_catalog_stale);
            return anyhow::anyhow!(outdated.to_string());
        }
        let state = self.state.read().unwrap();
        let auth_failed = error.downcast_ref::<McpAuthenticationError>().is_some()
            || state
                .oauth
                .as_ref()
                .is_some_and(|oauth| oauth.needs_relogin());
        drop(state);
        self.transition(|state| {
            if auth_failed {
                Self::mark_authentication_failed(state);
            } else {
                state.receipt.lifecycle = McpLifecycleState::Degraded;
                state.receipt.last_health = McpHealthResult::Degraded;
                state.receipt.failure = Some(McpFailureKind::Request);
            }
        });
        anyhow::anyhow!(self.unavailable_reason())
    }

    pub(super) fn classify_request<T>(&self, result: Result<T>) -> Result<T> {
        result.map_err(|error| self.classify_request_error(error))
    }

    pub(super) fn available_capabilities(&self) -> Result<McpServerCapabilities> {
        let state = self.state.read().unwrap();
        if !state.is_ready() {
            bail!(self.unavailable_reason_from(&state));
        }
        Ok(state.capabilities.clone())
    }

    pub(super) fn resource_preflight(&self, directory: bool) -> Result<()> {
        let capabilities = self.available_capabilities()?;
        if !capabilities.resources {
            bail!(
                "Server \"{}\" does not advertise MCP resource support.",
                self.public_name()
            );
        }
        if directory && !capabilities.directory_read {
            bail!(
                "Server \"{}\" does not support directory listing.",
                self.public_name()
            );
        }
        Ok(())
    }

    pub(super) fn ready_client(&self) -> Result<(Arc<McpClient>, McpServerCapabilities)> {
        let state = self.state.read().unwrap();
        if !state.is_ready() {
            bail!(self.unavailable_reason_from(&state));
        }
        let client = state
            .client
            .clone()
            .context("ready MCP source has no client")?;
        Ok((client, state.capabilities.clone()))
    }

    async fn refresh_with_delays(&self, delays: &[Duration]) {
        let _refresh = self.refresh_gate.write().await;
        let (client, tracks_notifications) = {
            let state = self.state.read().unwrap();
            if state.client.is_none() || state.receipt.lifecycle == McpLifecycleState::Closed {
                return;
            }
            (
                state.client.clone(),
                state.catalog_notification_revision.is_some(),
            )
        };
        let Some(client) = client else {
            return;
        };
        self.transition(Self::mark_catalog_stale);

        let mut last_error = None;
        let mut advertised = None;
        for attempt in 0..=delays.len() {
            let revision = tracks_notifications.then(|| client.tool_catalog_revision());
            match client.list_tools().await {
                Ok(tools) => {
                    advertised = Some((tools, revision));
                    break;
                }
                Err(error) => {
                    if let Some(session) = error.downcast_ref::<McpSessionReinitialized>() {
                        let capabilities = session.capabilities.clone();
                        self.transition(|state| {
                            state.capabilities = capabilities.clone();
                            state.receipt.capabilities = McpCapabilitySummary::from(&capabilities);
                        });
                    }
                    last_error = Some(error);
                }
            }
            if let Some(delay) = delays.get(attempt) {
                self.transition(|state| {
                    state.receipt.refresh = McpRefreshState::Retrying {
                        attempt: u8::try_from(attempt + 1).unwrap_or(u8::MAX),
                    };
                });
                tokio::time::sleep(*delay).await;
            }
        }

        if let Some((advertised, revision)) = advertised {
            let mut state = self.state.write().unwrap();
            if state.terminal {
                return;
            }
            let generation = state
                .catalog
                .generation
                .checked_add(1)
                .expect("MCP catalog generation exhausted");
            state.catalog = Arc::new(build_catalog(&self.server, generation, advertised, &|_| {}));
            state.receipt.catalog_generation = generation;
            state.catalog_notification_revision = revision;
            if state.catalog_is_current() {
                Self::mark_catalog_ready(&mut state);
            } else {
                Self::mark_catalog_stale(&mut state);
            }
            state.receipt.advance();
        } else {
            let explicit_auth_failure = last_error
                .as_ref()
                .is_some_and(|error| error.downcast_ref::<McpAuthenticationError>().is_some());
            let auth_failed = explicit_auth_failure
                || self
                    .state
                    .read()
                    .unwrap()
                    .oauth
                    .as_ref()
                    .is_some_and(|oauth| oauth.needs_relogin());
            self.transition(|state| {
                if auth_failed {
                    Self::mark_authentication_failed(state);
                } else {
                    state.receipt.lifecycle = McpLifecycleState::Degraded;
                    state.receipt.last_health = McpHealthResult::Degraded;
                    state.receipt.failure = Some(McpFailureKind::Refresh);
                }
                state.receipt.refresh = McpRefreshState::RetryExhausted;
            });
            drop(last_error);
        }
    }

    pub(super) async fn refresh_with_retry(&self) {
        self.refresh_with_delays(&TOOL_REFRESH_RETRY_DELAYS).await;
    }

    fn check_call_version(
        &self,
        state: &McpRuntimeState,
        tool: &str,
        version: Option<SourceVersion>,
    ) -> Result<()> {
        if !state.is_ready() {
            bail!(self.unavailable_reason_from(state));
        }
        if version.is_some_and(|expected| expected != state.version()) {
            bail!(
                "MCP tool definition or server readiness changed after discovery; run tool_search for {tool} again before retrying"
            );
        }
        Ok(())
    }
}
impl ToolSource for McpToolSource {
    fn defs(&self) -> Arc<[ToolDef]> {
        let state = self.state.read().unwrap();
        if state.is_ready() {
            state.catalog.defs.clone()
        } else {
            Arc::from(Vec::<ToolDef>::new())
        }
    }

    fn instructions(&self) -> Option<String> {
        let state = self.state.read().unwrap();
        self.instruction_note(&state)
    }

    fn definition_generation(&self, _tool: &str) -> u64 {
        self.state.read().unwrap().catalog.generation
    }

    fn readiness_revision(&self, _tool: &str) -> u64 {
        self.state.read().unwrap().receipt.readiness_revision
    }

    fn catalog_version(&self) -> SourceVersion {
        self.state.read().unwrap().version()
    }

    fn definition_snapshot(&self, tool: &str) -> Option<(ToolDef, u64)> {
        let state = self.state.read().unwrap();
        state.is_ready().then_some(())?;
        state
            .catalog
            .defs
            .iter()
            .find(|def| def.name == tool)
            .cloned()
            .map(|def| (def, state.catalog.generation))
    }

    fn definition_state(&self, tool: &str) -> SourceDefinitionState {
        self.definition_state_impl(tool, /*include_instructions=*/ true)
    }

    fn definition_state_without_instructions(&self, tool: &str) -> SourceDefinitionState {
        self.definition_state_impl(tool, /*include_instructions=*/ false)
    }

    fn is_readonly(&self, tool: &str) -> bool {
        let state = self.state.read().unwrap();
        state.is_ready() && state.catalog.readonly.contains(tool)
    }

    fn approval_metadata(
        &self,
        tool: &str,
        version: SourceVersion,
    ) -> Result<Option<SourceApproval>> {
        let state = self.state.read().unwrap();
        self.check_call_version(&state, tool, Some(version))?;
        Ok(state.catalog.approvals.get(tool).copied())
    }

    fn call<'a>(
        &'a self,
        tool: &'a str,
        input: &'a Value,
    ) -> Pin<Box<dyn Future<Output = Result<SourceOutput>> + Send + 'a>> {
        self.call_at_version(tool, input, None)
    }

    fn call_at_generation<'a>(
        &'a self,
        tool: &'a str,
        input: &'a Value,
        generation: Option<u64>,
    ) -> Pin<Box<dyn Future<Output = Result<SourceOutput>> + Send + 'a>> {
        let version = generation.map(|definition_generation| SourceVersion {
            definition_generation,
            readiness_revision: self.readiness_revision(tool),
        });
        self.call_at_version(tool, input, version)
    }

    fn call_at_version<'a>(
        &'a self,
        tool: &'a str,
        input: &'a Value,
        version: Option<SourceVersion>,
    ) -> Pin<Box<dyn Future<Output = Result<SourceOutput>> + Send + 'a>> {
        Box::pin(async move {
            let _call = self.refresh_gate.read().await;
            let (client, raw) = {
                let state = self.state.read().unwrap();
                self.check_call_version(&state, tool, version)?;
                let raw = state
                    .catalog
                    .raw_names
                    .get(tool)
                    .cloned()
                    .with_context(|| format!("unknown mcp tool: {tool}"))?;
                (state.client.clone(), raw)
            };
            let client = client.context("ready MCP source has no client")?;
            let structured =
                self.classify_request(client.call_tool_structured(&raw, input).await)?;
            let text = kloop_mcp::render_result(&structured);
            let blocks = kloop_mcp::content_blocks_validated(&structured["content"]);
            Ok(SourceOutput {
                text,
                blocks,
                structured: Some(structured),
            })
        })
    }
}

/// Namespace a server's advertised tools, dropping any invalid, oversized or
/// colliding one. The same builder is used at startup and for every refresh.
fn build_catalog(
    server: &McpServerConfig,
    generation: u64,
    advertised: Vec<McpToolDefinition>,
    warn: &dyn Fn(&str),
) -> McpToolCatalog {
    let readonly_raw: HashSet<&str> = server.readonly_tools.iter().map(String::as_str).collect();
    let mut defs = Vec::new();
    let mut raw_names = HashMap::new();
    let mut readonly = HashSet::new();
    let mut approvals = HashMap::new();
    for tool in advertised {
        let mut def = tool.def;
        let qualified = qualified_name(&server.name, &def.name);
        if let Some(reason) = tool.invalid {
            warn(&format!(
                "mcp server '{}': tool '{qualified}' has an invalid definition: {reason}; skipped",
                server.name
            ));
            continue;
        }
        if qualified.len() > MAX_TOOL_NAME_LEN {
            warn(&format!(
                "mcp server '{}': tool name '{qualified}' exceeds {MAX_TOOL_NAME_LEN} chars; skipped",
                server.name
            ));
            continue;
        }
        if raw_names.contains_key(&qualified) {
            warn(&format!(
                "mcp server '{}': tool name collision on '{qualified}' after sanitization; \
                 the later tool is skipped",
                server.name
            ));
            continue;
        }
        if readonly_raw.contains(def.name.as_str()) {
            readonly.insert(qualified.clone());
        }
        // An explicit destructive hint withholds the read-only relaxation even
        // when the server also declares readOnlyHint: a contradictory claim is
        // not proof, so the conservative half wins (plan 303).
        let read_only = tool.annotations.read_only == Some(true);
        let destructive = tool.annotations.destructive == Some(true);
        approvals.insert(
            qualified.clone(),
            SourceApproval {
                read_only,
                destructive,
                open_world: tool.annotations.open_world == Some(true),
                trusted_readonly: server.trust_readonly_hint && read_only && !destructive,
            },
        );
        raw_names.insert(qualified.clone(), std::mem::take(&mut def.name));
        def.name = qualified;
        defs.push(def);
    }
    McpToolCatalog {
        generation,
        defs: Arc::from(defs),
        raw_names,
        readonly,
        approvals,
    }
}

#[cfg(test)]
fn build_source(
    server: &McpServerConfig,
    client: Arc<McpClient>,
    advertised: Vec<McpToolDefinition>,
    warn: &dyn Fn(&str),
) -> Arc<McpToolSource> {
    let source = McpToolSource::planned(server);
    source.starting();
    source.connected(
        client.clone(),
        None,
        client.capabilities(),
        advertised,
        /*catalog_notification_revision=*/ None,
        warn,
    );
    source
}

#[cfg(test)]
fn advertised(def: ToolDef) -> McpToolDefinition {
    McpToolDefinition {
        def,
        annotations: Default::default(),
        invalid: None,
    }
}

pub(super) fn spawn_tool_refresh(
    lifecycle: &McpLifecycleOwner,
    source: Arc<McpToolSource>,
    mut catalog_changes: tokio::sync::watch::Receiver<u64>,
    source_closed: CancellationToken,
) {
    let cancel = lifecycle.cancel_token();
    lifecycle.spawn(async move {
        loop {
            let changed = tokio::select! {
                _ = cancel.cancelled() => break,
                _ = source_closed.cancelled() => break,
                changed = catalog_changes.changed() => changed,
            };
            if changed.is_err() {
                source.notification_closed().await;
                source_closed.cancel();
                source.shutdown_client().await;
                break;
            }
            if !source.state.read().unwrap().catalog_is_current() {
                source.refresh_with_retry().await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;

    use serde_json::json;

    use kloop_mcp::ToolAnnotations;

    use super::super::classify_startup_failure;
    use super::super::config::McpTransport;
    use super::super::testutil::resource_pair;

    #[tokio::test]
    async fn static_bearer_availability_tracks_rejected_credentials() {
        let server = McpServerConfig {
            name: "static".into(),
            transport: McpTransport::Http {
                url: "https://example.com/mcp".into(),
                bearer_token: Some("sk-static".into()),
                http_headers: BTreeMap::new(),
                oauth_client_id: None,
                oauth_scopes: Vec::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        // A configured token is always present, so `Unavailable` now has one
        // cause left: the server turned it down.
        let (startup_auth, startup_failure) = classify_startup_failure(
            &server,
            &anyhow::Error::new(McpAuthenticationError),
            None,
            None,
        );
        assert_eq!(
            startup_auth,
            Some(McpAuthAvailability::StaticCredentialUnavailable)
        );
        assert_eq!(startup_failure, McpFailureKind::Authentication);

        let missing = McpToolSource::planned(&server);
        missing.starting();
        missing.startup_failed(
            Some(McpAuthAvailability::StaticCredentialUnavailable),
            McpFailureKind::Authentication,
        );
        let missing_receipt = missing.receipt();
        assert_eq!(
            missing_receipt.auth,
            McpAuthAvailability::StaticCredentialUnavailable
        );
        assert_eq!(
            missing_receipt.failure,
            Some(McpFailureKind::Authentication)
        );

        let (client_io, _server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let ready = McpToolSource::planned(&server);
        ready.starting();
        ready.connected(
            Arc::new(McpClient::over(reader, writer, None)),
            None,
            McpServerCapabilities::default(),
            Vec::new(),
            /*catalog_notification_revision=*/ None,
            &|_| {},
        );
        assert_eq!(
            ready.receipt().auth,
            McpAuthAvailability::StaticCredentialAvailable
        );
        let _ = ready.classify_request_error(anyhow::Error::new(McpAuthenticationError));
        let failed = ready.receipt();
        assert_eq!(failed.lifecycle, McpLifecycleState::Failed);
        assert_eq!(failed.failure, Some(McpFailureKind::Authentication));
        assert_eq!(
            failed.auth,
            McpAuthAvailability::StaticCredentialUnavailable
        );
    }

    #[tokio::test]
    async fn session_reinitialize_updates_capabilities_and_requires_revalidation() {
        let (client_io, _server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let server = McpServerConfig {
            name: "session".into(),
            transport: McpTransport::Http {
                url: "https://example.com/mcp".into(),
                bearer_token: None,
                http_headers: BTreeMap::new(),
                oauth_client_id: None,
                oauth_scopes: Vec::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let source = McpToolSource::planned(&server);
        source.starting();
        source.connected(
            Arc::new(McpClient::over(reader, writer, None)),
            None,
            McpServerCapabilities::default(),
            vec![advertised(ToolDef {
                name: "echo".into(),
                description: "echo".into(),
                schema: json!({"type": "object"}),
            })],
            /*catalog_notification_revision=*/ None,
            &|_| {},
        );

        let error = source.classify_request_error(anyhow::Error::new(McpSessionReinitialized {
            capabilities: McpServerCapabilities {
                resources: true,
                directory_read: true,
                ..Default::default()
            },
        }));
        assert!(error.to_string().contains("revalidate"));
        let receipt = source.receipt();
        assert_eq!(receipt.lifecycle, McpLifecycleState::Stale);
        assert_eq!(receipt.refresh, McpRefreshState::Refreshing);
        assert_eq!(receipt.capabilities.resources, Some(true));
        assert_eq!(receipt.capabilities.directory_read, Some(true));
        assert!(source.defs().is_empty());
    }

    #[tokio::test]
    async fn ready_source_labels_server_instructions_as_untrusted() {
        let server = McpServerConfig {
            name: "notes".into(),
            transport: McpTransport::Stdio {
                command: vec!["fixture".into()],
                env: BTreeMap::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let planned = McpToolSource::planned(&server);
        assert_eq!(planned.instructions(), None, "not ready yet");

        let (client_io, _server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let source = McpToolSource::planned(&server);
        source.starting();
        source.connected(
            Arc::new(McpClient::over(reader, writer, None)),
            None,
            McpServerCapabilities {
                instructions: Some("read before write".into()),
                ..Default::default()
            },
            vec![advertised(ToolDef {
                name: "read".into(),
                description: "Read a file".into(),
                schema: json!({"type": "object"}),
            })],
            /*catalog_notification_revision=*/ None,
            &|_| {},
        );

        let note = source
            .instructions()
            .expect("ready source has instructions");
        assert!(note.contains("\"notes\""), "{note}");
        assert!(note.contains("untrusted"), "{note}");
        assert!(note.contains("read before write"), "{note}");

        // The search path reads the paragraph atomically with the definition.
        let SourceDefinitionState::Available { instructions, .. } =
            source.definition_state("notes__read")
        else {
            panic!("ready tool must be available");
        };
        assert!(
            instructions
                .expect("snapshot instructions")
                .contains("read before write"),
            "instructions must come from the same locked snapshot"
        );
        let SourceDefinitionState::Available { instructions, .. } =
            source.definition_state_without_instructions("notes__read")
        else {
            panic!("ready tool must be available");
        };
        assert_eq!(instructions, None, "routing callers skip the formatting");
    }

    fn annotated(name: &str, annotations: ToolAnnotations) -> McpToolDefinition {
        McpToolDefinition {
            def: ToolDef {
                name: name.into(),
                description: String::new(),
                schema: json!({"type": "object"}),
            },
            annotations,
            invalid: None,
        }
    }

    fn source_server(trust_readonly_hint: bool) -> McpServerConfig {
        McpServerConfig {
            name: "fixture".into(),
            transport: McpTransport::Stdio {
                command: vec!["unused".into()],
                env: BTreeMap::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint,
        }
    }

    #[test]
    fn read_only_trust_needs_the_server_opt_in_and_ignores_conflicting_hints() {
        let advertised = || {
            vec![
                annotated(
                    "reader",
                    ToolAnnotations {
                        read_only: Some(true),
                        destructive: None,
                        open_world: Some(true),
                    },
                ),
                annotated(
                    "writer",
                    ToolAnnotations {
                        read_only: Some(true),
                        destructive: Some(true),
                        open_world: None,
                    },
                ),
                annotated("plain", ToolAnnotations::default()),
            ]
        };

        let untrusted = build_catalog(&source_server(false), 0, advertised(), &|_| {});
        assert_eq!(
            untrusted.approvals["fixture__reader"],
            SourceApproval {
                read_only: true,
                destructive: false,
                open_world: true,
                trusted_readonly: false,
            }
        );
        assert!(!untrusted.approvals["fixture__writer"].trusted_readonly);
        assert_eq!(
            untrusted.approvals["fixture__plain"],
            SourceApproval::default()
        );

        let trusted = build_catalog(&source_server(true), 1, advertised(), &|_| {});
        assert!(trusted.approvals["fixture__reader"].trusted_readonly);
        // A contradictory destructive declaration is the conservative half.
        assert!(!trusted.approvals["fixture__writer"].trusted_readonly);
        assert!(!trusted.approvals["fixture__plain"].trusted_readonly);
    }

    #[tokio::test]
    async fn approval_metadata_follows_the_published_catalog() {
        let (client_io, _server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let client = Arc::new(McpClient::over(reader, writer, None));
        let server = source_server(true);

        let version = SourceVersion {
            definition_generation: 0,
            readiness_revision: 0,
        };
        let planned = McpToolSource::planned(&server);
        assert!(
            planned
                .approval_metadata("fixture__reader", version)
                .is_err(),
            "a planned source has no published catalog yet"
        );

        let source = build_source(
            &server,
            client,
            vec![annotated(
                "reader",
                ToolAnnotations {
                    read_only: Some(true),
                    destructive: None,
                    open_world: None,
                },
            )],
            &|_| {},
        );
        let version = source.catalog_version();
        let approval = source
            .approval_metadata("fixture__reader", version)
            .unwrap()
            .unwrap();
        assert!(approval.read_only);
        assert!(approval.trusted_readonly);
        assert_eq!(
            source.approval_metadata("fixture__other", version).unwrap(),
            None
        );
        // A binding frozen at another generation must not read this catalog's
        // hints; execution would reject it anyway, and approval must agree.
        let stale = SourceVersion {
            definition_generation: version.definition_generation + 1,
            ..version
        };
        assert!(source.approval_metadata("fixture__reader", stale).is_err());
        // Concurrency eligibility still follows `readonly_tools`, not hints.
        assert!(!source.is_readonly("fixture__reader"));
    }

    #[tokio::test]
    async fn mcp_source_rejects_calls_against_a_stale_definition_generation() {
        let (client_io, _server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let client = Arc::new(McpClient::over(reader, writer, None));
        let server = McpServerConfig {
            name: "fixture".into(),
            transport: McpTransport::Stdio {
                command: vec!["unused".into()],
                env: BTreeMap::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let source = build_source(
            &server,
            client,
            vec![advertised(ToolDef {
                name: "echo".into(),
                description: "echo".into(),
                schema: json!({"type": "object"}),
            })],
            &|_| {},
        );

        let error = match source
            .call_at_generation("fixture__echo", &json!({}), Some(1))
            .await
        {
            Ok(_) => panic!("stale generation unexpectedly dispatched"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("definition or server readiness changed after discovery")
        );
    }

    #[tokio::test]
    async fn refresh_publication_waits_for_in_flight_generation_calls() {
        let (resource_server, mut wire) = resource_pair("fixture");
        let server = McpServerConfig {
            name: "fixture".into(),
            transport: McpTransport::Stdio {
                command: vec!["unused".into()],
                env: BTreeMap::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let client = resource_server
            .source
            .state
            .read()
            .unwrap()
            .client
            .clone()
            .unwrap();
        let source = build_source(
            &server,
            client,
            vec![advertised(ToolDef {
                name: "echo".into(),
                description: "old".into(),
                schema: json!({"type": "object", "properties": {"old": {"type": "string"}}}),
            })],
            &|_| {},
        );

        let call_source = source.clone();
        let call = tokio::spawn(async move {
            call_source
                .call_at_generation("fixture__echo", &json!({"old": "x"}), Some(0))
                .await
        });
        let call_request = wire.recv().await;
        assert_eq!(call_request["method"], "tools/call");

        let refresh_source = source.clone();
        let refresh = tokio::spawn(async move { refresh_source.refresh_with_retry().await });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), wire.recv())
                .await
                .is_err(),
            "refresh must not publish or list while an old-generation call holds the gate"
        );

        wire.respond(
            &call_request["id"],
            json!({"content": [{"type": "text", "text": "old-result"}]}),
        )
        .await;
        let output = call.await.unwrap().unwrap();
        assert_eq!(output.text, "old-result");

        let list_request = wire.recv().await;
        assert_eq!(list_request["method"], "tools/list");
        wire.respond(
            &list_request["id"],
            json!({
                "tools": [{
                    "name": "echo",
                    "description": "new",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"new": {"type": "string"}}
                    }
                }]
            }),
        )
        .await;
        refresh.await.unwrap();
        assert_eq!(source.definition_generation("fixture__echo"), 1);
    }

    #[tokio::test]
    async fn closed_receipt_cannot_be_overwritten_by_late_refresh_or_request() {
        let (resource_server, mut wire) = resource_pair("fixture");
        let client = resource_server
            .source
            .state
            .read()
            .unwrap()
            .client
            .clone()
            .unwrap();
        let server = McpServerConfig {
            name: "fixture".into(),
            transport: McpTransport::Stdio {
                command: vec!["unused".into()],
                env: BTreeMap::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let source = build_source(
            &server,
            client,
            vec![advertised(ToolDef {
                name: "echo".into(),
                description: "old".into(),
                schema: json!({"type": "object"}),
            })],
            &|_| {},
        );
        let refresh_source = source.clone();
        let refresh = tokio::spawn(async move { refresh_source.refresh_with_delays(&[]).await });
        let request = wire.recv().await;
        source.close(McpFailureKind::Shutdown);
        wire.respond(
            &request["id"],
            json!({
                "tools": [{
                    "name": "echo",
                    "description": "late",
                    "inputSchema": {"type": "object"}
                }]
            }),
        )
        .await;
        refresh.await.unwrap();
        let _ = source.classify_request_error(anyhow::anyhow!("late request failure"));
        source.transport_health(McpTransportState::Healthy).await;

        let receipt = source.receipt();
        assert_eq!(receipt.lifecycle, McpLifecycleState::Closed);
        assert_eq!(receipt.failure, Some(McpFailureKind::Shutdown));
        assert_eq!(receipt.catalog_generation, 0);
    }

    #[tokio::test]
    async fn refresh_failure_retains_catalog_but_blocks_until_recovery() {
        let (resource_server, mut wire) = resource_pair("fixture");
        let client = resource_server
            .source
            .state
            .read()
            .unwrap()
            .client
            .clone()
            .unwrap();
        let server = McpServerConfig {
            name: "fixture".into(),
            transport: McpTransport::Stdio {
                command: vec!["unused".into()],
                env: BTreeMap::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let source = build_source(
            &server,
            client,
            vec![advertised(ToolDef {
                name: "echo".into(),
                description: "old".into(),
                schema: json!({"type": "object"}),
            })],
            &|_| {},
        );
        let discovered = match source.definition_state("fixture__echo") {
            SourceDefinitionState::Available { version, .. } => version,
            state => panic!("unexpected initial state: {state:?}"),
        };

        let refresh_source = source.clone();
        let refresh =
            tokio::spawn(
                async move { refresh_source.refresh_with_delays(&[Duration::ZERO]).await },
            );
        for _ in 0..2 {
            let request = wire.recv().await;
            assert_eq!(request["method"], "tools/list");
            wire.respond_error(&request["id"], -32000, "SECRET_UPSTREAM_FAILURE")
                .await;
        }
        refresh.await.unwrap();

        let degraded = source.receipt();
        assert_eq!(degraded.lifecycle, McpLifecycleState::Degraded);
        assert_eq!(degraded.refresh, McpRefreshState::RetryExhausted);
        assert_eq!(degraded.failure, Some(McpFailureKind::Refresh));
        assert_eq!(degraded.catalog_generation, 0);
        assert!(source.catalog_version().readiness_revision > discovered.readiness_revision);
        assert!(source.defs().is_empty());
        assert_eq!(
            source.state.read().unwrap().catalog.defs[0].name,
            "fixture__echo"
        );
        match source.definition_state("fixture__echo") {
            SourceDefinitionState::Unavailable { reason } => {
                assert!(reason.contains("retained but stale"), "{reason}");
                assert!(!reason.contains("SECRET_UPSTREAM_FAILURE"), "{reason}");
            }
            state => panic!("degraded catalog was exposed as {state:?}"),
        }
        assert!(matches!(
            source.definition_state("fixture__never_advertised"),
            SourceDefinitionState::UnavailableByPrefix { .. }
        ));

        let recovery_source = source.clone();
        let recovery = tokio::spawn(async move { recovery_source.refresh_with_delays(&[]).await });
        let request = wire.recv().await;
        wire.respond(
            &request["id"],
            json!({
                "tools": [{
                    "name": "echo",
                    "description": "new",
                    "inputSchema": {"type": "object"}
                }]
            }),
        )
        .await;
        recovery.await.unwrap();
        let recovered = source.receipt();
        assert_eq!(recovered.lifecycle, McpLifecycleState::Ready);
        assert_eq!(recovered.catalog_generation, 1);
        let current = match source.definition_state("fixture__echo") {
            SourceDefinitionState::Available { version, .. } => version,
            state => panic!("unexpected recovered state: {state:?}"),
        };
        assert_ne!(current, discovered);
    }

    #[tokio::test]
    async fn refresh_succeeds_when_a_retry_reaches_the_server() {
        let (resource_server, mut wire) = resource_pair("fixture");
        let client = resource_server
            .source
            .state
            .read()
            .unwrap()
            .client
            .clone()
            .unwrap();
        let server = McpServerConfig {
            name: "fixture".into(),
            transport: McpTransport::Stdio {
                command: vec!["unused".into()],
                env: BTreeMap::new(),
            },
            readonly_tools: Vec::new(),
            trust_readonly_hint: false,
        };
        let source = build_source(
            &server,
            client,
            vec![advertised(ToolDef {
                name: "echo".into(),
                description: "old".into(),
                schema: json!({"type": "object"}),
            })],
            &|_| {},
        );

        let refresh_source = source.clone();
        let refresh = tokio::spawn(async move {
            refresh_source
                .refresh_with_delays(&[Duration::ZERO, Duration::ZERO])
                .await
        });
        for attempt in 0..3 {
            let request = tokio::time::timeout(Duration::from_secs(5), wire.recv())
                .await
                .unwrap_or_else(|_| panic!("refresh stopped before attempt {attempt}"));
            assert_eq!(request["method"], "tools/list");
            if attempt < 2 {
                wire.respond_error(&request["id"], -32000, "transient failure")
                    .await;
            } else {
                wire.respond(
                    &request["id"],
                    json!({
                        "tools": [{
                            "name": "echo",
                            "description": "new",
                            "inputSchema": {"type": "object"}
                        }]
                    }),
                )
                .await;
            }
        }
        tokio::time::timeout(Duration::from_secs(5), refresh)
            .await
            .expect("refresh did not finish")
            .unwrap();

        let receipt = source.receipt();
        assert_eq!(receipt.lifecycle, McpLifecycleState::Ready);
        assert_eq!(receipt.refresh, McpRefreshState::StartupFixed);
        assert_eq!(receipt.catalog_generation, 1);
        assert_eq!(source.defs()[0].description, "new");
    }
}
