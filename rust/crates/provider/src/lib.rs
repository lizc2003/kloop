//! The provider seam: everything inside the crate speaks the canonical
//! Anthropic Messages shape; adapters translate at this boundary only.

mod anthropic;
mod chat_reasoning;
mod classify;
mod failure;
mod openai;
mod responses;
pub mod sse;
mod stream;
mod tool_id;
mod tool_input;

use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;

use serde_json::Value;
use serde_json::json;

pub use chat_reasoning::ChatReasoningField;
pub use chat_reasoning::ChatReasoningSignature;
pub use failure::ProviderFailure;
pub use failure::ProviderFailureKind;
pub use failure::TimeoutStage;
pub use kloop_protocol::ThinkingSignaturePolicy;
pub use stream::ProviderStream;
pub use stream::StreamResult;

pub(crate) use stream::SseFrames;
pub(crate) use stream::StreamCompletion;
pub(crate) use stream::StreamSink;
pub(crate) use stream::send_checked;
use stream::spawn_stream;

use sha2::Digest as _;
use sha2::Sha256;

use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ImageSource;
use kloop_protocol::Message;
use kloop_protocol::ProviderApiFamily;
use kloop_protocol::ProviderAttemptIdentity;
use kloop_protocol::ProviderResponseProvenance;
use kloop_protocol::ReasoningEffort;
use kloop_protocol::ToolDef;
use kloop_protocol::Usage;

/// One process-wide HTTP client shared by every adapter. reqwest pools
/// connections and reuses TLS sessions, but only within a single `Client`, so
/// a fresh `Client::new()` per request would discard that on every turn.
pub(crate) fn http_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new).clone()
}

/// What the Mock provider saw in one `stream()` call; lets core tests assert
/// the request shape (e.g. injected context messages) without a wire.
#[derive(Clone, Debug, PartialEq)]
pub struct MockRequest {
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDef>,
    pub effort: Option<ReasoningEffort>,
    pub max_output_tokens: u64,
    pub cache_key: Option<String>,
}

/// One scripted Mock response: content blocks, a gate-delayed response, a
/// truncated response, or a typed provider failure.
pub enum MockTurn {
    Blocks(Vec<AssistantBlock>),
    /// Completed blocks without display deltas, for lifecycle regression tests.
    BlocksWithoutDeltas(Vec<AssistantBlock>),
    /// Return an explicit semantic terminal after the supplied blocks.
    Outcome {
        blocks: Vec<AssistantBlock>,
        outcome: AssistantOutcome,
    },
    /// Return an explicit semantic terminal and canonical usage after the supplied blocks.
    Response {
        blocks: Vec<AssistantBlock>,
        outcome: AssistantOutcome,
        usage: Usage,
    },
    /// Report that sampling started, then wait for an explicit release before
    /// emitting blocks. Tests use this to coordinate concurrent and cancelled
    /// requests without wall-clock timing assumptions.
    Gate {
        started: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
        blocks: Vec<AssistantBlock>,
    },
    /// Wait for an explicit release, then fail without emitting content.
    GatedFailure {
        started: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
        failure: ProviderFailure,
    },
    /// Stream these blocks as deltas, then wait for release before completing
    /// them. Where [`MockTurn::Gate`] holds a request that has said nothing,
    /// this one holds a request that has already shown the user output — the
    /// distinction a cancel has to make when none of that output is replayable
    /// (unsigned reasoning), because the round still happened.
    DeltasThenGate {
        release: tokio::sync::oneshot::Receiver<()>,
        deltas: Vec<AssistantBlock>,
    },
    /// Blocks delivered, but the stream reports the output limit was hit.
    Truncated(Vec<AssistantBlock>),
    /// Content deltas arrive, then the stream fails before any block completes.
    PartialError(Vec<AssistantBlock>, String),
    /// Complete blocks arrive, then the attempt fails before its terminal.
    BlocksThenError(Vec<AssistantBlock>, ProviderFailure),
    /// The request is rejected for exceeding the context window.
    Overflow,
    /// A retryable transport failure.
    Error(String),
    /// An explicitly classified failure for retry/fallback policy tests.
    Failure(ProviderFailure),
}

/// Anthropic wire 的 thinking 请求参数；返回块的签名契约另由 ThinkingSignaturePolicy 决定。
/// 当前模型即使不发 thinking 字段也可能默认开启推理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThinkingMode {
    /// Send no thinking field (current models then run adaptive).
    #[default]
    Unset,
    /// `{"type": "disabled"}`.
    Off,
    /// `{"type": "adaptive"}` — explicit, for models where omitting means off.
    Adaptive,
    /// `{"type": "enabled", "budget_tokens": n}` for pre-adaptive models
    /// (rejected by current ones). Thinking spends from max_tokens, so the
    /// route asks for answer room plus the budget rather than clamping the
    /// budget; the provider writes whatever number it was handed.
    Budget(u64),
}

/// How a provider presents its credential on the wire. Both wires have a
/// conventional spelling — Messages sends `x-api-key`, the OpenAI rails send
/// `Authorization: Bearer` — but a gateway in the middle picks its own, so the
/// spelling is configuration rather than a property of the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthScheme {
    /// `x-api-key: <secret>`
    ApiKey,
    /// `Authorization: Bearer <secret>`
    Bearer,
}

/// A secret and the header that carries it, kept together because they are only
/// correct together: the scheme decides what goes on the wire, and the bare
/// secret — never the header value around it — is what `redact_secret` has to
/// match in provider-authored text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credential {
    scheme: AuthScheme,
    secret: String,
}

impl Credential {
    pub fn new(scheme: AuthScheme, secret: impl Into<String>) -> Self {
        Self {
            scheme,
            secret: secret.into(),
        }
    }

    pub fn api_key(secret: impl Into<String>) -> Self {
        Self::new(AuthScheme::ApiKey, secret)
    }

    pub fn bearer(secret: impl Into<String>) -> Self {
        Self::new(AuthScheme::Bearer, secret)
    }

    pub fn scheme(&self) -> AuthScheme {
        self.scheme
    }

    pub(crate) fn secret(&self) -> &str {
        &self.secret
    }

    pub(crate) fn apply(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.scheme {
            AuthScheme::ApiKey => req.header("x-api-key", &self.secret),
            AuthScheme::Bearer => req.bearer_auth(&self.secret),
        }
    }
}

/// One knob, rendered. `effort` is what the user chose; `thinking` is what that
/// choice became for the model it is being sent to. They travel together because
/// they are two halves of one setting — a model reads its reasoning depth from
/// one field or the other, never both — and resolving which is the route's job,
/// not the renderer's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reasoning {
    pub effort: Option<ReasoningEffort>,
    pub thinking: ThinkingMode,
}

impl Reasoning {
    pub fn new(effort: Option<ReasoningEffort>, thinking: ThinkingMode) -> Self {
        Self { effort, thinking }
    }
}

/// The Chat body field that carries the request's output cap. Official OpenAI
/// reasoning models accept only `max_completion_tokens` and refuse
/// `max_tokens`; compat gateways are usually the other way round. It is
/// therefore per-provider configuration, and the compat spelling is the
/// default so no existing profile changes meaning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChatOutputCapField {
    #[default]
    MaxTokens,
    MaxCompletionTokens,
}

impl ChatOutputCapField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MaxTokens => "max_tokens",
            Self::MaxCompletionTokens => "max_completion_tokens",
        }
    }
}

pub enum Provider {
    Anthropic {
        cred: Credential,
        base: String,
        /// 最后一个工具、system、最近两条消息各占一个缓存断点，消息内跳过不可缓存块。
        /// thinking 由每次请求的模型和会话 effort 解析，不由这个开关决定。
        prompt_cache: bool,
        thinking_signature: ThinkingSignaturePolicy,
    },
    OpenAiCompat {
        cred: Credential,
        base: String,
        output_cap_field: ChatOutputCapField,
    },
    /// OpenAI Responses API (`/responses`), stateless: `store: false`, with
    /// reasoning carried across requests via encrypted_content blobs riding
    /// in `Thinking.signature`.
    OpenAiResponses { cred: Credential, base: String },
    /// Scripted turns for keyless end-to-end runs; each `stream()` call pops one turn.
    Mock {
        turns: Mutex<VecDeque<MockTurn>>,
        /// Requests as seen, shared out by `mock_recording`.
        seen: Arc<Mutex<Vec<MockRequest>>>,
    },
}

pub(crate) fn parse_sse_json(rail: &str, data: &str) -> Result<Value, ProviderFailure> {
    serde_json::from_str(data)
        .map_err(|error| ProviderFailure::protocol(format!("{rail} malformed SSE JSON: {error}")))
}

/// Faithfully surface a stream-level error's identifier: prefer the machine
/// `code`, then the `type`, then "unknown". Proxies send transient errors as a
/// bare `{type}` with no code, so both are consulted.
pub(crate) fn error_label(error: &Value) -> &str {
    error["code"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .unwrap_or("unknown")
}

/// The relay's own sentence about what went wrong, which `error_label` throws
/// away. Without it a note reads `stream error (server_error)` and the reader
/// cannot tell an overloaded upstream from a rejected request.
///
/// Redacted through the same primitive as an HTTP error body and bounded on top
/// of it: this text is written by whoever relayed it, at whatever length they
/// chose, and it lands in a note the TUI renders.
pub(crate) fn error_detail(error: &Value, secret: &str) -> Option<String> {
    let message = error["message"].as_str()?.trim();
    if message.is_empty() {
        return None;
    }
    let safe = stream::redact_secret(message, secret)?;
    Some(kloop_protocol::clip_chars(&safe, MAX_ERROR_DETAIL_CHARS, "…").into_owned())
}

const MAX_ERROR_DETAIL_CHARS: usize = 300;

/// Per-rail failure prefix plus the field checks every adapter needs. The three
/// rails differ in vocabulary, not in what "required" means, so the helpers
/// live here once and each module carries its own [`Rail`].
#[derive(Clone, Copy)]
pub(crate) struct Rail(&'static str);

impl Rail {
    pub(crate) const fn new(name: &'static str) -> Self {
        Self(name)
    }

    pub(crate) fn protocol(self, message: impl Into<String>) -> ProviderFailure {
        ProviderFailure::protocol(format!("{} {}", self.0, message.into()))
    }

    pub(crate) fn required_str<'a>(
        self,
        value: &'a Value,
        field: &str,
    ) -> Result<&'a str, ProviderFailure> {
        value
            .as_str()
            .ok_or_else(|| self.protocol(format!("missing or invalid {field}")))
    }

    pub(crate) fn required_u64(self, value: &Value, field: &str) -> Result<u64, ProviderFailure> {
        value
            .as_u64()
            .ok_or_else(|| self.protocol(format!("missing or invalid {field}")))
    }

    pub(crate) fn event_type<'a>(
        self,
        frame: &sse::SseFrame,
        value: &'a Value,
    ) -> Result<&'a str, ProviderFailure> {
        let kind = self.required_str(&value["type"], "event type")?;
        if let Some(wire) = frame.event.as_deref()
            && wire != kind
        {
            return Err(self.protocol("SSE event name did not match payload type"));
        }
        Ok(kind)
    }
}

/// The display families that share the sink's single text/reasoning channel.
/// Anthropic and Responses both refuse a second open block of the same family:
/// no canonical identity exists to attach its deltas to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayKind {
    Text,
    Reasoning,
}

/// Whether `opening` would be a second open display block of its family.
pub(crate) fn display_conflict(
    open: impl Iterator<Item = Option<DisplayKind>>,
    opening: Option<DisplayKind>,
) -> bool {
    opening.is_some() && open.flatten().any(|kind| Some(kind) == opening)
}

/// How a rail treats an empty identity string while streaming.
#[derive(Clone, Copy)]
pub(crate) enum EmptyIdentity {
    /// Chat streams open a call with an empty id/name and fill it in later.
    Deferred,
    /// Responses ids are required the first time they appear.
    Rejected,
}

/// Lock a wire identity field: the first non-empty value wins, and a later
/// different one is a protocol violation. `empty` selects what an empty string
/// means on this rail.
pub(crate) fn lock_identity(
    rail: Rail,
    slot: &mut Option<String>,
    value: &Value,
    field: &str,
    empty: EmptyIdentity,
) -> Result<(), ProviderFailure> {
    if value.is_null() {
        return Ok(());
    }
    let value = match empty {
        EmptyIdentity::Deferred => value
            .as_str()
            .ok_or_else(|| rail.protocol(format!("tool {field} was not a string")))?,
        EmptyIdentity::Rejected => rail.required_str(value, field)?,
    };
    if value.is_empty() {
        return match empty {
            EmptyIdentity::Deferred => Ok(()),
            EmptyIdentity::Rejected => Err(rail.protocol(format!("{field} was empty"))),
        };
    }
    match slot {
        Some(current) if current != value => Err(rail.protocol(format!("{field} changed"))),
        Some(_) => Ok(()),
        None => {
            *slot = Some(value.to_string());
            Ok(())
        }
    }
}

/// The usage report the two OpenAI-shaped rails send under different names.
/// Both count cached tokens inside the prompt count; canonical usage keeps them
/// separate, so subtract.
pub(crate) struct UsageFields {
    pub prompt: &'static str,
    pub output: &'static str,
    pub details: &'static str,
}

pub(crate) fn openai_usage(
    rail: Rail,
    usage: &Value,
    fields: UsageFields,
) -> Result<Usage, ProviderFailure> {
    let prompt = rail.required_u64(&usage[fields.prompt], fields.prompt)?;
    let output = rail.required_u64(&usage[fields.output], fields.output)?;
    let cached = cached_tokens(rail, usage, fields.details)?;
    if cached > prompt {
        return Err(rail.protocol(format!("cached_tokens exceeded {}", fields.prompt)));
    }
    Ok(Usage {
        input_tokens: prompt - cached,
        output_tokens: output,
        cache_read_input_tokens: cached,
        cache_creation_input_tokens: 0,
    })
}

/// The cached part of the prompt count. The details block absent or null means
/// "no hit reported" and reads as 0; an object without the count says the same.
/// A block or count of another type is bad data — chained indexing would turn a
/// string or an array into `Null` and silently report a cache miss.
fn cached_tokens(rail: Rail, usage: &Value, details_key: &str) -> Result<u64, ProviderFailure> {
    let details = &usage[details_key];
    if details.is_null() {
        return Ok(0);
    }
    if !details.is_object() {
        return Err(rail.protocol(format!("{details_key} was not an object")));
    }
    match &details["cached_tokens"] {
        Value::Null => Ok(0),
        other => other
            .as_u64()
            .ok_or_else(|| rail.protocol("cached_tokens was not an integer")),
    }
}

/// A canonical base64 image as the `data:` URL both OpenAI-shaped rails put on
/// the wire, wrapped as `image_url` (Chat) or `input_image` (Responses).
pub(crate) fn image_data_url(source: &ImageSource) -> String {
    let ImageSource::Base64 { media_type, data } = source;
    format!("data:{media_type};base64,{data}")
}

/// The model-visible marker on a failed tool result.
pub(crate) fn error_prefixed(text: String, is_error: bool) -> String {
    if is_error {
        format!("[error] {text}")
    } else {
        text
    }
}

/// Name, description and schema — the part every tool definition shares. The
/// rails differ only in how they wrap it: `function` on Chat, flat on
/// Responses.
pub(crate) fn tool_fields(tool: &ToolDef) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.schema,
    })
}

/// Tool identity from completed blocks, kept without the blocks themselves.
/// Only the checks below need it, and a completed `write_file` call can carry
/// an entire file in its input.
#[derive(Default)]
pub(crate) struct CompletedToolCalls(Vec<CompletedCall>);

struct CompletedCall {
    id: String,
    name: String,
    object_input: bool,
}

impl CompletedToolCalls {
    pub(crate) fn record(&mut self, block: &AssistantBlock) {
        // An unreadable call is still a call: it owns an id, it will be paired
        // with a tool_result, and the identity rules below are about the wire,
        // which the model's broken JSON says nothing about.
        let (id, name, object_input) = match block {
            AssistantBlock::ToolUse { id, name, input } => (id, name, input.is_object()),
            AssistantBlock::InvalidToolUse { id, name, .. } => (id, name, true),
            AssistantBlock::Text { .. }
            | AssistantBlock::Thinking { .. }
            | AssistantBlock::RedactedThinking { .. } => return,
        };
        self.0.push(CompletedCall {
            id: id.clone(),
            name: name.clone(),
            object_input,
        });
    }

    fn validate(&self, rail: &str) -> Result<(), ProviderFailure> {
        let mut tool_ids = HashSet::new();
        for call in &self.0 {
            if !call.object_input {
                return Err(ProviderFailure::protocol(format!(
                    "{rail} completed tool {} with non-object input",
                    call.name
                )));
            }
            if call.id.is_empty() || call.name.is_empty() {
                return Err(ProviderFailure::protocol(format!(
                    "{rail} completed a tool call with an empty identity"
                )));
            }
            if !tool_ids.insert(&call.id) {
                return Err(ProviderFailure::protocol(format!(
                    "{rail} completed duplicate tool call id"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_against(
        &self,
        rail: &str,
        outcome: &AssistantOutcome,
    ) -> Result<(), ProviderFailure> {
        self.validate(rail)?;
        match (
            matches!(outcome, AssistantOutcome::ToolUse),
            !self.0.is_empty(),
        ) {
            (true, false) => Err(ProviderFailure::protocol(format!(
                "{rail} reported tool use without a completed tool call"
            ))),
            (false, true) => Err(ProviderFailure::protocol(format!(
                "{rail} completed a tool call for a non-tool outcome"
            ))),
            _ => Ok(()),
        }
    }
}

fn validate_assistant_blocks(
    rail: &str,
    blocks: &[AssistantBlock],
) -> Result<bool, ProviderFailure> {
    let mut calls = CompletedToolCalls::default();
    for block in blocks {
        calls.record(block);
    }
    calls.validate(rail)?;
    Ok(!calls.0.is_empty())
}

pub(crate) fn validate_assistant_output(
    rail: &str,
    outcome: &AssistantOutcome,
    blocks: &[AssistantBlock],
) -> Result<(), ProviderFailure> {
    let mut calls = CompletedToolCalls::default();
    for block in blocks {
        calls.record(block);
    }
    calls.validate_against(rail, outcome)
}

/// A value the provider sent (an event type, a finish reason, an error label)
/// quoted in a failure or a recorded outcome. Redacted before it is bounded —
/// clipping first could keep a prefix of the credential — and bounded so a
/// broken stream cannot flood the report with its own payload; one limit for
/// every rail.
///
/// When the secret is too short for [`stream::redact_secret`] to replace, a
/// value that does not contain it at all is still named: that is the same
/// guarantee substring replacement gives a long secret, and these values are
/// short identifiers a short-key local server would otherwise lose on every
/// error. A value that does contain it is dropped wholesale.
pub(crate) fn wire_value_excerpt(value: &str, secret: &str) -> String {
    let safe = match stream::redact_secret(value, secret) {
        Some(redacted) => redacted,
        None if !value.contains(secret) => value.to_string(),
        None => return "[redacted]".into(),
    };
    kloop_protocol::clip_chars(&safe, 80, "…").into_owned()
}

/// Bounded, char-boundary-safe view of what the model emitted. Long enough to
/// show a whole ordinary tool call, short enough not to flood a terminal with
/// a runaway one.
fn tool_input_excerpt(raw: &str) -> String {
    const MAX: usize = 400;
    if raw.len() <= MAX {
        return raw.to_string();
    }
    let cut = raw
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= MAX)
        .last()
        .unwrap_or(0);
    format!("{}… ({} bytes total)", &raw[..cut], raw.len())
}

/// The completed tool call for one rail, never failing on the model's own
/// mistakes. Arguments arrive as a string the model generated: invalid JSON is
/// its error to fix, not a broken wire, so an unreadable one becomes
/// [`AssistantBlock::InvalidToolUse`] and the turn hands it back instead of
/// dying. Empty arguments stay the ordinary "no parameters" call.
pub(crate) fn tool_use_block(id: String, name: String, raw: &str) -> AssistantBlock {
    const NOT_AN_OBJECT: &str = "tool arguments must be a JSON object";
    if raw.trim().is_empty() {
        return AssistantBlock::ToolUse {
            id,
            name,
            input: json!({}),
        };
    }
    let invalid = |error: String| AssistantBlock::InvalidToolUse {
        id: id.clone(),
        name: name.clone(),
        raw: tool_input_excerpt(raw),
        error,
    };
    let parsed = match serde_json::from_str::<Value>(raw) {
        Ok(input) => input,
        // Models get this string wrong at a low but real rate. `repair` reads
        // the few unambiguous mistakes and refuses the rest; what it returns
        // has still been through `serde_json`.
        Err(error) => match crate::tool_input::repair(raw) {
            Some(input) => input,
            None => return invalid(error.to_string()),
        },
    };
    if parsed.is_object() {
        AssistantBlock::ToolUse {
            id,
            name,
            input: parsed,
        }
    } else {
        invalid(NOT_AN_OBJECT.into())
    }
}

impl Provider {
    pub fn api_family(&self) -> ProviderApiFamily {
        match self {
            Self::Anthropic { .. } => ProviderApiFamily::AnthropicMessages,
            Self::OpenAiCompat { .. } => ProviderApiFamily::OpenAiChatCompletions,
            Self::OpenAiResponses { .. } => ProviderApiFamily::OpenAiResponses,
            Self::Mock { .. } => ProviderApiFamily::Mock,
        }
    }

    pub fn allows_unsigned_thinking(&self) -> bool {
        self.thinking_signature_policy() == Some(ThinkingSignaturePolicy::Optional)
    }

    pub fn thinking_signature_policy(&self) -> Option<ThinkingSignaturePolicy> {
        match self {
            Self::Anthropic {
                thinking_signature, ..
            } => Some(*thinking_signature),
            Self::OpenAiCompat { .. } | Self::OpenAiResponses { .. } | Self::Mock { .. } => None,
        }
    }

    pub fn endpoint_fingerprint_for(api_family: ProviderApiFamily, endpoint: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(format!("{api_family:?}\n{endpoint}"));
        kloop_protocol::hex_lower(&hasher.finalize())
    }

    pub fn endpoint_fingerprint(&self) -> String {
        let endpoint = match self {
            Self::Anthropic { base, .. }
            | Self::OpenAiCompat { base, .. }
            | Self::OpenAiResponses { base, .. } => base.as_str(),
            Self::Mock { .. } => "mock",
        };
        Self::endpoint_fingerprint_for(self.api_family(), endpoint)
    }

    pub fn attempt_identity(
        &self,
        provider_id: impl Into<String>,
        route_revision: u64,
        model: impl Into<String>,
    ) -> ProviderAttemptIdentity {
        ProviderAttemptIdentity {
            route_revision,
            provider_id: provider_id.into(),
            api_family: self.api_family(),
            endpoint_fingerprint: self.endpoint_fingerprint(),
            model: model.into(),
        }
    }

    /// Fixture helper for constructing a provider-produced message without a
    /// rollout. Production messages are bound by `History` from a frozen attempt.
    pub fn response_provenance(&self, model: &str) -> ProviderResponseProvenance {
        let attempt = self.attempt_identity("test", 1, model);
        ProviderResponseProvenance {
            route_revision: attempt.route_revision,
            route_boundary: 1,
            provider_id: attempt.provider_id,
            api_family: attempt.api_family,
            endpoint_fingerprint: attempt.endpoint_fingerprint,
            model: attempt.model,
        }
    }

    fn validate_attempt(&self, attempt: &ProviderAttemptIdentity) -> Result<(), ProviderFailure> {
        if attempt.api_family != self.api_family()
            || attempt.endpoint_fingerprint != self.endpoint_fingerprint()
        {
            return Err(ProviderFailure::protocol(
                "frozen provider attempt does not match the selected provider client",
            ));
        }
        Ok(())
    }

    fn validate_reasoning_replay(
        &self,
        attempt: &ProviderAttemptIdentity,
        messages: &[Message],
    ) -> Result<(), ProviderFailure> {
        self.validate_attempt(attempt)?;
        for message in messages {
            if !message.has_reasoning() {
                continue;
            }
            if !message
                .provider_provenance
                .as_ref()
                .is_some_and(|source| source.exact_replay_compatible(attempt))
            {
                return Err(ProviderFailure::protocol(
                    "reasoning replay requires the same provider route and exact model",
                ));
            }
        }
        Ok(())
    }

    pub fn mock(turns: Vec<Vec<AssistantBlock>>) -> Self {
        Self::mock_scripted(turns.into_iter().map(MockTurn::Blocks).collect())
    }

    pub fn mock_scripted(turns: Vec<MockTurn>) -> Self {
        Provider::Mock {
            turns: Mutex::new(turns.into()),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Like `mock_scripted`, but also hands back the request log.
    pub fn mock_recording(turns: Vec<MockTurn>) -> (Self, Arc<Mutex<Vec<MockRequest>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = Provider::Mock {
            turns: Mutex::new(turns.into()),
            seen: seen.clone(),
        };
        (provider, seen)
    }

    /// Compatibility test seam. Production callers use `stream_attempt` with a
    /// route receipt minted by the session provider owner.
    pub fn stream(
        self: &Arc<Self>,
        model: &str,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> ProviderStream {
        let attempt = self.attempt_identity("test", 1, model);
        self.stream_attempt(
            &attempt,
            Reasoning::default(),
            self.api_family().default_max_output_tokens(),
            /*cache_key*/ None,
            system,
            messages,
            tools,
        )
    }

    /// Start one streaming request from an immutable provider attempt. The final
    /// route/reasoning guard executes before any adapter can construct HTTP I/O.
    ///
    /// `effort` is the session's reasoning knob, passed per request rather than
    /// baked into the `Provider` so `/effort` can change it mid-conversation
    /// (the catalog hands out one cached `Provider` per configured id). `None`
    /// sends no effort field on any rail. The caller has already validated it
    /// against this rail's [`ProviderApiFamily::accepted_efforts`].
    ///
    /// `max_output_tokens` is the whole output cap this request asks for, already
    /// resolved by the route from configuration, the rail default and — for a
    /// budget-dialect model — the thinking budget. The adapter writes it into
    /// its rail's field and does no arithmetic of its own, so the number sent is
    /// the number compaction reserved against and an error can report.
    ///
    /// `cache_key` is the session-stable cache-affinity hint: the session id,
    /// shared by sampling, compaction, and sub-agents. It only steers which
    /// backend serves the request — never what the request means — so a wrong
    /// or missing value costs cache hits, not correctness. Measured against
    /// one real gateway, sending nothing makes hits a coin flip: the same 7,697-token
    /// prefix sent three times in a row cached 0, then 6,656, then 0 again.
    ///
    /// Each rail carries it the way its ecosystem expects: Responses as the
    /// `prompt_cache_key` body field (codex sends the session id there), and
    /// Anthropic as the `x-claude-code-session-id` header — that rail has no
    /// such body field, because Anthropic's own cache is prefix-keyed and
    /// workspace-scoped and needs no affinity hint. The header exists for the
    /// gateways that sit in front of it. Chat spells it the same way Responses
    /// does; see that arm for why the field rides there on acceptance rather
    /// than on a measured win.
    #[allow(clippy::too_many_arguments)]
    pub fn stream_attempt(
        self: &Arc<Self>,
        attempt: &ProviderAttemptIdentity,
        reasoning: Reasoning,
        max_output_tokens: u64,
        cache_key: Option<&str>,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> ProviderStream {
        if let Err(error) = self.validate_reasoning_replay(attempt, messages) {
            return spawn_stream(move |_sink| async move { Err(error) });
        }
        let model = attempt.model.as_str();
        let Reasoning { effort, thinking } = reasoning;
        match self.as_ref() {
            Provider::Mock { turns, seen } => {
                seen.lock().unwrap().push(MockRequest {
                    model: model.to_string(),
                    system: system.to_string(),
                    messages: messages.to_vec(),
                    tools: tools.to_vec(),
                    effort,
                    max_output_tokens,
                    cache_key: cache_key.map(str::to_string),
                });
                let turn = turns.lock().unwrap().pop_front().unwrap_or_else(|| {
                    MockTurn::Blocks(vec![AssistantBlock::Text {
                        text: "mock exhausted".into(),
                    }])
                });
                spawn_stream(move |sink| async move { run_mock_turn(turn, &sink).await })
            }
            Provider::Anthropic {
                cred,
                base,
                prompt_cache,
                thinking_signature,
            } => {
                let url = format!("{base}/v1/messages");
                let cred = cred.clone();
                let cache = *prompt_cache;
                let thinking_signature = *thinking_signature;
                let messages = match anthropic::messages_value(messages, cache, thinking_signature)
                {
                    Ok(messages) => messages,
                    Err(error) => {
                        return spawn_stream(move |_sink| async move { Err(error) });
                    }
                };
                let mut body = json!({
                    "model": model,
                    "max_tokens": max_output_tokens,
                    "system": anthropic::system_value(system, cache),
                    "messages": messages,
                    "stream": true,
                });
                // No tools is not the same as zero tools: a schema-validating
                // endpoint refuses `"tools": []`, and compaction asks for none
                // on every rail.
                if !tools.is_empty() {
                    body["tools"] = anthropic::tools_value(tools, cache);
                }
                // Effort is the only reasoning knob; `thinking` is what it
                // rendered to for this model (resolved by the catalog, which is
                // the only place that knows the model's dialect). A budget-
                // dialect model takes the whole of it there, so no effort field
                // goes on the wire — sending one is an error on exactly those
                // models.
                match thinking {
                    ThinkingMode::Budget(_) => {}
                    _ => {
                        if let Some(effort) = effort.filter(|e| *e != ReasoningEffort::None) {
                            body["output_config"] = json!({"effort": effort.as_str()});
                        }
                    }
                }
                match thinking {
                    ThinkingMode::Unset => {}
                    ThinkingMode::Off => body["thinking"] = json!({"type": "disabled"}),
                    ThinkingMode::Adaptive => body["thinking"] = json!({"type": "adaptive"}),
                    ThinkingMode::Budget(n) => {
                        body["thinking"] = json!({"type": "enabled", "budget_tokens": n});
                    }
                }
                let session = cache_key.map(str::to_string);
                spawn_stream(move |sink| async move {
                    anthropic::stream(
                        &url,
                        &cred,
                        session.as_deref(),
                        &body,
                        &sink,
                        thinking_signature,
                    )
                    .await
                })
            }
            Provider::OpenAiResponses { cred, base } => {
                let url = format!("{base}/responses");
                let cred = cred.clone();
                let input = match responses::to_input_items(messages) {
                    Ok(input) => input,
                    Err(error) => {
                        return spawn_stream(move |_sink| async move { Err(error) });
                    }
                };
                let mut body = json!({
                    "model": model,
                    "instructions": system,
                    "input": input,
                    "max_output_tokens": max_output_tokens,
                    "parallel_tool_calls": true,
                    "store": false,
                    "include": ["reasoning.encrypted_content"],
                    "stream": true,
                });
                // See the Anthropic arm: an empty array is refused by
                // schema-validating endpoints.
                if !tools.is_empty() {
                    body["tools"] = json!(
                        tools
                            .iter()
                            .map(|t| {
                                let mut def = tool_fields(t);
                                def["type"] = json!("function");
                                def
                            })
                            .collect::<Vec<_>>()
                    );
                }
                if let Some(effort) = effort {
                    body["reasoning"] = json!({"effort": effort.as_str(), "summary": "auto"});
                }
                // Empty is not a key: an unbound session would otherwise pin
                // every such run onto one shared bucket.
                if let Some(cache_key) = cache_key.filter(|key| !key.is_empty()) {
                    body["prompt_cache_key"] = json!(cache_key);
                }
                spawn_stream(move |sink| async move {
                    responses::stream(&url, &cred, &body, &sink).await
                })
            }
            Provider::OpenAiCompat {
                cred,
                base,
                output_cap_field,
            } => {
                let url = format!("{base}/chat/completions");
                let cred = cred.clone();
                let output_cap_field = *output_cap_field;
                let messages = match openai::to_openai_messages(system, messages) {
                    Ok(messages) => messages,
                    Err(error) => {
                        return spawn_stream(move |_sink| async move { Err(error) });
                    }
                };
                let mut body = json!({
                    "model": model,
                    "stream_options": {"include_usage": true},
                    "messages": messages,
                    "stream": true,
                });
                // Official reasoning endpoints reject `max_tokens` outright and
                // demand `max_completion_tokens`; compat gateways often know
                // only the older name. The profile picks.
                body[output_cap_field.as_str()] = json!(max_output_tokens);
                // See the Anthropic arm: an empty array is refused by
                // schema-validating endpoints.
                if !tools.is_empty() {
                    body["tools"] = json!(
                        tools
                            .iter()
                            .map(|t| json!({
                                "type": "function",
                                "function": tool_fields(t),
                            }))
                            .collect::<Vec<_>>()
                    );
                }
                // Only reasoning models accept this; a non-reasoning model
                // rejects it, which is why the field is absent unless the
                // session explicitly set an effort.
                if let Some(effort) = effort {
                    body["reasoning_effort"] = json!(effort.as_str());
                }
                // Same field and same empty-is-not-a-key rule as Responses,
                // and caching demonstrably works here: an identical 3,076-token
                // prompt sent three times reported `cached_tokens: 2816` on the
                // third, with prompt cost dropping ~12x. `prompt_tokens_details`
                // is absent on a miss rather than zeroed, so its absence means
                // "no hit", not "not reported" — which is why `parse_usage` in
                // `openai.rs` reads a missing or null block as 0.
                if let Some(cache_key) = cache_key.filter(|key| !key.is_empty()) {
                    body["prompt_cache_key"] = json!(cache_key);
                }
                spawn_stream(
                    move |sink| async move { openai::stream(&url, &cred, &body, &sink).await },
                )
            }
        }
    }
}

fn mock_outcome(blocks: &[AssistantBlock]) -> AssistantOutcome {
    if blocks.iter().any(|block| {
        matches!(
            block,
            AssistantBlock::ToolUse { .. } | AssistantBlock::InvalidToolUse { .. }
        )
    }) {
        AssistantOutcome::ToolUse
    } else {
        AssistantOutcome::EndTurn
    }
}

async fn run_mock_turn(
    turn: MockTurn,
    sink: &StreamSink,
) -> Result<StreamCompletion, ProviderFailure> {
    let (blocks, outcome, usage, with_deltas) = match turn {
        MockTurn::Blocks(blocks) => {
            let outcome = mock_outcome(&blocks);
            (blocks, outcome, None, true)
        }
        MockTurn::BlocksWithoutDeltas(blocks) => {
            let outcome = mock_outcome(&blocks);
            (blocks, outcome, None, false)
        }
        MockTurn::Outcome { blocks, outcome } => (blocks, outcome, None, true),
        MockTurn::Response {
            blocks,
            outcome,
            usage,
        } => (blocks, outcome, Some(usage), true),
        MockTurn::Gate {
            started,
            release,
            blocks,
        } => {
            let _ = started.send(());
            let _ = release.await;
            let outcome = mock_outcome(&blocks);
            (blocks, outcome, None, true)
        }
        MockTurn::GatedFailure {
            started,
            release,
            failure,
        } => {
            let _ = started.send(());
            let _ = release.await;
            return Err(failure);
        }
        MockTurn::DeltasThenGate { release, deltas } => {
            emit_deltas(&deltas, sink).await?;
            let _ = release.await;
            let outcome = mock_outcome(&deltas);
            // Already streamed above; completing them must not send them twice.
            (deltas, outcome, None, false)
        }
        MockTurn::Truncated(blocks) => (
            blocks,
            AssistantOutcome::OutputLimit(kloop_protocol::OutputLimitKind::MaxOutputTokens),
            None,
            true,
        ),
        MockTurn::PartialError(blocks, message) => {
            emit_deltas(&blocks, sink).await?;
            return Err(ProviderFailure::transport(message));
        }
        MockTurn::BlocksThenError(blocks, failure) => {
            validate_assistant_blocks("mock", &blocks)?;
            emit_blocks(blocks, sink).await?;
            return Err(failure);
        }
        MockTurn::Overflow => return Err(ProviderFailure::context_overflow()),
        MockTurn::Error(message) => return Err(ProviderFailure::transport(message)),
        MockTurn::Failure(failure) => return Err(failure),
    };
    validate_assistant_output("mock", &outcome, &blocks)?;
    if with_deltas {
        emit_blocks(blocks, sink).await?;
    } else {
        for block in blocks {
            sink.block_done(block).await?;
        }
    }
    Ok(StreamCompletion::new(outcome, usage))
}

async fn emit_deltas(blocks: &[AssistantBlock], sink: &StreamSink) -> Result<(), ProviderFailure> {
    for block in blocks {
        match block {
            AssistantBlock::Text { text } => sink.text_delta(text.clone()).await?,
            AssistantBlock::Thinking { thinking, .. } => {
                sink.thinking_delta(thinking.clone()).await?
            }
            AssistantBlock::RedactedThinking { .. }
            | AssistantBlock::ToolUse { .. }
            | AssistantBlock::InvalidToolUse { .. } => {}
        }
    }
    Ok(())
}

async fn emit_blocks(
    blocks: Vec<AssistantBlock>,
    sink: &StreamSink,
) -> Result<(), ProviderFailure> {
    emit_deltas(&blocks, sink).await?;
    for block in blocks {
        sink.block_done(block).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_value_excerpt_redacts_before_clipping() {
        let secret = "sk-0123456789";
        assert_eq!(
            wire_value_excerpt("Bearer sk-0123456789", secret),
            "Bearer [redacted]"
        );
        // The secret straddles the clip point: redaction must run first, or a
        // prefix of it would survive the cut.
        let long = format!("{}{secret}", "x".repeat(75));
        assert_eq!(
            wire_value_excerpt(&long, secret),
            format!("{}[reda…", "x".repeat(75))
        );
        // A short secret cannot be replaced, but a value without it is safe.
        assert_eq!(wire_value_excerpt("server_error", "abc"), "server_error");
        assert_eq!(wire_value_excerpt("key abc rejected", "abc"), "[redacted]");
        assert_eq!(wire_value_excerpt("server_error", ""), "server_error");
    }

    #[test]
    fn tool_input_requires_complete_json_object() {
        let block = |raw: &str| tool_use_block("t1".into(), "bash".into(), raw);
        let ok = |input: Value| AssistantBlock::ToolUse {
            id: "t1".into(),
            name: "bash".into(),
            input,
        };

        assert_eq!(block(""), ok(json!({})));
        assert_eq!(block("  \n"), ok(json!({})));
        assert_eq!(block(r#"{"command":"pwd"}"#), ok(json!({"command": "pwd"})));

        // A repairable mistake never becomes a failed call: one unquoted value
        // is worth a rewrite, not a whole extra sampling round.
        assert_eq!(
            block(r#"{"command": "ls", "description": 看一眼}"#),
            ok(json!({"command": "ls", "description": "看一眼"}))
        );

        // Valid JSON that is not an object is the model's mistake too, and
        // takes the same road back to it.
        for raw in ["null", "[]", "true", "1", r#""text""#] {
            assert_eq!(
                block(raw),
                AssistantBlock::InvalidToolUse {
                    id: "t1".into(),
                    name: "bash".into(),
                    raw: raw.into(),
                    error: "tool arguments must be a JSON object".into(),
                }
            );
        }

        // The text itself travels with the call: an offset alone cannot say
        // whether the model wrote it wrong or we reassembled it wrong.
        let (raw, error) = match block("{oops") {
            AssistantBlock::InvalidToolUse { raw, error, .. } => (raw, error),
            other => panic!("expected an invalid call, got {other:?}"),
        };
        assert_eq!(raw, "{oops");
        assert!(error.contains("column"), "{error}");

        let long = format!(r#"{{"command":"{}"#, "x".repeat(500));
        let AssistantBlock::InvalidToolUse { raw, .. } = block(&long) else {
            panic!("expected an invalid call");
        };
        assert!(raw.ends_with("(512 bytes total)"), "{raw}");
        assert!(raw.len() < 460, "{}", raw.len());

        // Cutting a multi-byte argument must not cut a character in half.
        let wide = format!(r#"{{"command":"{}"#, "中".repeat(300));
        let AssistantBlock::InvalidToolUse { raw, .. } = block(&wide) else {
            panic!("expected an invalid call");
        };
        assert!(raw.ends_with("(912 bytes total)"), "{raw}");
    }

    #[test]
    fn reasoning_replay_requires_exact_provider_family_and_model() {
        let reasoning = |provenance: Option<ProviderResponseProvenance>| Message {
            role: kloop_protocol::Role::Assistant,
            content: vec![kloop_protocol::ContentBlock::Thinking {
                thinking: "summary".into(),
                signature: "opaque".into(),
            }],
            provider_provenance: provenance,
            injected: None,
            subdirectory_instructions: Vec::new(),
        };
        let provider = Provider::mock(Vec::new());
        let attempt = provider.attempt_identity("test", 1, "model-a");
        let exact = provider.response_provenance("model-a");
        assert!(
            provider
                .validate_reasoning_replay(&attempt, &[reasoning(Some(exact.clone()))])
                .is_ok()
        );

        for provenance in [
            None,
            Some(ProviderResponseProvenance {
                model: "model-b".into(),
                ..exact.clone()
            }),
            Some(ProviderResponseProvenance {
                provider_id: "another-provider".into(),
                ..exact.clone()
            }),
            Some(ProviderResponseProvenance {
                api_family: ProviderApiFamily::OpenAiResponses,
                ..exact.clone()
            }),
        ] {
            let error = provider
                .validate_reasoning_replay(&attempt, &[reasoning(provenance)])
                .unwrap_err();
            assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
            assert!(!error.is_retryable());
            assert!(!error.after_semantic_output());
        }
    }

    /// Chat 推理与另外两条轨走同一判定（plan 324）：同一 provider / endpoint / 模型的
    /// 推理放行，嵌在工具结果里、没有 provenance 的推理仍拒绝。
    #[test]
    fn final_reasoning_guard_rejects_nested_but_admits_exact_chat_reasoning() {
        let mock = Provider::mock(Vec::new());
        let mock_attempt = mock.attempt_identity("test", 1, "model-a");
        let nested = Message::assistant(vec![kloop_protocol::ContentBlock::ToolResult {
            tool_use_id: "nested".into(),
            content: kloop_protocol::ToolResultContent::Blocks(vec![
                kloop_protocol::ContentBlock::Thinking {
                    thinking: "hidden".into(),
                    signature: "opaque".into(),
                },
            ]),
            is_error: false,
        }]);
        let error = mock
            .validate_reasoning_replay(&mock_attempt, &[nested])
            .unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol);

        let chat = Provider::OpenAiCompat {
            cred: Credential::bearer("unused"),
            base: "https://chat.invalid".into(),
            output_cap_field: ChatOutputCapField::MaxTokens,
        };
        // `response_provenance` 固定以 "test" 为 provider id。
        let chat_attempt = chat.attempt_identity("test", 1, "chat-model");
        let chat_reasoning = Message::assistant_from_provider(
            vec![kloop_protocol::ContentBlock::Thinking {
                thinking: "replayed on the same route".into(),
                signature: ChatReasoningSignature::Field {
                    name: ChatReasoningField::ReasoningContent,
                }
                .encode(),
            }],
            chat.response_provenance("chat-model"),
        );
        assert!(
            chat.validate_reasoning_replay(&chat_attempt, &[chat_reasoning])
                .is_ok()
        );
    }

    #[test]
    fn chat_replay_still_requires_validated_source() {
        let chat = Provider::OpenAiCompat {
            cred: Credential::bearer("unused"),
            base: "https://chat.invalid".into(),
            output_cap_field: ChatOutputCapField::MaxTokens,
        };
        let foreign = Message::assistant_from_provider(
            vec![kloop_protocol::ContentBlock::Thinking {
                thinking: "must not cross rails".into(),
                signature: "opaque".into(),
            }],
            ProviderResponseProvenance {
                route_revision: 1,
                route_boundary: 2,
                provider_id: "responses".into(),
                api_family: ProviderApiFamily::OpenAiResponses,
                endpoint_fingerprint: "responses-fingerprint".into(),
                model: "model-a".into(),
            },
        );
        let attempt = chat.attempt_identity("chat", 2, "chat-model");

        assert!(
            chat.validate_reasoning_replay(&attempt, &[foreign])
                .is_err(),
            "chat replays only reasoning the same route produced"
        );
    }

    #[tokio::test]
    async fn mock_rejects_invalid_blocks_and_outcome_mismatches_before_emitting() {
        let tool = |id: &str, input: Value| AssistantBlock::ToolUse {
            id: id.into(),
            name: "bash".into(),
            input,
        };
        let cases = vec![
            MockTurn::Outcome {
                blocks: vec![tool("", json!({}))],
                outcome: AssistantOutcome::ToolUse,
            },
            MockTurn::Outcome {
                blocks: vec![tool("t1", json!([]))],
                outcome: AssistantOutcome::ToolUse,
            },
            MockTurn::Outcome {
                blocks: vec![tool("t1", json!({})), tool("t1", json!({}))],
                outcome: AssistantOutcome::ToolUse,
            },
            MockTurn::Outcome {
                blocks: vec![AssistantBlock::Text { text: "x".into() }],
                outcome: AssistantOutcome::ToolUse,
            },
            MockTurn::Outcome {
                blocks: vec![tool("t1", json!({}))],
                outcome: AssistantOutcome::EndTurn,
            },
        ];

        for turn in cases {
            let provider = Arc::new(Provider::mock_scripted(vec![turn]));
            let mut stream = provider.stream("mock", "system", &[], &[]);
            let error = stream.recv().await.unwrap().unwrap_err();
            assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
            assert!(!error.after_semantic_output());
            assert!(stream.recv().await.is_none());
        }
    }

    #[tokio::test]
    async fn dropping_provider_stream_aborts_its_producer() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let provider = Arc::new(Provider::mock_scripted(vec![MockTurn::Gate {
            started: started_tx,
            release: release_rx,
            blocks: Vec::new(),
        }]));
        let stream = provider.stream("mock", "system", &[], &[]);
        started_rx.await.unwrap();

        drop(stream);
        tokio::task::yield_now().await;

        assert!(
            release_tx.send(()).is_err(),
            "aborting the producer must drop the gate receiver"
        );
    }
}
