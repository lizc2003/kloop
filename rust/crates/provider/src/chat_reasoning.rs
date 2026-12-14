//! Chat 轨推理的回放来源（plan 324，按 pi 的做法）。推理文本从哪个字段来，或网关给的
//! `reasoning_details` / `reasoning_opaque`，都记进 Thinking 块的 signature，随消息走；
//! 同一 provider / endpoint / 模型的下一轮原样写回，换路由时由 core 的请求投影剥掉。
//!
//! signature 是带 `kind` tag 的 JSON，三种形状互不相猜。空串或解不开的 signature 表示
//! 来源不明，不回放。

use serde::Deserialize;
use serde::Serialize;
use serde_json::Map;
use serde_json::Value;

/// 三种原始推理字段，顺序就是解析时的优先级。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatReasoningField {
    ReasoningContent,
    Reasoning,
    ReasoningText,
}

impl ChatReasoningField {
    pub(crate) const PRIORITY: [Self; 3] =
        [Self::ReasoningContent, Self::Reasoning, Self::ReasoningText];

    pub fn wire_name(self) -> &'static str {
        match self {
            Self::ReasoningContent => "reasoning_content",
            Self::Reasoning => "reasoning",
            Self::ReasoningText => "reasoning_text",
        }
    }
}

/// 一个 Chat Thinking 块的回放来源。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatReasoningSignature {
    /// 推理文本来自这个字段，回放时写回同一字段。
    Field { name: ChatReasoningField },
    /// OpenRouter 的 `reasoning_details`（流式 delta 已按 pi 的规则合并），原样写回，
    /// 此时不再写原始字段。
    Details { details: Vec<Map<String, Value>> },
    /// GitHub Copilot 的 `reasoning_opaque`：每段推理一个值，只留最后一个，与推理文本一起
    /// 写回。`field` 缺席表示只收到 opaque、没有推理文本。
    Opaque {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<ChatReasoningField>,
        opaque: String,
    },
}

impl ChatReasoningSignature {
    /// 不是本模块写出的形状（含空串、旧会话里的空签名）一律返回 `None`。
    pub fn decode(signature: &str) -> Option<Self> {
        let decoded: Self = serde_json::from_str(signature).ok()?;
        let sendable = match &decoded {
            Self::Field { .. } => true,
            Self::Details { details } => !details.is_empty() && details.iter().all(valid_detail),
            Self::Opaque { opaque, .. } => !opaque.is_empty(),
        };
        sendable.then_some(decoded)
    }

    pub fn encode(&self) -> String {
        // 键都是字符串，序列化不会失败；万一失败，空签名就是“不回放”。
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// 一次响应流里收集到的回放来源。
#[derive(Default)]
pub(crate) struct StreamedReplay {
    /// 第一段推理文本所在的字段。
    field: Option<ChatReasoningField>,
    details: Option<Vec<Map<String, Value>>>,
    opaque: Option<String>,
}

impl StreamedReplay {
    pub(crate) fn note_field(&mut self, field: ChatReasoningField) {
        self.field.get_or_insert(field);
    }

    pub(crate) fn note_opaque(&mut self, opaque: &str) {
        self.opaque = Some(opaque.to_string());
    }

    /// 收下合法的条目，返回是否收到了任何一条。类型不认识或字段类型不对的条目跳过
    /// （pi 同样跳过）：它只是不回放，不值得让整轮失败。
    pub(crate) fn note_details(&mut self, raw: &[Value]) -> bool {
        let mut kept = false;
        for detail in raw.iter().filter_map(parse_detail) {
            append_detail(self.details.get_or_insert_with(Vec::new), detail);
            kept = true;
        }
        kept
    }

    /// 优先级同 pi：details，其次 opaque，最后原始字段；什么都没有时为空串。
    pub(crate) fn into_signature(self) -> String {
        let signature = match (self.details, self.opaque, self.field) {
            (Some(details), _, _) => ChatReasoningSignature::Details { details },
            (None, Some(opaque), field) => ChatReasoningSignature::Opaque { field, opaque },
            (None, None, Some(name)) => ChatReasoningSignature::Field { name },
            (None, None, None) => return String::new(),
        };
        signature.encode()
    }
}

/// 把一条 assistant 消息的推理按来源写回 Chat 消息（pi 的 `resolveReasoningReplay`）：
/// 第一份 details 优先，其次最后一个 opaque，最后取第一个有正文的块记录的字段。正文按
/// 块拼接，空白块不算正文。
pub(crate) fn write_replay(message: &mut Value, reasoning: &[(&str, ChatReasoningSignature)]) {
    let texts: Vec<&str> = reasoning
        .iter()
        .map(|(text, _)| *text)
        .filter(|text| !text.trim().is_empty())
        .collect();
    let text = texts.join("\n");
    let details = reasoning.iter().find_map(|(_, signature)| match signature {
        ChatReasoningSignature::Details { details } => Some(details),
        ChatReasoningSignature::Field { .. } | ChatReasoningSignature::Opaque { .. } => None,
    });
    if let Some(details) = details {
        message["reasoning_details"] = Value::Array(
            details
                .iter()
                .map(|detail| Value::Object(detail.clone()))
                .collect(),
        );
        return;
    }
    let opaque = reasoning
        .iter()
        .rev()
        .find_map(|(_, signature)| match signature {
            ChatReasoningSignature::Opaque { field, opaque } => Some((*field, opaque)),
            ChatReasoningSignature::Field { .. } | ChatReasoningSignature::Details { .. } => None,
        });
    let field = match opaque {
        Some((field, opaque)) => {
            message["reasoning_opaque"] = Value::String(opaque.clone());
            field
        }
        None => reasoning
            .iter()
            .find(|(text, _)| !text.trim().is_empty())
            .and_then(|(_, signature)| match signature {
                ChatReasoningSignature::Field { name } => Some(*name),
                ChatReasoningSignature::Details { .. } | ChatReasoningSignature::Opaque { .. } => {
                    None
                }
            }),
    };
    if let Some(field) = field
        && !text.is_empty()
    {
        message[field.wire_name()] = Value::String(text);
    }
}

fn common_fields_valid(detail: &Map<String, Value>) -> bool {
    matches!(
        detail.get("id"),
        None | Some(Value::Null) | Some(Value::String(_))
    ) && matches!(detail.get("format"), None | Some(Value::String(_)))
        && matches!(detail.get("index"), None | Some(Value::Number(_)))
}

/// OpenRouter 的三种条目，Kimi 经 OpenRouter 也用这三种。
fn valid_detail(detail: &Map<String, Value>) -> bool {
    common_fields_valid(detail)
        && match detail.get("type").and_then(Value::as_str) {
            Some("reasoning.summary") => detail.get("summary").is_some_and(Value::is_string),
            Some("reasoning.encrypted") => detail.get("data").is_some_and(Value::is_string),
            Some("reasoning.text") => {
                detail.get("text").is_some_and(Value::is_string)
                    && matches!(
                        detail.get("signature"),
                        None | Some(Value::Null) | Some(Value::String(_))
                    )
            }
            _ => false,
        }
}

/// 流式条目：只带签名、`text` 缺失或为 null 的 `reasoning.text` 补成空串再收下——签名常常
/// 单独晚到一帧，丢掉它上游就验不过整段推理。
fn parse_detail(raw: &Value) -> Option<Map<String, Value>> {
    let detail = raw.as_object()?;
    if valid_detail(detail) {
        return Some(detail.clone());
    }
    let signature_only = common_fields_valid(detail)
        && detail.get("type").and_then(Value::as_str) == Some("reasoning.text")
        && matches!(detail.get("text"), None | Some(Value::Null))
        && detail
            .get("signature")
            .and_then(Value::as_str)
            .is_some_and(|signature| !signature.is_empty());
    signature_only.then(|| {
        let mut detail = detail.clone();
        detail.insert("text".into(), Value::String(String::new()));
        detail
    })
}

fn present<'a>(detail: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    detail.get(key).filter(|value| !value.is_null())
}

fn non_empty_str<'a>(detail: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    detail
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

/// OpenRouter 按 delta 流式发送条目：同一 index（任一方没有 index 也算）上相邻的 text 或
/// summary 拼成一条，encrypted 和不同 index 的条目各自独立。
fn append_detail(details: &mut Vec<Map<String, Value>>, detail: Map<String, Value>) {
    if let Some(last) = details.last_mut() {
        let same_index = match (present(last, "index"), present(&detail, "index")) {
            (Some(previous), Some(next)) => previous == next,
            _ => true,
        };
        let kind = detail.get("type").and_then(Value::as_str);
        let merged = match kind {
            Some("reasoning.text") => Some("text"),
            Some("reasoning.summary") => Some("summary"),
            _ => None,
        };
        if let Some(merged) = merged
            && same_index
            && last.get("type").and_then(Value::as_str) == kind
        {
            let piece = detail.get(merged).and_then(Value::as_str).unwrap_or("");
            if let Some(Value::String(existing)) = last.get_mut(merged) {
                existing.push_str(piece);
            }
            if merged == "text"
                && non_empty_str(last, "signature").is_none()
                && let Some(signature) = non_empty_str(&detail, "signature")
            {
                last.insert("signature".into(), Value::String(signature.to_string()));
            }
            if present(last, "id").is_none()
                && let Some(id) = present(&detail, "id")
            {
                last.insert("id".into(), id.clone());
            }
            if non_empty_str(last, "format").is_none()
                && let Some(format) = non_empty_str(&detail, "format")
            {
                last.insert("format".into(), Value::String(format.to_string()));
            }
            if present(last, "index").is_none()
                && let Some(index) = present(&detail, "index")
            {
                last.insert("index".into(), index.clone());
            }
            return;
        }
    }
    details.push(detail);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// 三种形状的落盘格式带 `kind` tag，按 JSON 值整对象断言；解回来是同一个值。
    #[test]
    fn signatures_round_trip_through_a_tagged_format() {
        let cases = [
            (
                ChatReasoningSignature::Field {
                    name: ChatReasoningField::ReasoningContent,
                },
                json!({"kind": "field", "name": "reasoning_content"}),
            ),
            (
                ChatReasoningSignature::Details {
                    details: vec![object(
                        json!({"type": "reasoning.encrypted", "data": "blob", "id": "r1"}),
                    )],
                },
                json!({"kind": "details", "details": [
                    {"type": "reasoning.encrypted", "data": "blob", "id": "r1"},
                ]}),
            ),
            (
                ChatReasoningSignature::Opaque {
                    field: Some(ChatReasoningField::ReasoningText),
                    opaque: "op".into(),
                },
                json!({"kind": "opaque", "field": "reasoning_text", "opaque": "op"}),
            ),
            (
                ChatReasoningSignature::Opaque {
                    field: None,
                    opaque: "op".into(),
                },
                json!({"kind": "opaque", "opaque": "op"}),
            ),
        ];
        for (signature, expected) in cases {
            let encoded = signature.encode();
            assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), expected);
            assert_eq!(ChatReasoningSignature::decode(&encoded), Some(signature));
        }
    }

    /// 来源不明的签名不能回放：空串、裸字段名（pi 的旧格式，不兼容）、别的轨的签名、
    /// 空 details、不合法的条目、空 opaque。
    #[test]
    fn unrecognized_signatures_do_not_decode() {
        for signature in [
            "",
            "reasoning_content",
            "opaque reasoning",
            r#"{"kind":"field","name":"thinking"}"#,
            r#"{"kind":"details","details":[]}"#,
            r#"{"kind":"details","details":[{"type":"reasoning.unknown"}]}"#,
            r#"{"kind":"details","details":[{"type":"reasoning.text","text":1}]}"#,
            r#"{"kind":"opaque","opaque":""}"#,
            r#"{"kind":"other"}"#,
        ] {
            assert_eq!(
                ChatReasoningSignature::decode(signature),
                None,
                "{signature}"
            );
        }
    }

    /// 流式 details 的合并规则与 pi 的用例一致：同 index 相邻的 text / summary 拼接并补齐
    /// 签名、format；encrypted 独立；不同 index 的 text 各自保留；只带签名的 text 补空串；
    /// 不认识的条目跳过。
    #[test]
    fn streamed_details_merge_like_pi() {
        let mut replay = StreamedReplay::default();
        for delta in [
            json!([{"type": "reasoning.text", "text": "The", "index": 0}]),
            json!([{"type": "reasoning.text", "text": " user", "signature": "sig",
                    "format": "openai-responses-v1", "index": 0}]),
            json!([{"type": "reasoning.summary", "summary": "Looked", "index": 0}]),
            json!([{"type": "reasoning.summary", "summary": " up.", "format": "f", "index": 0}]),
            json!([{"type": "reasoning.encrypted", "data": "enc", "id": "r1"}]),
            json!([{"type": "reasoning.unknown", "index": 0}, "not an object"]),
            json!([{"type": "reasoning.text", "text": null, "signature": "S1", "index": 1}]),
            json!([{"type": "reasoning.text", "text": "", "signature": "S2", "index": 2}]),
            json!([{"type": "reasoning.text", "text": "Checking.", "index": 2}]),
        ] {
            replay.note_details(delta.as_array().unwrap());
        }
        assert_eq!(
            ChatReasoningSignature::decode(&replay.into_signature()),
            Some(ChatReasoningSignature::Details {
                details: [
                    json!({"type": "reasoning.text", "text": "The user", "signature": "sig",
                           "format": "openai-responses-v1", "index": 0}),
                    json!({"type": "reasoning.summary", "summary": "Looked up.", "format": "f",
                           "index": 0}),
                    json!({"type": "reasoning.encrypted", "data": "enc", "id": "r1"}),
                    json!({"type": "reasoning.text", "text": "", "signature": "S1", "index": 1}),
                    json!({"type": "reasoning.text", "text": "Checking.", "signature": "S2",
                           "index": 2}),
                ]
                .into_iter()
                .map(object)
                .collect(),
            })
        );
    }

    /// details 压过 opaque，opaque 压过原始字段；opaque 取最后一个，字段取第一个。
    #[test]
    fn streamed_replay_prefers_details_then_opaque_then_field() {
        let mut replay = StreamedReplay::default();
        assert_eq!(replay.into_signature(), "");

        let decoded =
            |replay: StreamedReplay| ChatReasoningSignature::decode(&replay.into_signature());

        replay = StreamedReplay::default();
        replay.note_field(ChatReasoningField::Reasoning);
        replay.note_field(ChatReasoningField::ReasoningContent);
        assert_eq!(
            decoded(replay),
            Some(ChatReasoningSignature::Field {
                name: ChatReasoningField::Reasoning,
            })
        );

        replay = StreamedReplay::default();
        replay.note_field(ChatReasoningField::ReasoningText);
        replay.note_opaque("first");
        replay.note_opaque("second");
        assert_eq!(
            decoded(replay),
            Some(ChatReasoningSignature::Opaque {
                field: Some(ChatReasoningField::ReasoningText),
                opaque: "second".into(),
            })
        );

        replay = StreamedReplay::default();
        replay.note_field(ChatReasoningField::Reasoning);
        replay.note_opaque("op");
        assert!(!replay.note_details(&[json!({"type": "reasoning.unknown"})]));
        assert!(replay.note_details(&[json!({"type": "reasoning.encrypted", "data": "e"})]));
        assert_eq!(
            decoded(replay),
            Some(ChatReasoningSignature::Details {
                details: vec![object(json!({"type": "reasoning.encrypted", "data": "e"}))],
            })
        );
    }

    /// 写回规则：details 只写 details；opaque 带上它记录的字段和正文；字段形状取第一个
    /// 有正文的块；多块正文以换行拼接，空白块不算。
    #[test]
    fn replay_writes_the_recorded_fields_back() {
        let field = |name| ChatReasoningSignature::Field { name };
        let details = ChatReasoningSignature::Details {
            details: vec![object(json!({"type": "reasoning.encrypted", "data": "e"}))],
        };
        let opaque = |field, opaque: &str| ChatReasoningSignature::Opaque {
            field,
            opaque: opaque.into(),
        };
        let cases: Vec<(Vec<(&str, ChatReasoningSignature)>, Value)> = vec![
            (
                vec![("a", field(ChatReasoningField::ReasoningContent))],
                json!({"role": "assistant", "reasoning_content": "a"}),
            ),
            (
                vec![
                    (" ", field(ChatReasoningField::ReasoningText)),
                    ("a", field(ChatReasoningField::Reasoning)),
                    ("b", field(ChatReasoningField::ReasoningContent)),
                ],
                json!({"role": "assistant", "reasoning": "a\nb"}),
            ),
            (
                vec![
                    ("a", field(ChatReasoningField::Reasoning)),
                    ("", details.clone()),
                ],
                json!({"role": "assistant", "reasoning_details": [
                    {"type": "reasoning.encrypted", "data": "e"},
                ]}),
            ),
            (
                vec![
                    (
                        "a",
                        opaque(Some(ChatReasoningField::ReasoningText), "first"),
                    ),
                    ("b", opaque(None, "second")),
                ],
                json!({"role": "assistant", "reasoning_opaque": "second"}),
            ),
            (
                vec![("a", opaque(Some(ChatReasoningField::ReasoningText), "op"))],
                json!({"role": "assistant", "reasoning_text": "a", "reasoning_opaque": "op"}),
            ),
            (
                vec![("", opaque(None, "op"))],
                json!({"role": "assistant", "reasoning_opaque": "op"}),
            ),
        ];
        for (reasoning, expected) in cases {
            let mut message = json!({"role": "assistant"});
            write_replay(&mut message, &reasoning);
            assert_eq!(message, expected, "{reasoning:?}");
        }
    }
}
