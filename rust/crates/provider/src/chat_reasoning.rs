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
    /// 收到的 `reasoning_details` 条目（流式 delta 已按 pi 的规则合并），`field` 是推理文本
    /// 所在的字段。OpenRouter 的条目是同一段推理的结构化形式，写回时代替原始字段；Kimi 的
    /// 条目（`summary` / `encrypted`）是另一份摘要和加密文，完整推理仍在原始字段里，两者都要
    /// 写回（见 [`write_replay`]）。
    Details {
        details: Vec<Map<String, Value>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<ChatReasoningField>,
    },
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
            Self::Details { details, .. } => {
                !details.is_empty() && details.iter().all(valid_detail)
            }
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

    /// 流式 delta 里的条目：同一条目的相邻分片按 pi 的规则拼接。
    pub(crate) fn note_detail_deltas(&mut self, raw: &[Value]) -> bool {
        self.note_details(raw, append_detail)
    }

    /// 完整 message 里的条目已经是成品，保留边界，不合并。
    pub(crate) fn note_complete_details(&mut self, raw: &[Value]) -> bool {
        self.note_details(raw, |details, detail| details.push(detail))
    }

    /// 收下合法的条目，返回是否收到了任何一条。类型不认识或字段类型不对的条目跳过
    /// （pi 同样跳过）：它只是不回放，不值得让整轮失败。
    fn note_details(
        &mut self,
        raw: &[Value],
        add: impl Fn(&mut Vec<Map<String, Value>>, Map<String, Value>),
    ) -> bool {
        let mut kept = false;
        for detail in raw.iter().filter_map(parse_detail) {
            add(self.details.get_or_insert_with(Vec::new), detail);
            kept = true;
        }
        kept
    }

    /// 收尾，返回（推理文本, 签名）。Kimi 只发了 summary、没有原始字段时，用 summary 拼出
    /// 推理文本：它既用来显示，也是写回 `reasoning_content` 的正文（opencode 同样处理）。
    pub(crate) fn finish(self, mut thinking: String) -> (String, String) {
        if thinking.is_empty()
            && let Some(details) = &self.details
        {
            thinking = details
                .iter()
                .filter(|detail| detail_type(detail) == Some("summary"))
                .filter_map(|detail| detail.get("summary").and_then(Value::as_str))
                .collect();
        }
        (thinking, self.into_signature())
    }

    /// 优先级同 pi：details，其次 opaque，最后原始字段；什么都没有时为空串。
    fn into_signature(self) -> String {
        let signature = match (self.details, self.opaque, self.field) {
            (Some(details), _, field) => ChatReasoningSignature::Details { details, field },
            (None, Some(opaque), field) => ChatReasoningSignature::Opaque { field, opaque },
            (None, None, Some(name)) => ChatReasoningSignature::Field { name },
            (None, None, None) => return String::new(),
        };
        signature.encode()
    }
}

/// 把一条 assistant 消息的推理按来源写回 Chat 消息（pi 的 `resolveReasoningReplay`）：
/// 第一份 details 优先，其次最后一个 opaque，最后取第一个有正文的块记录的字段。正文按
/// 块拼接，空白块不算正文。details 里有 Kimi 条目时按 opencode 的做法：条目只留类型和
/// 内容（流式的 `index` 不回传），正文同时写回原始字段，没有记录字段时用 `reasoning_content`；
/// 只收到 encrypted、没有正文时也写空串——Kimi 要求回放的 assistant 消息带这个字段。
pub(crate) fn write_replay(message: &mut Value, reasoning: &[(&str, ChatReasoningSignature)]) {
    let texts: Vec<&str> = reasoning
        .iter()
        .map(|(text, _)| *text)
        .filter(|text| !text.trim().is_empty())
        .collect();
    let text = texts.join("\n");
    let details = reasoning.iter().find_map(|(_, signature)| match signature {
        ChatReasoningSignature::Details { details, field } => Some((details, *field)),
        ChatReasoningSignature::Field { .. } | ChatReasoningSignature::Opaque { .. } => None,
    });
    if let Some((details, field)) = details {
        let kimi = details.iter().any(|detail| kimi_payload(detail).is_some());
        message["reasoning_details"] = Value::Array(
            details
                .iter()
                .map(|detail| match kimi_payload(detail) {
                    Some((kind, payload)) => {
                        let mut lowered = Map::new();
                        lowered.insert("type".into(), Value::String(kind.into()));
                        lowered.insert(kind.into(), Value::String(payload.into()));
                        Value::Object(lowered)
                    }
                    None => Value::Object(detail.clone()),
                })
                .collect(),
        );
        if kimi {
            let field = field.unwrap_or(ChatReasoningField::ReasoningContent);
            message[field.wire_name()] = Value::String(text);
        }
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

fn detail_type(detail: &Map<String, Value>) -> Option<&str> {
    detail.get("type").and_then(Value::as_str)
}

/// Kimi 方言的条目（opencode 的 Kimi 用例）：类型名和装内容的键同名，没有 `reasoning.` 前缀。
fn kimi_payload(detail: &Map<String, Value>) -> Option<(&'static str, &str)> {
    let kind = match detail_type(detail)? {
        "summary" => "summary",
        "encrypted" => "encrypted",
        _ => return None,
    };
    Some((kind, detail.get(kind)?.as_str()?))
}

/// OpenRouter 的三种 `reasoning.*` 条目，加上 Kimi 的 `summary` / `encrypted`。
fn valid_detail(detail: &Map<String, Value>) -> bool {
    common_fields_valid(detail)
        && match detail_type(detail) {
            Some("summary" | "encrypted") => kimi_payload(detail).is_some(),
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
        && detail_type(detail) == Some("reasoning.text")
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

/// null 和空串都算没给。空串若算一个值，后一帧补来的真值就成了冲突，`append_detail` 里
/// 对空 format、空 id 的补齐永远走不到。
fn present<'a>(detail: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    detail
        .get(key)
        .filter(|value| !value.is_null() && value.as_str() != Some(""))
}

fn non_empty_str<'a>(detail: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    detail
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

/// 两个分片在 id、index、format 上各有不同的非空值，或者各带一个不同的签名：它们是两个
/// 条目，不能拼接（opencode 的冲突判定；pi 只看 index）。与 opencode 不同，空串不算一个值，
/// 否则先到的空 format 会把同一条推理的正文和后到的签名拆成两条。
fn conflicting(last: &Map<String, Value>, next: &Map<String, Value>) -> bool {
    let differs =
        |key| matches!((present(last, key), present(next, key)), (Some(a), Some(b)) if a != b);
    differs("id")
        || differs("index")
        || differs("format")
        || matches!(
            (non_empty_str(last, "signature"), non_empty_str(next, "signature")),
            (Some(a), Some(b)) if a != b
        )
}

/// OpenRouter 和 Kimi 都按 delta 流式发送条目：相邻的同类 text 或 summary（任一方没有 index
/// 也算同一条）拼成一条，encrypted 和互相冲突的条目各自独立。
fn append_detail(details: &mut Vec<Map<String, Value>>, detail: Map<String, Value>) {
    if let Some(last) = details.last_mut() {
        let kind = detail_type(&detail);
        let merged = match kind {
            Some("reasoning.text") => Some("text"),
            Some("reasoning.summary" | "summary") => Some("summary"),
            _ => None,
        };
        if let Some(merged) = merged
            && detail_type(last) == kind
            && !conflicting(last, &detail)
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
                    field: None,
                },
                json!({"kind": "details", "details": [
                    {"type": "reasoning.encrypted", "data": "blob", "id": "r1"},
                ]}),
            ),
            (
                ChatReasoningSignature::Details {
                    details: vec![object(json!({"type": "encrypted", "encrypted": "blob"}))],
                    field: Some(ChatReasoningField::ReasoningContent),
                },
                json!({"kind": "details", "details": [
                    {"type": "encrypted", "encrypted": "blob"},
                ], "field": "reasoning_content"}),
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
            r#"{"kind":"details","details":[{"type":"encrypted","data":"x"}]}"#,
            r#"{"kind":"details","details":[{"type":"summary","summary":7}]}"#,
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
            replay.note_detail_deltas(delta.as_array().unwrap());
        }
        assert_eq!(
            ChatReasoningSignature::decode(&replay.into_signature()),
            Some(ChatReasoningSignature::Details {
                field: None,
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
        assert!(!replay.note_detail_deltas(&[json!({"type": "reasoning.unknown"})]));
        assert!(replay.note_detail_deltas(&[json!({"type": "reasoning.encrypted", "data": "e"})]));
        assert_eq!(
            decoded(replay),
            Some(ChatReasoningSignature::Details {
                details: vec![object(json!({"type": "reasoning.encrypted", "data": "e"}))],
                field: Some(ChatReasoningField::Reasoning),
            })
        );
    }

    fn details_of(replay: StreamedReplay) -> Vec<Value> {
        match ChatReasoningSignature::decode(&replay.into_signature()) {
            Some(ChatReasoningSignature::Details { details, .. }) => {
                details.into_iter().map(Value::Object).collect()
            }
            other => panic!("expected details, got {other:?}"),
        }
    }

    /// 相邻的同类分片在 id、format 或签名上各有不同的值，就是两个条目（opencode 的冲突判定）：
    /// 没有 index 时 pi 会把它们拼成一条，丢掉第二条的 id 和签名。
    #[test]
    fn conflicting_deltas_stay_separate() {
        for second in [
            json!({"type": "reasoning.text", "text": "b", "id": "r2"}),
            json!({"type": "reasoning.text", "text": "b", "format": "g"}),
            json!({"type": "reasoning.text", "text": "b", "signature": "s2"}),
        ] {
            let first = json!({"type": "reasoning.text", "text": "a", "id": "r1", "format": "f",
                               "signature": "s1"});
            let mut replay = StreamedReplay::default();
            replay.note_detail_deltas(std::slice::from_ref(&first));
            replay.note_detail_deltas(std::slice::from_ref(&second));
            assert_eq!(details_of(replay), vec![first, second]);
        }
    }

    /// 空串的 id、format 不算一个值：先到的空值不会把同一条推理拆开，后一帧的真值补上去
    /// （opencode 会在这里拆成一条无签名的正文和一条无正文的签名）。
    #[test]
    fn empty_identity_values_do_not_split_an_entry() {
        let mut replay = StreamedReplay::default();
        replay.note_detail_deltas(&[
            json!({"type": "reasoning.text", "text": "The", "id": "", "format": "", "index": 0}),
        ]);
        replay.note_detail_deltas(&[json!({"type": "reasoning.text", "text": " user",
            "id": "r1", "format": "openai-responses-v1", "signature": "sig", "index": 0})]);
        assert_eq!(
            details_of(replay),
            vec![
                json!({"type": "reasoning.text", "text": "The user", "id": "r1",
                        "format": "openai-responses-v1", "signature": "sig", "index": 0})
            ]
        );
    }

    /// 完整 message 里的条目已是成品：相邻、同类、都没有 index 也不拼。
    #[test]
    fn complete_message_details_keep_their_boundaries() {
        let entries = [
            json!({"type": "reasoning.text", "text": "a"}),
            json!({"type": "reasoning.text", "text": "b"}),
            json!({"type": "reasoning.summary", "summary": "c"}),
            json!({"type": "reasoning.summary", "summary": "d"}),
        ];
        let mut replay = StreamedReplay::default();
        assert!(replay.note_complete_details(&entries));
        assert_eq!(details_of(replay), entries.to_vec());

        let mut replay = StreamedReplay::default();
        replay.note_detail_deltas(&entries);
        assert_eq!(
            details_of(replay),
            vec![
                json!({"type": "reasoning.text", "text": "ab"}),
                json!({"type": "reasoning.summary", "summary": "cd"}),
            ]
        );
    }

    /// Kimi 的 summary 分片按 index 拼接，encrypted 独立（opencode 的 Kimi 用例）。只有
    /// summary、没有原始字段时，summary 就是推理文本；有原始字段时推理文本照旧。
    #[test]
    fn kimi_details_merge_and_fill_missing_text() {
        let deltas = [
            json!({"index": 0, "type": "summary", "summary": "Plan"}),
            json!({"index": 0, "type": "summary", "summary": " tools"}),
            json!({"index": 1, "type": "encrypted", "encrypted": "opaque"}),
        ];
        let stored = vec![
            json!({"index": 0, "type": "summary", "summary": "Plan tools"}),
            json!({"index": 1, "type": "encrypted", "encrypted": "opaque"}),
        ];

        let mut replay = StreamedReplay::default();
        for delta in &deltas {
            replay.note_detail_deltas(std::slice::from_ref(delta));
        }
        let (thinking, signature) = replay.finish(String::new());
        assert_eq!(thinking, "Plan tools");
        assert_eq!(
            ChatReasoningSignature::decode(&signature),
            Some(ChatReasoningSignature::Details {
                details: stored.iter().cloned().map(object).collect(),
                field: None,
            })
        );

        let mut replay = StreamedReplay::default();
        replay.note_field(ChatReasoningField::ReasoningContent);
        replay.note_detail_deltas(&deltas);
        let (thinking, signature) = replay.finish("Let me think".into());
        assert_eq!(thinking, "Let me think");
        assert_eq!(
            ChatReasoningSignature::decode(&signature),
            Some(ChatReasoningSignature::Details {
                details: stored.into_iter().map(object).collect(),
                field: Some(ChatReasoningField::ReasoningContent),
            })
        );
    }

    /// 写回规则：OpenRouter 的 details 只写 details；Kimi 的 details 只留类型和内容，正文同时
    /// 写回记录的字段（没有就用 `reasoning_content`，没有正文就写空串）；opaque 带上它记录的
    /// 字段和正文；字段形状取第一个有正文的块；多块正文以换行拼接，空白块不算。
    #[test]
    fn replay_writes_the_recorded_fields_back() {
        let field = |name| ChatReasoningSignature::Field { name };
        let details = ChatReasoningSignature::Details {
            details: vec![object(json!({"type": "reasoning.encrypted", "data": "e"}))],
            field: Some(ChatReasoningField::Reasoning),
        };
        let kimi = |field| ChatReasoningSignature::Details {
            details: vec![
                object(json!({"index": 0, "type": "summary", "summary": "s", "id": "x"})),
                object(json!({"index": 1, "type": "encrypted", "encrypted": "e"})),
            ],
            field,
        };
        let kimi_wire = json!([
            {"type": "summary", "summary": "s"},
            {"type": "encrypted", "encrypted": "e"},
        ]);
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
            (
                vec![("full", kimi(Some(ChatReasoningField::Reasoning)))],
                json!({"role": "assistant", "reasoning": "full", "reasoning_details": kimi_wire}),
            ),
            (
                vec![("s", kimi(None))],
                json!({"role": "assistant", "reasoning_content": "s",
                       "reasoning_details": kimi_wire}),
            ),
            (
                vec![(
                    "",
                    ChatReasoningSignature::Details {
                        details: vec![object(json!({"type": "encrypted", "encrypted": "e"}))],
                        field: None,
                    },
                )],
                json!({"role": "assistant", "reasoning_content": "",
                       "reasoning_details": [{"type": "encrypted", "encrypted": "e"}]}),
            ),
        ];
        for (reasoning, expected) in cases {
            let mut message = json!({"role": "assistant"});
            write_replay(&mut message, &reasoning);
            assert_eq!(message, expected, "{reasoning:?}");
        }
    }
}
