//! OpenAI-compat chat/completions adapter: translates the canonical history
//! to chat messages and the tool_calls delta stream back into StreamEvents.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::ProviderFailure;
use super::SseFrames;
use super::StreamCompletion;
use super::StreamSink;
use super::chat_reasoning::ChatReasoningField;
use super::chat_reasoning::ChatReasoningSignature;
use super::chat_reasoning::StreamedReplay;
use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::ImageSource;
use kloop_protocol::Message;
use kloop_protocol::OutputLimitKind;
use kloop_protocol::Role;
use kloop_protocol::ToolResultContent;

/// Left in the `tool` message when its image is relocated to a trailing user
/// message (the `tool` role cannot carry images).
const IMAGE_RELOCATED_PLACEHOLDER: &str =
    "[tool output contains image data attached in the following message]";

/// How long the rail keeps reading after `finish_reason`. The `include_usage`
/// report lands one flush later (and `[DONE]` after it), so this only covers a
/// flush gap; a gateway that closes without `[DONE]` costs at most this much.
/// Timing out is not an error — the outcome is already known, only the usage
/// is lost, and the next request starts from an estimate.
const FINISH_TAIL_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether a failure to read the next tail frame can be ignored once the
/// outcome is in hand. A connection that ends or idles mid-frame — including
/// the unterminated `[DONE]` residue — changes nothing about the answer. A
/// complete frame the parser rejected (invalid UTF-8, an oversized frame) or a
/// body over the response cap is bad data and still fails closed.
fn tail_interruption(error: &ProviderFailure) -> bool {
    match error.kind() {
        crate::ProviderFailureKind::Transport | crate::ProviderFailureKind::Timeout { .. } => true,
        // The retryable form of Protocol is `incomplete_protocol`, which the
        // parser raises for an unterminated EOF residue.
        crate::ProviderFailureKind::Protocol => error.is_retryable(),
        _ => false,
    }
}

/// One chat/completions `image_url` data-URL part from a canonical image source.
fn image_url_part(source: &ImageSource) -> Value {
    json!({
        "type": "image_url",
        "image_url": {
            "url": crate::image_data_url(source),
            "detail": "auto",
        },
    })
}

/// Split a tool_result's block array into (joined text, image_url parts): text
/// blocks are concatenated for the `tool` message; images become parts for the
/// relocated user message.
fn split_blocks_for_chat(blocks: &[ContentBlock]) -> Result<(String, Vec<Value>), ProviderFailure> {
    let mut text = String::new();
    let mut images = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text: t } => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
            ContentBlock::Image { source } => images.push(image_url_part(source)),
            ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {
                return Err(RAIL.protocol(
                    "received reasoning that was not removed by the authorized request view",
                ));
            }
            ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. } => {}
        }
    }
    Ok((text, images))
}

/// Translate canonical (Anthropic-shaped) history into chat/completions messages.
/// Tool-call ids go out verbatim: the services measured on this rail took any
/// id, and it is their ids the other rails have to translate (`tool_id`).
pub(super) fn to_openai_messages(
    system: &str,
    messages: &[Message],
) -> Result<Vec<Value>, ProviderFailure> {
    let mut out = vec![json!({"role": "system", "content": system})];
    for msg in messages {
        match msg.role {
            Role::Assistant => {
                let mut text = String::new();
                let mut tool_calls = Vec::new();
                let mut reasoning = Vec::new();
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text: t } => text.push_str(t),
                        ContentBlock::ToolUse { id, name, input } => tool_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": serde_json::to_string(input).unwrap_or_default(),
                            },
                        })),
                        // 来源已由 core 的请求投影按路由核对过；这里只认本轨写出的签名，
                        // 其余推理本该在投影里剥掉，到这一步是防御性拒绝。
                        ContentBlock::Thinking {
                            thinking,
                            signature,
                        } => {
                            let replay =
                                ChatReasoningSignature::decode(signature).ok_or_else(|| {
                                    RAIL.protocol(
                                        "received reasoning without a chat replay signature",
                                    )
                                })?;
                            reasoning.push((thinking.as_str(), replay));
                        }
                        ContentBlock::RedactedThinking { .. } => {
                            return Err(RAIL.protocol(
                                "received redacted reasoning, which the chat rail cannot carry",
                            ));
                        }
                        // Assistant messages never carry images (top-level
                        // images ride on user messages).
                        ContentBlock::ToolResult { .. } | ContentBlock::Image { .. } => {}
                    }
                }
                // 只有推理的消息（例如推理途中撞上输出上限）不发：Chat 要求 assistant
                // 至少有正文或工具调用，pi 同样跳过。回放之前，投影剥掉推理后也会丢掉它。
                if text.is_empty() && tool_calls.is_empty() {
                    continue;
                }
                let mut m = json!({"role": "assistant"});
                m["content"] = if text.is_empty() {
                    Value::Null
                } else {
                    Value::String(text)
                };
                if !tool_calls.is_empty() {
                    m["tool_calls"] = Value::Array(tool_calls);
                }
                super::chat_reasoning::write_replay(&mut m, &reasoning);
                out.push(m);
            }
            Role::User => {
                // Tool results must directly follow the assistant tool_calls
                // message, so they go first; trailing text/images become a
                // user msg. Images embedded in a tool_result can't ride the
                // `tool` role (chat/completions forbids it), so they are
                // RELOCATED to their own trailing user message — pushed after
                // every tool message so the tool-message-adjacency rule holds.
                let mut text = String::new();
                let mut images = Vec::new();
                let mut relocated: Vec<Value> = Vec::new();
                for block in &msg.content {
                    match block {
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => {
                            let (mut tool_text, image_parts) = match content {
                                ToolResultContent::Text(s) => (s.clone(), Vec::new()),
                                ToolResultContent::Blocks(blocks) => split_blocks_for_chat(blocks)?,
                            };
                            // The tool message keeps the text and points at the
                            // relocated image so the model connects the two.
                            if !image_parts.is_empty() {
                                if !tool_text.is_empty() {
                                    tool_text.push('\n');
                                }
                                tool_text.push_str(IMAGE_RELOCATED_PLACEHOLDER);
                            }
                            let tool_text = crate::error_prefixed(tool_text, *is_error);
                            out.push(json!({
                                "role": "tool",
                                "tool_call_id": tool_use_id,
                                "content": tool_text,
                            }));
                            if !image_parts.is_empty() {
                                let mut parts = vec![json!({
                                    "type": "text",
                                    "text": format!("Tool output for call_id {tool_use_id}:"),
                                })];
                                parts.extend(image_parts);
                                relocated.push(json!({"role": "user", "content": parts}));
                            }
                        }
                        ContentBlock::Text { text: t } => text.push_str(t),
                        // Chat/completions carries images as a data-URL part.
                        // detail=auto matches the OpenAI default (Anthropic has
                        // no detail; kloop does not expose it yet).
                        ContentBlock::Image { source } => images.push(image_url_part(source)),
                        ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {
                            return Err(RAIL.protocol(
                                "received reasoning that was not removed by the authorized request view",
                            ));
                        }
                        ContentBlock::ToolUse { .. } => {}
                    }
                }
                // With images the content is an array of parts (text first,
                // then images); without, a plain string keeps the common case
                // byte-identical to the pre-image wire form.
                if images.is_empty() {
                    if !text.is_empty() {
                        out.push(json!({"role": "user", "content": text}));
                    }
                } else {
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({"type": "text", "text": text}));
                    }
                    parts.extend(images);
                    out.push(json!({"role": "user", "content": parts}));
                }
                // Relocated tool-output images trail all tool messages (and the
                // main user message), never interleaving with them.
                out.extend(relocated);
            }
        }
    }
    Ok(out)
}

#[derive(Default)]
struct CallAcc {
    id: Option<String>,
    name: Option<String>,
    args: String,
    /// First wire index seen for this call; the execution order key when every
    /// call in the response carries one.
    index: Option<u64>,
}

/// Tool calls of one response. The index joins the deltas of one call; an
/// index that is new but whose id is already known joins that call and binds
/// the index to it, as pi does. A delta with neither index nor known id starts
/// a new call. See [`ToolCalls::into_ordered`] for the emission order.
#[derive(Default)]
struct ToolCalls {
    calls: Vec<CallAcc>,
    by_index: HashMap<u64, usize>,
    by_id: HashMap<String, usize>,
}

impl ToolCalls {
    fn apply(&mut self, call: &Value) -> Result<(), ProviderFailure> {
        let call = call
            .as_object()
            .ok_or_else(|| RAIL.protocol("tool call was not an object"))?;
        let index = present(call, "index")
            .map(|index| {
                index
                    .as_u64()
                    .ok_or_else(|| RAIL.protocol("tool call index was not an unsigned integer"))
            })
            .transpose()?;
        if let Some(kind) = present(call, "type")
            && kind.as_str() != Some("function")
        {
            return Err(RAIL.protocol("tool call type was not function"));
        }
        let id = call.get("id").unwrap_or(&Value::Null);
        let known = match index {
            Some(index) => self
                .by_index
                .get(&index)
                .copied()
                .or_else(|| id.as_str().and_then(|id| self.by_id.get(id)).copied()),
            None => id.as_str().and_then(|id| self.by_id.get(id)).copied(),
        };
        let slot = match known {
            Some(slot) => slot,
            None => {
                self.calls.push(CallAcc::default());
                self.calls.len() - 1
            }
        };
        if let Some(index) = index {
            match self.calls[slot].index {
                Some(existing) if existing != index => {
                    return Err(RAIL.protocol(format!(
                        "tool call index changed from {existing} to {index}"
                    )));
                }
                Some(_) => {}
                None => self.calls[slot].index = Some(index),
            }
            self.by_index.insert(index, slot);
        }
        let acc = &mut self.calls[slot];
        crate::lock_identity(RAIL, &mut acc.id, id, "id", crate::EmptyIdentity::Deferred)?;
        if let Some(id) = &acc.id
            && !self.by_id.contains_key(id)
        {
            self.by_id.insert(id.clone(), slot);
        }
        if let Some(function) = present(call, "function") {
            let function = function
                .as_object()
                .ok_or_else(|| RAIL.protocol("tool call function was not an object"))?;
            crate::lock_identity(
                RAIL,
                &mut acc.name,
                function.get("name").unwrap_or(&Value::Null),
                "name",
                crate::EmptyIdentity::Deferred,
            )?;
            if let Some(arguments) = present(function, "arguments") {
                let arguments = arguments
                    .as_str()
                    .ok_or_else(|| RAIL.protocol("tool arguments fragment was not a string"))?;
                acc.args.push_str(arguments);
            }
        }
        Ok(())
    }

    /// Core batches and runs tools in the order it receives them, so the order
    /// here is execution order. A wire index is the model's order even when a
    /// later call's delta landed first, so indexed calls are sorted by it among
    /// themselves. An index-less call has no place in that order and keeps its
    /// absolute arrival slot; the indexed calls fill the remaining slots in
    /// index order. One index-less call therefore cannot undo the order of the
    /// indexed ones, but an indexed call that arrives after it can still be
    /// sorted into a slot before it — global index order wins over arrival.
    fn into_ordered(self) -> Vec<CallAcc> {
        let mut indexed = Vec::new();
        // `None` marks a position an indexed call fills once they are sorted.
        let mut layout = Vec::with_capacity(self.calls.len());
        for call in self.calls {
            if call.index.is_some() {
                indexed.push(call);
                layout.push(None);
            } else {
                layout.push(Some(call));
            }
        }
        indexed.sort_by_key(|call| call.index);
        let mut indexed = indexed.into_iter();
        layout
            .into_iter()
            .filter_map(|slot| slot.or_else(|| indexed.next()))
            .collect()
    }
}

const RAIL: super::Rail = super::Rail::new("openai-compat");

fn map_finish_reason(
    reason: &str,
    native: Option<&str>,
    secret: &str,
) -> Result<AssistantOutcome, ProviderFailure> {
    match reason {
        "stop" | "end" | "end_turn" => Ok(AssistantOutcome::EndTurn),
        "tool_calls" | "function_call" | "tool_use" => Ok(AssistantOutcome::ToolUse),
        "length" | "max_tokens" => Ok(AssistantOutcome::OutputLimit(
            OutputLimitKind::MaxOutputTokens,
        )),
        // z.ai's safety interception.
        "content_filter" | "sensitive" => Ok(AssistantOutcome::Filtered),
        "refusal" => Ok(AssistantOutcome::Refused),
        // z.ai stops at the model's context window with this reason; it is the
        // same token, and the same typed outcome, as the Messages rail's
        // stop_reason. The output so far is kept.
        "model_context_window_exceeded" => Ok(AssistantOutcome::OutputLimit(
            OutputLimitKind::ModelContextWindow,
        )),
        // The upstream failed mid-generation and said so in the terminal
        // (OpenRouter relays the cause in `native_finish_reason`). That is a
        // stream error, not a wire change, so it goes through the same
        // classifier as an error frame, keyed on the most specific label: a
        // native `authentication_error` or `insufficient_quota` stays fatal and
        // an overflow asks for compaction. The stream layer still refuses to
        // replay once output was emitted.
        "error" | "network_error" => {
            let label = native.filter(|native| !native.is_empty()).unwrap_or(reason);
            Err(crate::classify::stream_failure(
                "openai-compat",
                label,
                &json!({"type": label, "message": format!("finish_reason {reason}")}),
                secret,
            ))
        }
        // Name what arrived: an unknown finish_reason is a wire change, and
        // without the value the report costs another capture to identify.
        _ => Err(RAIL.protocol(format!(
            "returned an unknown finish reason: {}",
            finish_label(reason, native, secret)
        ))),
    }
}

/// The finish reason comes from the wire, so it goes through the redacting
/// excerpt: a gateway that echoes the request credential into its terminal
/// would otherwise put it into the error and the rollout.
fn finish_label(reason: &str, native: Option<&str>, secret: &str) -> String {
    let raw = match native.filter(|native| !native.is_empty() && *native != reason) {
        Some(native) => format!("{reason} (native_finish_reason: {native})"),
        None => reason.to_string(),
    };
    crate::wire_value_excerpt(&raw, secret)
}

/// A known field with `null` read as absent: gateways serialize unset
/// optionals as `null` at every level of a frame.
fn present<'a>(object: &'a serde_json::Map<String, Value>, field: &str) -> Option<&'a Value> {
    object.get(field).filter(|value| !value.is_null())
}

fn semantic_string<'a>(
    object: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<Option<&'a str>, ProviderFailure> {
    match present(object, field) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(RAIL.protocol(format!("delta {field} was not a string"))),
    }
}

/// 一个 choice 带的是增量还是完整消息：只有增量里的 `reasoning_details` 分片需要拼接。
#[derive(Clone, Copy)]
enum Payload {
    Delta,
    Message,
}

#[allow(clippy::too_many_arguments)]
async fn apply_choice_payload(
    payload: &serde_json::Map<String, Value>,
    kind: Payload,
    thinking: &mut String,
    replay: &mut StreamedReplay,
    display_text: &mut String,
    refusal_seen: &mut bool,
    calls: &mut ToolCalls,
    sink: &StreamSink,
) -> Result<bool, ProviderFailure> {
    if let Some(role) = semantic_string(payload, "role")?
        && role != "assistant"
    {
        return Err(RAIL.protocol("delta role was not assistant"));
    }

    let mut semantic = false;
    // Three vendor spellings of the same channel (llama.cpp, OpenRouter and
    // others each picked one). Like pi, take the first non-empty one in this
    // order: a gateway that fills two is mirroring itself, so a disagreement is
    // not worth a failed turn. The spelling the text first came in is the one
    // it is replayed in. Unknown keys are ignored: gateways attach fields
    // (`extra_content`, null `function_call`) that this rail does not consume.
    let mut reasoning_piece = None;
    for field in ChatReasoningField::PRIORITY {
        if let Some(piece) = semantic_string(payload, field.wire_name())?
            && !piece.is_empty()
        {
            reasoning_piece.get_or_insert((field, piece));
        }
    }
    if let Some((field, piece)) = reasoning_piece {
        semantic = true;
        replay.note_field(field);
        thinking.push_str(piece);
        sink.thinking_delta(piece.to_string()).await?;
    }
    // 回放元数据不出现在显示流里，但会写进本条消息的签名，所以算语义内容：终止之后
    // 才到就是流坏了。
    if let Some(opaque) = semantic_string(payload, "reasoning_opaque")?
        && !opaque.is_empty()
    {
        semantic = true;
        replay.note_opaque(opaque);
    }
    if let Some(details) = present(payload, "reasoning_details") {
        let details = details
            .as_array()
            .ok_or_else(|| RAIL.protocol("delta reasoning_details was not an array"))?;
        semantic |= match kind {
            Payload::Delta => replay.note_detail_deltas(details),
            Payload::Message => replay.note_complete_details(details),
        };
    }
    if let Some(piece) = semantic_string(payload, "content")?
        && !piece.is_empty()
    {
        semantic = true;
        display_text.push_str(piece);
        sink.text_delta(piece.to_string()).await?;
    }
    if let Some(piece) = semantic_string(payload, "refusal")?
        && !piece.is_empty()
    {
        semantic = true;
        *refusal_seen = true;
        display_text.push_str(piece);
        sink.text_delta(piece.to_string()).await?;
    }

    if let Some(tool_calls) = present(payload, "tool_calls") {
        let tool_calls = tool_calls
            .as_array()
            .ok_or_else(|| RAIL.protocol("delta tool_calls was not an array"))?;
        for call in tool_calls {
            semantic = true;
            calls.apply(call)?;
        }
    }
    Ok(semantic)
}

pub(super) async fn stream(
    url: &str,
    cred: &crate::Credential,
    body: &Value,
    sink: &StreamSink,
) -> Result<StreamCompletion, ProviderFailure> {
    let req = cred.apply(crate::http_client().post(url)).json(body);
    let resp = crate::send_checked(req, "openai-compat", url, cred.secret()).await?;

    let mut frames = SseFrames::new(resp.bytes_stream());
    let mut display_text = String::new();
    let mut thinking = String::new();
    let mut replay = StreamedReplay::default();
    let mut refusal_seen = false;
    let mut calls = ToolCalls::default();
    let mut choice_index = None;
    let mut finish_reason: Option<String> = None;
    let mut outcome = None;
    let mut usage = None;
    let mut transport_done = false;

    loop {
        let frame = match frames.next().await {
            Ok(frame) => frame,
            // The terminal is already in hand; a tail that ends or idles
            // mid-frame cannot change the answer, so only the usage is lost.
            Err(error) if outcome.is_some() && tail_interruption(&error) => break,
            Err(error) => return Err(error),
        };
        let Some(frame) = frame else { break };
        if transport_done {
            return Err(RAIL.protocol("SSE frame arrived after [DONE]"));
        }
        if !matches!(
            frame.event.as_deref(),
            None | Some("message") | Some("error")
        ) {
            return Err(RAIL.protocol("returned an unknown SSE event name"));
        }
        if frame.data.trim() == "[DONE]" {
            transport_done = true;
            frames.stop();
            continue;
        }
        let value = crate::parse_sse_json("openai-compat", &frame.data)?;
        let frame_object = value
            .as_object()
            .ok_or_else(|| RAIL.protocol("frame was not a JSON object"))?;
        // Some relays send a bare error object under `event: error` instead of
        // wrapping it in `{"error": ...}`; the event name is the declaration.
        let named_error = frame.event.as_deref() == Some("error");
        if let Some(error) =
            present(frame_object, "error").or_else(|| named_error.then_some(&value))
        {
            return Err(crate::classify::stream_failure(
                "openai-compat",
                crate::error_label(error),
                error,
                cred.secret(),
            ));
        }

        let parse_usage = |raw_usage: &Value| {
            crate::openai_usage(
                RAIL,
                raw_usage,
                crate::UsageFields {
                    prompt: "prompt_tokens",
                    output: "completion_tokens",
                    details: "prompt_tokens_details",
                },
            )
        };
        // `include_usage` puts the authoritative report in the trailing
        // empty-choices frame, but a gateway may also attach a copy to the
        // `finish_reason` frame (observed on a GLM route: both frames carried
        // byte-identical usage). A later report therefore overwrites rather
        // than failing the stream.
        let frame_usage = present(frame_object, "usage");
        if let Some(raw_usage) = frame_usage {
            usage = Some(parse_usage(raw_usage)?);
        }

        // A frame without a choice carries nothing semantic: the usage tail
        // `include_usage` promises, or a preamble such as Azure's content
        // filter results (`choices: []` and no usage). pi skips both alike.
        let choices = match present(frame_object, "choices") {
            None => continue,
            Some(Value::Array(choices)) => choices,
            Some(_) => return Err(RAIL.protocol("frame choices was not an array")),
        };
        let choice = match choices.as_slice() {
            [] => continue,
            [choice] => choice
                .as_object()
                .ok_or_else(|| RAIL.protocol("choice was not an object"))?,
            _ => return Err(RAIL.protocol("returned more than one logical choice")),
        };
        // Moonshot reports usage on the choice instead of the frame (pi reads
        // both); a frame-level report wins when a frame carries the two.
        if frame_usage.is_none()
            && let Some(raw_usage) = present(choice, "usage")
        {
            usage = Some(parse_usage(raw_usage)?);
        }
        if let Some(index) = present(choice, "index") {
            let index = index
                .as_u64()
                .ok_or_else(|| RAIL.protocol("choice index was not an unsigned integer"))?;
            match choice_index {
                Some(current) if current != index => {
                    return Err(RAIL.protocol("choice index changed during streaming"));
                }
                None => choice_index = Some(index),
                Some(_) => {}
            }
        }

        let payload = match (present(choice, "delta"), present(choice, "message")) {
            (Some(Value::Object(payload)), None) => Some((payload, Payload::Delta)),
            (None, Some(Value::Object(payload))) => Some((payload, Payload::Message)),
            // A choice that only carries `finish_reason` (or nothing) is read
            // for its terminal alone.
            (None, None) => None,
            (Some(_), Some(_)) => {
                return Err(RAIL.protocol("choice contained both delta and final message"));
            }
            _ => return Err(RAIL.protocol("choice delta was not an object")),
        };
        let semantic = match payload {
            Some((payload, kind)) => {
                apply_choice_payload(
                    payload,
                    kind,
                    &mut thinking,
                    &mut replay,
                    &mut display_text,
                    &mut refusal_seen,
                    &mut calls,
                    sink,
                )
                .await?
            }
            None => false,
        };
        if outcome.is_some() && semantic {
            return Err(RAIL.protocol("semantic delta arrived after finish reason"));
        }

        if let Some(reason) = present(choice, "finish_reason") {
            let reason = reason
                .as_str()
                .ok_or_else(|| RAIL.protocol("finish_reason was not a string"))?;
            match finish_reason.as_deref() {
                // OpenRouter's trailing frame can repeat the terminal (pi keeps
                // a test for it); the same reason again adds nothing, while a
                // different one contradicts the outcome already in hand.
                Some(previous) if previous == reason => {}
                Some(_) => return Err(RAIL.protocol("finish_reason changed after the terminal")),
                None => {
                    let native = present(choice, "native_finish_reason").and_then(Value::as_str);
                    let mapped = map_finish_reason(reason, native, cred.secret())?;
                    outcome = Some(if refusal_seen && mapped == AssistantOutcome::EndTurn {
                        AssistantOutcome::Refused
                    } else {
                        mapped
                    });
                    finish_reason = Some(reason.to_string());
                }
            }
        }

        if outcome.is_some() {
            // Keep reading: `include_usage` puts the authoritative report on a
            // frame after `finish_reason`. The tail gets a short grace so a
            // provider that never closes the body cannot hold the turn.
            frames.finish_after(FINISH_TAIL_TIMEOUT);
        }
    }

    let Some(outcome) = outcome else {
        return Err(ProviderFailure::incomplete_protocol(
            "openai-compat stream ended before finish_reason",
        ));
    };
    // z.ai also stops with `model_context_window_exceeded` before writing
    // anything, when the prompt alone fills the window. With no text or call
    // there is nothing to continue from, and asking to continue only grows the
    // prompt; it is an overflow, which compaction can fix.
    //
    // Empty, not blank: whitespace already went out as a `TextDelta`, and core
    // replays any streamed text (whitespace is content in a continuation), so
    // an overflow here would end the turn as failed-after-output instead of
    // compacting. Left as an output limit it costs one continuation round,
    // whose longer prompt overflows with nothing written and compacts.
    if outcome == AssistantOutcome::OutputLimit(OutputLimitKind::ModelContextWindow)
        && display_text.is_empty()
        && calls.calls.is_empty()
    {
        return Err(ProviderFailure::context_overflow());
    }

    let mut blocks = Vec::new();
    // 只收到 encrypted details 或 opaque 时正文为空，块仍要留下：签名是上游恢复推理
    // 连续性要的东西。
    let (thinking, signature) = replay.finish(thinking);
    if !thinking.is_empty() || !signature.is_empty() {
        blocks.push(AssistantBlock::Thinking {
            thinking,
            signature,
        });
    }
    if !display_text.is_empty() {
        blocks.push(AssistantBlock::Text { text: display_text });
    }
    for acc in calls.into_ordered() {
        let id = acc
            .id
            .ok_or_else(|| RAIL.protocol("tool call completed without an id"))?;
        let name = acc
            .name
            .ok_or_else(|| RAIL.protocol("tool call completed without a name"))?;
        blocks.push(crate::tool_use_block(id, name, &acc.args));
    }
    if refusal_seen
        && blocks.iter().any(|block| {
            matches!(
                block,
                AssistantBlock::ToolUse { .. } | AssistantBlock::InvalidToolUse { .. }
            )
        })
    {
        return Err(RAIL.protocol("response combined refusal with tool calls"));
    }
    crate::validate_assistant_output("openai-compat", &outcome, &blocks)?;
    for block in blocks {
        sink.block_done(block).await?;
    }
    Ok(StreamCompletion::new(outcome, usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whole-object contract for the history translation: system first,
    /// assistant text + tool_calls with serialized arguments, tool results
    /// (error-prefixed when failed) BEFORE any trailing user text.
    #[test]
    fn translates_canonical_history_to_chat_messages() {
        let messages = vec![
            Message::user_text("do the thing"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Text {
                        text: "on it".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "t1".into(),
                        name: "bash".into(),
                        input: json!({"command": "ls"}),
                    },
                ],
                provider_provenance: None,
                injected: None,
                subdirectory_instructions: Vec::new(),
            },
            Message {
                role: Role::User,
                content: vec![
                    ContentBlock::ToolResult {
                        tool_use_id: "t1".into(),
                        content: "file.txt".into(),
                        is_error: false,
                    },
                    ContentBlock::Text {
                        text: "and hurry".into(),
                    },
                ],
                provider_provenance: None,
                injected: None,
                subdirectory_instructions: Vec::new(),
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "t2".into(),
                    content: "boom".into(),
                    is_error: true,
                }],
                provider_provenance: None,
                injected: None,
                subdirectory_instructions: Vec::new(),
            },
        ];
        assert_eq!(
            to_openai_messages("be brief", &messages).unwrap(),
            vec![
                json!({"role": "system", "content": "be brief"}),
                json!({"role": "user", "content": "do the thing"}),
                json!({
                    "role": "assistant",
                    "content": "on it",
                    "tool_calls": [{
                        "id": "t1",
                        "type": "function",
                        "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"},
                    }],
                }),
                json!({"role": "tool", "tool_call_id": "t1", "content": "file.txt"}),
                json!({"role": "user", "content": "and hurry"}),
                json!({"role": "tool", "tool_call_id": "t2", "content": "[error] boom"}),
            ]
        );
    }

    /// 出站只写回本轨签名记录的来源；core 的请求投影负责剥掉来源不明的推理，漏到这里的
    /// 空签名、别的轨的签名和 redacted 块都拒绝，不会当成 Chat 推理发出去。
    #[test]
    fn reasoning_without_a_chat_signature_is_rejected_by_outbound_translation() {
        let thinking = |signature: &str| {
            Message::assistant(vec![
                ContentBlock::Thinking {
                    thinking: "pondering".into(),
                    signature: signature.into(),
                },
                ContentBlock::Text { text: "hi".into() },
            ])
        };
        let redacted_user = Message {
            role: Role::User,
            content: vec![ContentBlock::RedactedThinking { data: "d".into() }],
            provider_provenance: None,
            injected: None,
            subdirectory_instructions: Vec::new(),
        };
        let redacted_assistant =
            Message::assistant(vec![ContentBlock::RedactedThinking { data: "d".into() }]);
        for (messages, expected) in [
            (vec![thinking("")], "without a chat replay signature"),
            (
                vec![thinking("anthropic-signature")],
                "without a chat replay signature",
            ),
            (vec![redacted_assistant], "redacted reasoning"),
            (vec![redacted_user], "authorized request view"),
        ] {
            let error = to_openai_messages("s", &messages).unwrap_err();
            assert_eq!(error.kind(), &super::super::ProviderFailureKind::Protocol);
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    /// 同一路由的推理按签名写回；只有推理的 assistant 消息不发（Chat 要求正文或工具
    /// 调用），与回放之前投影把它整条丢掉的结果相同。
    #[test]
    fn signed_reasoning_is_written_back_and_reasoning_only_messages_are_skipped() {
        let field = ChatReasoningSignature::Field {
            name: ChatReasoningField::ReasoningContent,
        }
        .encode();
        let messages = vec![
            Message::user_text("q"),
            Message::assistant(vec![ContentBlock::Thinking {
                thinking: "cut off mid-thought".into(),
                signature: field.clone(),
            }]),
            Message::user_text("continue"),
            Message::assistant(vec![
                ContentBlock::Thinking {
                    thinking: "need ls".into(),
                    signature: field,
                },
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "bash".into(),
                    input: json!({"command": "ls"}),
                },
            ]),
        ];
        assert_eq!(
            to_openai_messages("s", &messages).unwrap(),
            vec![
                json!({"role": "system", "content": "s"}),
                json!({"role": "user", "content": "q"}),
                json!({"role": "user", "content": "continue"}),
                json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "t1",
                        "type": "function",
                        "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"},
                    }],
                    "reasoning_content": "need ls",
                }),
            ]
        );
    }

    /// A tool-calls-only assistant message must serialize content as null,
    /// not an empty string.
    #[test]
    fn assistant_without_text_has_null_content() {
        let messages = vec![Message::assistant(vec![ContentBlock::ToolUse {
            id: "t1".into(),
            name: "bash".into(),
            input: json!({}),
        }])];
        let out = to_openai_messages("s", &messages).unwrap();
        assert!(out[1]["content"].is_null());
    }

    /// A user message with an image becomes a content-parts array: the text
    /// part first, then an image_url whose url is a base64 data URL with
    /// detail=auto (the OpenAI default; Anthropic has no detail field).
    #[test]
    fn user_image_becomes_image_url_data_url() {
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
            to_openai_messages("s", &messages).unwrap(),
            vec![
                json!({"role": "system", "content": "s"}),
                json!({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "what is this"},
                        {"type": "image_url", "image_url": {
                            "url": "data:image/png;base64,aGk=",
                            "detail": "auto",
                        }},
                    ],
                }),
            ]
        );
    }

    /// A tool that returned an image (slice 2): the `tool` role cannot carry
    /// images, so the image is RELOCATED to a trailing user message. The tool
    /// message keeps the text plus a placeholder pointing at it; the relocated
    /// user message leads with a `Tool output for call_id …:` label then the
    /// image_url data URL. Critically, the relocated user message comes AFTER
    /// the tool message (OpenAI rejects a user message between tool_calls and
    /// their tool results).
    #[test]
    fn tool_result_image_relocates_to_trailing_user_message() {
        let messages = vec![
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "c1".into(),
                name: "read_file".into(),
                input: json!({"path": "logo.png"}),
            }]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "c1".into(),
                content: ToolResultContent::Blocks(vec![ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "aGk=".into(),
                    },
                }]),
                is_error: false,
            }]),
        ];
        assert_eq!(
            to_openai_messages("s", &messages).unwrap(),
            vec![
                json!({"role": "system", "content": "s"}),
                json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "c1",
                        "type": "function",
                        "function": {"name": "read_file", "arguments": "{\"path\":\"logo.png\"}"},
                    }],
                }),
                json!({
                    "role": "tool",
                    "tool_call_id": "c1",
                    "content": IMAGE_RELOCATED_PLACEHOLDER,
                }),
                json!({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "Tool output for call_id c1:"},
                        {"type": "image_url", "image_url": {
                            "url": "data:image/png;base64,aGk=",
                            "detail": "auto",
                        }},
                    ],
                }),
            ]
        );
    }

    /// Unlike the other two rails, this one translates no id (`tool_id`): an
    /// id repeated across turns and one the Anthropic rail would refuse both
    /// go out as the service minted them.
    #[test]
    fn tool_call_ids_go_out_verbatim() {
        let mut messages = Vec::new();
        for _ in 0..2 {
            messages.push(Message::assistant(vec![ContentBlock::ToolUse {
                id: "functions.read_file:0".into(),
                name: "read_file".into(),
                input: json!({}),
            }]));
            messages.push(Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "functions.read_file:0".into(),
                content: "ok".into(),
                is_error: false,
            }]));
        }
        let pair = [
            json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "functions.read_file:0",
                    "type": "function",
                    "function": {"name": "read_file", "arguments": "{}"},
                }],
            }),
            json!({"role": "tool", "tool_call_id": "functions.read_file:0", "content": "ok"}),
        ];
        assert_eq!(
            to_openai_messages("s", &messages).unwrap(),
            [
                vec![json!({"role": "system", "content": "s"})],
                pair.to_vec(),
                pair.to_vec(),
            ]
            .concat()
        );
    }
}
