//! Bounded, redacted rendering of an upstream HTTP error body.
//!
//! 错误体最多读取 64 KiB。完整的纯文本和 JSON 都可以脱敏后展示。

use anyhow::Context;
use futures::StreamExt;
use kloop_protocol::clip_chars;
use serde_json::Value;

use crate::McpRpcError;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 4096;
const REDACTED: &str = "[redacted]";

pub(crate) enum ErrorBody {
    Json(Value),
    Text { text: String, truncated: bool },
}

impl ErrorBody {
    pub(crate) fn from_bytes(bytes: &[u8], truncated: bool) -> Self {
        if !truncated && let Ok(value) = serde_json::from_slice(bytes) {
            return Self::Json(value);
        }
        Self::Text {
            text: String::from_utf8_lossy(bytes).into_owned(),
            truncated,
        }
    }

    /// 正文是否提到会话。JSON 只看字符串值：键名可能只是回显请求参数。
    pub(crate) fn mentions_session(&self) -> bool {
        fn in_value(value: &Value) -> bool {
            match value {
                Value::String(text) => in_text(text),
                Value::Array(items) => items.iter().any(in_value),
                Value::Object(map) => map.values().any(in_value),
                Value::Null | Value::Bool(_) | Value::Number(_) => false,
            }
        }
        fn in_text(text: &str) -> bool {
            text.to_ascii_lowercase().contains("session")
        }
        match self {
            Self::Json(value) => in_value(value),
            Self::Text { text, .. } => in_text(text),
        }
    }

    /// 正文若是 JSON-RPC 错误，取出错误码和脱敏、限长后的说明。
    pub(crate) fn rpc_error(&self, secrets: &[&str]) -> Option<McpRpcError> {
        let Self::Json(value) = self else {
            return None;
        };
        let error = &value["error"];
        let code = error["code"].as_i64()?;
        let message = error["message"].as_str().unwrap_or("unknown").to_string();
        let message = sanitize_display(&redact_text(message, &redaction_needles(secrets)));
        Some(McpRpcError {
            code,
            message: clip_chars(&message, MAX_ERROR_DETAIL_CHARS, "…").into_owned(),
        })
    }

    /// 返回可附在 HTTP 状态后的错误详情。
    pub(crate) fn detail_suffix(self, secrets: &[&str]) -> String {
        let needles = redaction_needles(secrets);
        let (text, truncated) = match self {
            Self::Json(mut value) => {
                redact_value(&mut value, &needles);
                let Ok(serialized) = serde_json::to_string(&value) else {
                    return String::new();
                };
                // 数字与布尔值会直接出现在序列化文本中。
                (redact_text(serialized, &needles), false)
            }
            Self::Text { text, truncated } => {
                let start =
                    text.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{FEFF}');
                // 截断可能切开凭据，解析失败的 JSON 也可能仍含转义的凭据。
                if !needles.is_empty() && (truncated || start.starts_with(['{', '[', '"'])) {
                    return String::new();
                }
                (redact_text(text, &needles), truncated)
            }
        };
        let text = sanitize_display(&text);
        if text.is_empty() {
            return String::new();
        }
        let detail = clip_chars(&text, MAX_ERROR_DETAIL_CHARS, "…");
        let marker = if truncated && !detail.ends_with('…') {
            "…"
        } else {
            ""
        };
        format!(": {detail}{marker}")
    }
}

/// 最多读取 64 KiB。完整的 JSON 可供 OAuth 判定与脱敏展示共用。
pub(crate) async fn read_error_body(resp: reqwest::Response) -> anyhow::Result<ErrorBody> {
    let mut body = Vec::new();
    let declared = resp.content_length();
    let mut truncated = declared.is_some_and(|length| length > MAX_ERROR_BODY_BYTES as u64);
    let mut stream = resp.bytes_stream();
    while body.len() < MAX_ERROR_BODY_BYTES {
        let Some(chunk) = stream.next().await else {
            break;
        };
        let chunk = chunk.context("reading the error response body failed")?;
        let take = chunk.len().min(MAX_ERROR_BODY_BYTES - body.len());
        body.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            truncated = true;
            break;
        }
    }
    // Without a declared length, filling the cap means there may be more; do
    // not present the prefix as a complete document.
    if body.len() == MAX_ERROR_BODY_BYTES && declared != Some(MAX_ERROR_BODY_BYTES as u64) {
        truncated = true;
    }
    Ok(ErrorBody::from_bytes(&body, truncated))
}

fn redaction_needles<'a>(secrets: &[&'a str]) -> Vec<&'a str> {
    let mut needles: Vec<&str> = secrets
        .iter()
        .copied()
        .filter(|secret| !secret.is_empty())
        .collect();
    for secret in secrets {
        for prefix in ["Bearer ", "bearer "] {
            if let Some(token) = secret.strip_prefix(prefix)
                && !token.is_empty()
            {
                needles.push(token);
            }
        }
    }
    // 长凭据可能包含短凭据，先替换长的。
    needles.sort_unstable();
    needles.dedup();
    needles.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.len()));
    needles
}

pub(crate) fn sanitize_display(text: &str) -> String {
    text.chars()
        .map(|character| {
            if matches!(character, '\n' | '\t') {
                character
            } else if crate::is_invisible_or_bidi(character) {
                '\u{FFFD}'
            } else {
                character
            }
        })
        .collect()
}

fn redact_text(mut text: String, needles: &[&str]) -> String {
    for secret in needles {
        text = text.replace(secret, REDACTED);
    }
    text
}

/// Redact every string in a parsed JSON value, including object keys. This is
/// what makes quote/backslash-bearing credentials match before serialization
/// escapes them again.
fn redact_value(value: &mut Value, needles: &[&str]) {
    match value {
        Value::String(text) => *text = redact_text(std::mem::take(text), needles),
        Value::Array(items) => {
            for item in items {
                redact_value(item, needles);
            }
        }
        Value::Object(map) => {
            let mut redacted = serde_json::Map::with_capacity(map.len());
            for (key, mut value) in std::mem::take(map) {
                redact_value(&mut value, needles);
                redacted.insert(redact_text(key, needles), value);
            }
            *map = redacted;
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: impl AsRef<str>, truncated: bool) -> ErrorBody {
        ErrorBody::from_bytes(text.as_ref().as_bytes(), truncated)
    }

    #[test]
    fn redacts_tokens_and_bounds_the_message() {
        let detail = body(
            serde_json::json!({
                "error": "invalid_token",
                "header": "Bearer sk-secret",
                "message": "字".repeat(MAX_ERROR_DETAIL_CHARS * 2),
                "token": "sk-secret",
            })
            .to_string(),
            false,
        )
        .detail_suffix(&["sk-secret"]);
        assert!(detail.starts_with(r#": {"error":"invalid_token","header":"Bearer [redacted]""#));
        assert!(!detail.contains("sk-secret"));
        assert!(detail.ends_with('…'));
        assert_eq!(detail.chars().count(), 2 + MAX_ERROR_DETAIL_CHARS + 1);
    }

    #[test]
    fn redacts_the_token_inside_a_static_bearer_header() {
        let detail = body(r#""rejected bearer abc123""#, false).detail_suffix(&["Bearer abc123"]);
        assert_eq!(detail, r#": "rejected bearer [redacted]""#);
    }

    #[test]
    fn mentions_session_reads_text_and_json_values_but_not_keys() {
        for (raw, expected) in [
            ("Invalid Session ID", true),
            (
                r#"{"jsonrpc":"2.0","error":{"code":-32000,"message":"Bad Request: No valid session ID provided"},"id":null}"#,
                true,
            ),
            (r#"{"errors":["unknown session"]}"#, true),
            (r#"{"session_id":"abc","error":"missing field"}"#, false),
            ("bad request", false),
            ("", false),
        ] {
            assert_eq!(body(raw, false).mentions_session(), expected, "{raw}");
        }
    }

    #[test]
    fn redacts_a_json_escaped_token() {
        let detail = body(r#"{"error":"bad","token":"\u0073k-secret"}"#, false)
            .detail_suffix(&["sk-secret"]);
        assert_eq!(detail, r#": {"error":"bad","token":"[redacted]"}"#);
    }

    #[test]
    fn redacts_a_token_with_quotes_and_backslashes() {
        let secret = "sk-\"quoted\"-\\slash";
        let detail = body(
            serde_json::json!({"error": "bad", "token": secret}).to_string(),
            false,
        )
        .detail_suffix(&[secret]);
        assert_eq!(detail, r#": {"error":"bad","token":"[redacted]"}"#);
    }

    #[test]
    fn redacts_a_numeric_credential() {
        let detail = body(r#"{"error":"bad","token":123456}"#, false).detail_suffix(&["123456"]);
        assert_eq!(detail, r#": {"error":"bad","token":[redacted]}"#);
    }

    #[test]
    fn truncated_or_json_like_text_with_credentials_has_no_detail() {
        for (raw, truncated) in [
            (r#""rejected" abc\/def"#, false),
            ("\u{feff} {\"token\":\"abc\\u005c\\/def\"", false),
            (r#""abc\u005c\/def diagnostic"#, true),
            (r#"{"token":"abc\\\/def"}"#, true),
            ("rejected abc", true),
        ] {
            assert_eq!(body(raw, truncated).detail_suffix(&[r"abc\/def"]), "");
        }
    }

    #[test]
    fn complete_plain_text_redacts_the_original_credential_value() {
        let detail = body(r"rejected abc\/def", false).detail_suffix(&[r"abc\/def"]);
        assert_eq!(detail, ": rejected [redacted]");
    }

    #[test]
    fn unauthenticated_detail_filters_display_controls() {
        let detail = body("\u{001b}[31mred\u{202e}\n\ttext", false).detail_suffix(&[]);
        assert_eq!(detail, ": �[31mred�\n\ttext");
    }

    #[test]
    fn empty_secrets_do_not_hide_plain_text() {
        assert_eq!(body("plain", false).detail_suffix(&[""]), ": plain");
    }

    #[test]
    fn truncation_is_visible_without_credentials() {
        assert_eq!(body("partial", true).detail_suffix(&[]), ": partial…");
    }

    #[tokio::test]
    async fn a_capped_body_is_marked_truncated() {
        use wiremock::Mock;
        use wiremock::MockServer;
        use wiremock::ResponseTemplate;
        use wiremock::matchers::any;

        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(400).set_body_string("x".repeat(MAX_ERROR_BODY_BYTES + 10)),
            )
            .mount(&server)
            .await;
        let resp = reqwest::Client::new()
            .get(server.uri())
            .send()
            .await
            .unwrap();
        let body = read_error_body(resp).await.unwrap();
        assert!(matches!(
            body,
            ErrorBody::Text { text, truncated: true } if text.len() == MAX_ERROR_BODY_BYTES
        ));
    }
}
