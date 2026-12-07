//! Anthropic Messages native SSE adapter.

use std::collections::HashMap;
use std::collections::HashSet;

use serde_json::Value;
use serde_json::json;

use super::CompletedToolCalls;
use super::DisplayKind;
use super::ProviderFailure;
use super::SseFrames;
use super::StreamCompletion;
use super::StreamSink;
use super::ThinkingSignaturePolicy;
use super::tool_id::ToolIdRule;
use super::tool_id::WireToolIds;
use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::IncompleteReason;
use kloop_protocol::Message;
use kloop_protocol::OutputLimitKind;
use kloop_protocol::ToolDef;
use kloop_protocol::Usage;

/// The `tools` request field, with its own breakpoint on the last tool. Tools
/// render before system, and the tool set is far more stable than kloop's
/// system prompt (which embeds the date and a git snapshot): when a restart
/// changes the system, the tools prefix still reads from cache.
pub(super) fn tools_value(tools: &[ToolDef], cache: bool) -> Value {
    let mut items: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.schema,
            })
        })
        .collect();
    if cache && let Some(last) = items.last_mut() {
        last["cache_control"] = json!({"type": "ephemeral"});
    }
    Value::Array(items)
}

/// The `system` request field: a plain string without caching, or a one-block
/// array whose cache_control breakpoint caches tools + system together (the
/// request renders tools -> system -> messages, and a breakpoint covers
/// everything before it).
pub(super) fn system_value(system: &str, cache: bool) -> Value {
    if !cache {
        return Value::String(system.to_string());
    }
    json!([{
        "type": "text",
        "text": system,
        "cache_control": {"type": "ephemeral"},
    }])
}

/// 最近两条消息各占一个断点，补充服务端有限的缓存回看窗口；工具和 system 留用另两个。
/// cache_control 只注入发送视图，不持久化到历史。其他协议产生的工具 id 在这里按
/// `tool_id` 的规则转成可发送且仍能配对的 id。
pub(super) fn messages_value(
    messages: &[Message],
    cache: bool,
    thinking_signature: ThinkingSignaturePolicy,
) -> Result<Value, ProviderFailure> {
    let mut ids = WireToolIds::new(ToolIdRule::Anthropic);
    let mut rendered = Vec::with_capacity(messages.len());
    for message in messages {
        let mut content = Vec::with_capacity(message.content.len());
        for block in &message.content {
            let mut value = json!(block);
            match block {
                ContentBlock::ToolUse { id, .. } => value["id"] = json!(ids.wire(id)?),
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    value["tool_use_id"] = json!(ids.wire(tool_use_id)?);
                }
                ContentBlock::Thinking {
                    thinking,
                    signature,
                } => {
                    if thinking_signature == ThinkingSignaturePolicy::Required
                        && !thinking.is_empty()
                        && signature.is_empty()
                    {
                        return Err(RAIL.protocol("cannot replay thinking without a signature"));
                    }
                }
                ContentBlock::Text { .. }
                | ContentBlock::RedactedThinking { .. }
                | ContentBlock::Image { .. } => {}
            }
            content.push(value);
        }
        rendered.push(json!({
            "role": message.role,
            "content": content,
        }));
    }
    if cache {
        for message in rendered.iter_mut().rev().take(2) {
            // thinking 和空文本不能承载断点；无合适块时不向更早消息回填。
            if let Some(block) = message["content"].as_array_mut().and_then(|content| {
                content
                    .iter_mut()
                    .rev()
                    .find(|block| match block["type"].as_str() {
                        Some("thinking" | "redacted_thinking") => false,
                        Some("text") => block["text"].as_str().is_some_and(|text| !text.is_empty()),
                        _ => true,
                    })
            }) {
                block["cache_control"] = json!({"type": "ephemeral"});
            }
        }
    }
    Ok(Value::Array(rendered))
}

/// One in-flight content block, accumulated across its deltas.
enum BlockAcc {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        initial_input: Value,
        json: String,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    /// Arrives complete in content_block_start; no deltas follow.
    RedactedThinking {
        data: String,
    },
}

impl BlockAcc {
    fn display_kind(&self) -> Option<DisplayKind> {
        match self {
            Self::Text { .. } => Some(DisplayKind::Text),
            Self::Thinking { .. } => Some(DisplayKind::Reasoning),
            Self::ToolUse { .. } | Self::RedactedThinking { .. } => None,
        }
    }
}

const RAIL: super::Rail = super::Rail::new("anthropic");

/// A usage field a gateway may omit or send as null; both mean "not reported".
fn optional_u64(
    usage: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<Option<u64>, ProviderFailure> {
    match usage.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => RAIL.required_u64(value, field).map(Some),
    }
}

fn map_stop_reason(reason: &str) -> Result<AssistantOutcome, ProviderFailure> {
    match reason {
        "end_turn" | "stop_sequence" => Ok(AssistantOutcome::EndTurn),
        "tool_use" => Ok(AssistantOutcome::ToolUse),
        "max_tokens" => Ok(AssistantOutcome::OutputLimit(
            OutputLimitKind::MaxOutputTokens,
        )),
        "model_context_window_exceeded" => Ok(AssistantOutcome::OutputLimit(
            OutputLimitKind::ModelContextWindow,
        )),
        "refusal" => Ok(AssistantOutcome::Refused),
        "pause_turn" => Ok(AssistantOutcome::Incomplete(IncompleteReason::PauseTurn)),
        _ => Err(RAIL.protocol("returned an unknown stop reason")),
    }
}

fn start_block(content: &Value) -> Result<BlockAcc, ProviderFailure> {
    let kind = RAIL.required_str(&content["type"], "content block type")?;
    match kind {
        "text" => Ok(BlockAcc::Text {
            text: RAIL
                .required_str(&content["text"], "text block text")?
                .to_string(),
        }),
        "tool_use" => {
            let id = RAIL.required_str(&content["id"], "tool id")?;
            let name = RAIL.required_str(&content["name"], "tool name")?;
            if id.is_empty() || name.is_empty() {
                return Err(RAIL.protocol("tool id and name must be non-empty"));
            }
            let initial_input = content
                .get("input")
                .filter(|input| input.is_object())
                .cloned()
                .ok_or_else(|| RAIL.protocol("tool start input must be an object"))?;
            Ok(BlockAcc::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                initial_input,
                json: String::new(),
            })
        }
        "thinking" => Ok(BlockAcc::Thinking {
            thinking: RAIL
                .required_str(&content["thinking"], "thinking text")?
                .to_string(),
            // 签名可在后续 signature_delta 才出现，开始块不必预填空串。
            signature: match content.get("signature") {
                None => String::new(),
                Some(value) => RAIL.required_str(value, "thinking signature")?.to_string(),
            },
        }),
        "redacted_thinking" => Ok(BlockAcc::RedactedThinking {
            data: RAIL
                .required_str(&content["data"], "redacted thinking data")?
                .to_string(),
        }),
        _ => Err(RAIL.protocol("returned an unsupported content block type")),
    }
}

fn finish_block(
    acc: BlockAcc,
    thinking_signature: ThinkingSignaturePolicy,
) -> Result<AssistantBlock, ProviderFailure> {
    match acc {
        BlockAcc::Text { text } => Ok(AssistantBlock::Text { text }),
        BlockAcc::ToolUse {
            id,
            name,
            initial_input,
            json,
        } => {
            if json.trim().is_empty() {
                return Ok(AssistantBlock::ToolUse {
                    id,
                    name,
                    input: initial_input,
                });
            }
            if initial_input
                .as_object()
                .is_some_and(|object| !object.is_empty())
            {
                return Err(RAIL.protocol("tool input appeared in both start and delta events"));
            }
            Ok(crate::tool_use_block(id, name, &json))
        }
        BlockAcc::Thinking {
            thinking,
            signature,
        } => {
            if thinking_signature == ThinkingSignaturePolicy::Required
                && !thinking.is_empty()
                && signature.is_empty()
            {
                return Err(RAIL.protocol("thinking signature is empty at block completion"));
            }
            Ok(AssistantBlock::Thinking {
                thinking,
                signature,
            })
        }
        BlockAcc::RedactedThinking { data } => Ok(AssistantBlock::RedactedThinking { data }),
    }
}

/// The gateway-facing session header. Anthropic's own endpoint has no
/// prompt-cache routing knob — its cache is prefix-keyed and workspace-scoped,
/// so affinity is the platform's problem, not ours. A gateway in the middle is
/// a different story: it needs a stable per-conversation id to route on, and
/// Claude Code's gateway protocol names this header for exactly that ("use it
/// to aggregate all requests from one session without parsing the body"), so
/// existing gateways already key off it. kloop follows that convention rather
/// than inventing a name nothing reads.
const SESSION_HEADER: &str = "x-claude-code-session-id";

pub(super) async fn stream(
    url: &str,
    cred: &crate::Credential,
    session: Option<&str>,
    body: &Value,
    sink: &StreamSink,
    thinking_signature: ThinkingSignaturePolicy,
) -> Result<StreamCompletion, ProviderFailure> {
    let mut req = cred
        .apply(crate::http_client().post(url))
        .header("anthropic-version", "2023-06-01");
    // A session id only has to be a safe filename, so it can hold bytes that do
    // not belong in a header: `HeaderValue` would accept a non-ASCII id as
    // obs-text rather than reject it, and obs-text is deprecated and handled
    // unevenly by proxies — precisely the hop this header exists for. Empty is
    // not a session either, and HTTP would accept that too. Both are dropped:
    // the header is a routing hint, so losing it costs cache affinity, while
    // sending one a gateway chokes on costs the request.
    if let Some(value) = session
        .filter(|id| !id.is_empty() && id.is_ascii())
        .and_then(|id| reqwest::header::HeaderValue::from_str(id).ok())
    {
        req = req.header(SESSION_HEADER, value);
    }
    let req = req.json(body);
    let resp = crate::send_checked(req, "anthropic", url, cred.secret()).await?;

    let mut frames = SseFrames::new(resp.bytes_stream());
    let mut started = false;
    let mut open: HashMap<u64, BlockAcc> = HashMap::new();
    let mut seen_indices = HashSet::new();
    let mut completed = CompletedToolCalls::default();
    let mut outcome: Option<AssistantOutcome> = None;
    let mut completion = None;
    let mut input_tokens = None;
    let mut output_tokens = None;
    let mut cache_read = 0;
    let mut cache_creation = 0;

    while let Some(frame) = frames.next().await? {
        let value = crate::parse_sse_json("anthropic", &frame.data)?;
        let event = RAIL.event_type(&frame, &value)?;
        if completion.is_some() && event != "ping" {
            return Err(RAIL.protocol("semantic event arrived after message_stop"));
        }
        match event {
            "message_start" => {
                if started {
                    return Err(RAIL.protocol("received duplicate message_start"));
                }
                if outcome.is_some() || !open.is_empty() || !seen_indices.is_empty() {
                    return Err(RAIL.protocol("received message_start after message content"));
                }
                let usage = value["message"]["usage"]
                    .as_object()
                    .ok_or_else(|| RAIL.protocol("message_start missing usage"))?;
                input_tokens = Some(RAIL.required_u64(
                    usage.get("input_tokens").unwrap_or(&Value::Null),
                    "input_tokens",
                )?);
                cache_read = optional_u64(usage, "cache_read_input_tokens")?.unwrap_or(0);
                cache_creation = optional_u64(usage, "cache_creation_input_tokens")?.unwrap_or(0);
                started = true;
            }
            "content_block_start" => {
                if !started {
                    return Err(RAIL.protocol("content block arrived before message_start"));
                }
                if outcome.is_some() {
                    return Err(RAIL.protocol("content block arrived after message_delta"));
                }
                let index = RAIL.required_u64(&value["index"], "content block index")?;
                if !seen_indices.insert(index) {
                    return Err(RAIL.protocol("content block index was started more than once"));
                }
                let content = &value["content_block"];
                if !content.is_object() {
                    return Err(RAIL.protocol("content_block_start missing content_block"));
                }
                let acc = start_block(content)?;
                let display_kind_open = super::display_conflict(
                    open.values().map(BlockAcc::display_kind),
                    acc.display_kind(),
                );
                if display_kind_open {
                    return Err(
                        RAIL.protocol("concurrent display blocks had no canonical identity")
                    );
                }
                open.insert(index, acc);
            }
            "content_block_delta" => {
                if !started {
                    return Err(RAIL.protocol("content delta arrived before message_start"));
                }
                if outcome.is_some() {
                    return Err(RAIL.protocol("content delta arrived after message_delta"));
                }
                let index = RAIL.required_u64(&value["index"], "content block index")?;
                let acc = open
                    .get_mut(&index)
                    .ok_or_else(|| RAIL.protocol("content delta referenced a non-open block"))?;
                let delta = &value["delta"];
                if !delta.is_object() {
                    return Err(RAIL.protocol("content delta missing delta object"));
                }
                let kind = RAIL.required_str(&delta["type"], "content delta type")?;
                match (kind, acc) {
                    ("text_delta", BlockAcc::Text { text }) => {
                        let piece = RAIL.required_str(&delta["text"], "text delta text")?;
                        text.push_str(piece);
                        if !piece.is_empty() {
                            sink.text_delta(piece.to_string()).await?;
                        }
                    }
                    ("input_json_delta", BlockAcc::ToolUse { json, .. }) => {
                        json.push_str(
                            RAIL.required_str(&delta["partial_json"], "tool input JSON delta")?,
                        );
                    }
                    ("thinking_delta", BlockAcc::Thinking { thinking, .. }) => {
                        let piece = RAIL.required_str(&delta["thinking"], "thinking delta text")?;
                        thinking.push_str(piece);
                        if !piece.is_empty() {
                            sink.thinking_delta(piece.to_string()).await?;
                        }
                    }
                    ("signature_delta", BlockAcc::Thinking { signature, .. }) => {
                        signature.push_str(
                            RAIL.required_str(&delta["signature"], "thinking signature delta")?,
                        );
                    }
                    _ => return Err(RAIL.protocol("content delta type did not match its block")),
                }
            }
            "content_block_stop" => {
                if !started {
                    return Err(RAIL.protocol("content block stop arrived before message_start"));
                }
                if outcome.is_some() {
                    return Err(RAIL.protocol("content block stop arrived after message_delta"));
                }
                let index = RAIL.required_u64(&value["index"], "content block index")?;
                let acc = open.remove(&index).ok_or_else(|| {
                    RAIL.protocol("content block stop referenced a non-open block")
                })?;
                let block = finish_block(acc, thinking_signature)?;
                if block.has_semantic_payload() {
                    completed.record(&block);
                    sink.block_done(block).await?;
                }
            }
            "message_delta" => {
                if !started {
                    return Err(RAIL.protocol("message_delta arrived before message_start"));
                }
                if outcome.is_some() {
                    return Err(RAIL.protocol("received duplicate message_delta stop reason"));
                }
                if !open.is_empty() {
                    return Err(
                        RAIL.protocol("message_delta arrived with unfinished content blocks")
                    );
                }
                let reason =
                    RAIL.required_str(&value["delta"]["stop_reason"], "message stop reason")?;
                outcome = Some(map_stop_reason(reason)?);
                let usage = value["usage"]
                    .as_object()
                    .ok_or_else(|| RAIL.protocol("message_delta missing usage"))?;
                output_tokens = Some(RAIL.required_u64(
                    usage.get("output_tokens").unwrap_or(&Value::Null),
                    "output_tokens",
                )?);
                // A gateway may fill message_start with zeros and report the
                // cumulative input/cache counts here instead. A later report
                // wins, as with a repeated Chat usage frame.
                if let Some(value) = optional_u64(usage, "input_tokens")? {
                    input_tokens = Some(value);
                }
                if let Some(value) = optional_u64(usage, "cache_read_input_tokens")? {
                    cache_read = value;
                }
                if let Some(value) = optional_u64(usage, "cache_creation_input_tokens")? {
                    cache_creation = value;
                }
            }
            "message_stop" => {
                if !started {
                    return Err(RAIL.protocol("message_stop arrived before message_start"));
                }
                if !open.is_empty() {
                    return Err(
                        RAIL.protocol("message_stop arrived with unfinished content blocks")
                    );
                }
                let outcome = outcome
                    .take()
                    .ok_or_else(|| RAIL.protocol("message_stop arrived before message_delta"))?;
                completed.validate_against("anthropic", &outcome)?;
                let usage = Some(Usage {
                    input_tokens: input_tokens
                        .ok_or_else(|| RAIL.protocol("missing final input token usage"))?,
                    output_tokens: output_tokens
                        .ok_or_else(|| RAIL.protocol("missing final output token usage"))?,
                    cache_read_input_tokens: cache_read,
                    cache_creation_input_tokens: cache_creation,
                });
                completion = Some(StreamCompletion::new(outcome, usage));
            }
            "ping" => {}
            "error" => {
                return Err(crate::classify::stream_failure(
                    "anthropic",
                    crate::error_label(&value["error"]),
                    &value["error"],
                    cred.secret(),
                ));
            }
            _ => return Err(RAIL.protocol("returned an unknown semantic event")),
        }
        if completion.is_some() {
            frames.stop();
        }
    }

    if let Some(completion) = completion {
        return Ok(completion);
    }
    Err(ProviderFailure::incomplete_protocol(
        "anthropic stream ended before message_stop",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kloop_protocol::ImageSource;
    use kloop_protocol::Role;

    fn call(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.into(),
            name: "read_file".into(),
            input: json!({"path": "a"}),
        }
    }

    fn result(id: &str) -> Message {
        Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: "ok".into(),
            is_error: false,
        }])
    }

    #[test]
    fn recent_cache_breakpoints_cover_a_large_tool_round() {
        let calls: Vec<_> = (0..12)
            .map(|index| call(&format!("call_{index}")))
            .collect();
        let mut results: Vec<_> = (0..12)
            .map(|index| ContentBlock::ToolResult {
                tool_use_id: format!("call_{index}"),
                content: "ok".into(),
                is_error: false,
            })
            .collect();
        results.extend((0..24).map(|index| ContentBlock::Text {
            text: format!("context {index}"),
        }));
        let mut expected = json!([
            {"role": "user", "content": [{"type": "text", "text": "stable prefix"}]},
            {"role": "assistant", "content": calls},
            {"role": "user", "content": results},
        ]);
        let messages = vec![
            Message::user_text("stable prefix"),
            Message::assistant(calls),
            Message::tool_results(results),
        ];
        assert_eq!(
            messages_value(&messages, false, ThinkingSignaturePolicy::Required).unwrap(),
            expected
        );
        expected[1]["content"][11]["cache_control"] = json!({"type": "ephemeral"});
        expected[2]["content"][35]["cache_control"] = json!({"type": "ephemeral"});
        assert_eq!(
            messages_value(&messages, true, ThinkingSignaturePolicy::Required).unwrap(),
            expected
        );
    }

    #[test]
    fn recent_cache_breakpoints_skip_ineligible_blocks_without_backfilling() {
        for (tail, cache_index) in [
            (
                vec![
                    ContentBlock::Text {
                        text: "answer".into(),
                    },
                    ContentBlock::Thinking {
                        thinking: "thought".into(),
                        signature: "sig".into(),
                    },
                    ContentBlock::RedactedThinking {
                        data: "hidden".into(),
                    },
                    ContentBlock::Text {
                        text: String::new(),
                    },
                ],
                Some(0),
            ),
            (
                vec![
                    ContentBlock::Thinking {
                        thinking: String::new(),
                        signature: "sig".into(),
                    },
                    ContentBlock::RedactedThinking {
                        data: "hidden".into(),
                    },
                ],
                None,
            ),
            (
                vec![ContentBlock::Text {
                    text: String::new(),
                }],
                None,
            ),
            (vec![], None),
        ] {
            let recent = vec![
                ContentBlock::Text {
                    text: "recent".into(),
                },
                ContentBlock::Text {
                    text: String::new(),
                },
            ];
            let mut expected = json!([
                {"role": "user", "content": [{"type": "text", "text": "old"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "old answer"}]},
                {"role": "user", "content": recent},
                {"role": "assistant", "content": tail},
            ]);
            let messages = vec![
                Message::user_text("old"),
                Message::assistant(vec![ContentBlock::Text {
                    text: "old answer".into(),
                }]),
                Message::tool_results(recent),
                Message::assistant(tail),
            ];
            assert_eq!(
                messages_value(&messages, false, ThinkingSignaturePolicy::Required).unwrap(),
                expected
            );
            expected[2]["content"][0]["cache_control"] = json!({"type": "ephemeral"});
            if let Some(index) = cache_index {
                expected[3]["content"][index]["cache_control"] = json!({"type": "ephemeral"});
            }
            assert_eq!(
                messages_value(&messages, true, ThinkingSignaturePolicy::Required).unwrap(),
                expected
            );
        }
    }

    /// A chat service's ids arrive on this rail after a switch: each call and
    /// its result are rewritten to the same legal id, the id that service
    /// reuses in a later turn is rewritten the same way again, and a native
    /// id is left alone. Projecting twice gives the same bytes.
    #[test]
    fn ids_another_rail_minted_go_out_legal_and_paired() {
        let messages = vec![
            Message::user_text("read a twice"),
            Message::assistant(vec![call("functions.read_file:0")]),
            result("functions.read_file:0"),
            Message::assistant(vec![call("functions.read_file:0")]),
            result("functions.read_file:0"),
            Message::assistant(vec![call("toolu_01ABCdef")]),
            result("toolu_01ABCdef"),
        ];
        let wire_call = |id: &str| {
            json!({
                "role": "assistant",
                "content": [{"type": "tool_use", "id": id, "name": "read_file", "input": {"path": "a"}}],
            })
        };
        let wire_result = |id: &str| {
            json!({
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}],
            })
        };
        let rewritten = "functions_read_file_0_f9cc2c7822d54220";
        let projected =
            messages_value(&messages, false, ThinkingSignaturePolicy::Required).unwrap();
        assert_eq!(
            projected,
            json!([
                {"role": "user", "content": [{"type": "text", "text": "read a twice"}]},
                wire_call(rewritten),
                wire_result(rewritten),
                wire_call(rewritten),
                wire_result(rewritten),
                wire_call("toolu_01ABCdef"),
                wire_result("toolu_01ABCdef"),
            ])
        );
        assert_eq!(
            messages_value(&messages, false, ThinkingSignaturePolicy::Required).unwrap(),
            projected
        );
    }

    /// Pairing a result with the wrong call is worse than not sending: the
    /// request fails before any I/O.
    #[test]
    fn two_ids_that_would_go_out_as_one_fail_the_projection() {
        let messages = vec![
            Message::assistant(vec![call("a.b")]),
            result("a.b"),
            Message::assistant(vec![call("a_b_2e7336dc8eba87ef")]),
            result("a_b_2e7336dc8eba87ef"),
        ];
        assert_eq!(
            messages_value(&messages, false, ThinkingSignaturePolicy::Required),
            Err(ProviderFailure::protocol(
                "anthropic tool call ids \"a.b\" and \"a_b_2e7336dc8eba87ef\" would both go out as \"a_b_2e7336dc8eba87ef\""
            ))
        );
    }

    /// The anthropic adapter serializes the protocol raw, so an image block
    /// reaches the wire as `{type:"image", source:{type:"base64", …}}`. The
    /// moving cache breakpoint may land on it (it is not a thinking block).
    #[test]
    fn image_block_serializes_and_takes_cache_breakpoint() {
        let messages = vec![Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text {
                    text: "what is this".into(),
                },
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "aGk=".into(),
                    },
                },
            ],
            provider_provenance: None,
            injected: None,
            subdirectory_instructions: Vec::new(),
        }];
        assert_eq!(
            messages_value(&messages, true, ThinkingSignaturePolicy::Required).unwrap(),
            json!([{
                "role": "user",
                "content": [
                    {"type": "text", "text": "what is this"},
                    {
                        "type": "image",
                        "source": {"type": "base64", "media_type": "image/png", "data": "aGk="},
                        "cache_control": {"type": "ephemeral"},
                    },
                ],
            }])
        );
    }

    /// A tool that read an image (slice 2) lands its image natively inside
    /// `tool_result.content` as an array — Anthropic's own shape, so the raw
    /// serialization is already correct and no adapter work is needed.
    #[test]
    fn tool_result_image_serializes_natively() {
        let messages = vec![Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: kloop_protocol::ToolResultContent::Blocks(vec![ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "aGk=".into(),
                },
            }]),
            is_error: false,
        }])];
        assert_eq!(
            messages_value(&messages, false, ThinkingSignaturePolicy::Required).unwrap(),
            json!([{
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "t1",
                    "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
                    ],
                }],
            }])
        );
    }
}
