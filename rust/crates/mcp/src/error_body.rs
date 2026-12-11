//! Bounded, redacted rendering of an upstream HTTP error body.
//!
//! Error bodies are attacker-controlled text that ends up in the model context
//! and the UI. Read at most [`MAX_ERROR_BODY_BYTES`], replace known secrets,
//! then clip on a character boundary. Provider adapters apply the same limits
//! to their own error text.

use anyhow::Context;
use futures::StreamExt;
use kloop_protocol::clip_chars;
use serde_json::Value;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 4096;
const REDACTED: &str = "[redacted]";

pub(crate) struct ErrorBody {
    pub(crate) text: String,
    pub(crate) truncated: bool,
}

/// Read at most [`MAX_ERROR_BODY_BYTES`] of a response body as lossy UTF-8.
/// A larger body is truncated, not rejected: the status is the useful part.
/// `truncated` is reported so callers never mistake a prefix for the whole
/// document.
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
    Ok(ErrorBody {
        text: String::from_utf8_lossy(&body).into_owned(),
        truncated,
    })
}

/// Redact every known secret (and the token part of a `Bearer …` secret) and
/// clip to [`MAX_ERROR_DETAIL_CHARS`] characters. Empty secrets are ignored:
/// replacing an empty string would rewrite the whole body.
pub(crate) fn bounded_detail(body: &ErrorBody, secrets: &[&str]) -> String {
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
    // A longer secret may contain a shorter one; replace it first.
    needles.sort_unstable();
    needles.dedup();
    needles.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.len()));

    // Redact the decoded form, not the raw JSON text: re-serializing a JSON
    // body escapes quotes and backslashes again, so a credential containing
    // either would never match a literal replacement. A body cut by the read
    // cap cannot be parsed, so decode its JSON escapes first; that also exposes
    // `\u0073...` forms the raw text would hide.
    let text = match serde_json::from_str::<Value>(&body.text) {
        Ok(mut value) => {
            redact_value(&mut value, &needles);
            let serialized =
                serde_json::to_string(&value).unwrap_or_else(|_| redact_text(&body.text, &needles));
            // Numbers and booleans serialize as bare text, so a credential
            // echoed as `123456` needs this final pass even though string
            // values were already redacted.
            redact_text(&serialized, &needles)
        }
        Err(_) if looks_like_json(&body.text) => {
            redact_text(&decode_json_escapes(&body.text), &needles)
        }
        Err(_) => redact_text(&body.text, &needles),
    };
    let text = sanitize_display(&text);
    let mut detail = clip_chars(&text, MAX_ERROR_DETAIL_CHARS, "…").into_owned();
    if body.truncated {
        detail.push('…');
    }
    detail
}

/// Keep the detail safe for a terminal and the model: JSON escapes decoded
/// from a truncated body turn `\u001b` and friends into real control
/// characters, and bidi/zero-width text can reorder the line. Newline and tab
/// are the only layout characters kept.
fn sanitize_display(text: &str) -> String {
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

fn redact_text(text: &str, needles: &[&str]) -> String {
    let mut text = text.to_string();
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
        Value::String(text) => {
            let redacted = redact_text(text, needles);
            *text = redacted;
        }
        Value::Array(items) => {
            for item in items {
                redact_value(item, needles);
            }
        }
        Value::Object(map) => {
            let mut redacted = serde_json::Map::with_capacity(map.len());
            for (key, mut value) in std::mem::take(map) {
                redact_value(&mut value, needles);
                redacted.insert(redact_text(&key, needles), value);
            }
            *map = redacted;
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn looks_like_json(text: &str) -> bool {
    // A top-level JSON string is a valid error body too; a truncated one needs
    // the same escape decoding as an object/array.
    matches!(text.trim_start().chars().next(), Some('{' | '[' | '"'))
}

/// Decode JSON string escapes anywhere in `text`, without requiring a complete
/// document. Used only for a truncated body that looks like JSON; it is not a
/// parser and leaves the surrounding punctuation alone.
pub(crate) fn decode_json_escapes(text: &str) -> String {
    use std::iter::Peekable;
    use std::str::Chars;

    fn read_hex4(chars: &mut Peekable<Chars<'_>>) -> Option<u32> {
        let mut code = 0;
        for _ in 0..4 {
            code = code * 16 + chars.next()?.to_digit(16)?;
        }
        Some(code)
    }

    fn read_low_surrogate(chars: &mut Peekable<Chars<'_>>) -> Option<u32> {
        let mut lookahead = chars.clone();
        if lookahead.next() != Some('\\') || lookahead.next() != Some('u') {
            return None;
        }
        let low = read_hex4(&mut lookahead)?;
        if !(0xDC00..=0xDFFF).contains(&low) {
            return None;
        }
        *chars = lookahead;
        Some(low)
    }

    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        let Some(escape) = chars.next() else {
            out.push('\\');
            break;
        };
        match escape {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => match read_hex4(&mut chars) {
                Some(high) if (0xD800..=0xDBFF).contains(&high) => {
                    let code = read_low_surrogate(&mut chars)
                        .map(|low| 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))
                        .and_then(char::from_u32)
                        .unwrap_or('\u{FFFD}');
                    out.push(code);
                }
                Some(code) => out.push(char::from_u32(code).unwrap_or('\u{FFFD}')),
                None => out.push_str("\\u"),
            },
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: impl Into<String>, truncated: bool) -> ErrorBody {
        ErrorBody {
            text: text.into(),
            truncated,
        }
    }

    #[test]
    fn redacts_tokens_and_bounds_the_message() {
        let body = body(
            format!(
                "{{\"error\":\"invalid_token\",\"token\":\"sk-secret\",\"header\":\"Bearer sk-secret\"}}{}",
                "x".repeat(MAX_ERROR_DETAIL_CHARS * 2)
            ),
            false,
        );
        let detail = bounded_detail(&body, &["sk-secret"]);
        assert!(!detail.contains("sk-secret"), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
        assert!(detail.chars().count() <= MAX_ERROR_DETAIL_CHARS + 1);
    }

    #[test]
    fn redacts_the_token_inside_a_static_bearer_header() {
        let detail = bounded_detail(&body("rejected Bearer abc123", false), &["Bearer abc123"]);
        assert_eq!(detail, "rejected [redacted]");
    }

    #[test]
    fn redacts_a_json_escaped_token() {
        let detail = bounded_detail(
            &body(r#"{"error":"bad","token":"\u0073k-secret"}"#, false),
            &["sk-secret"],
        );
        assert!(!detail.contains("sk-secret"), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
    }

    #[test]
    fn redacts_a_token_with_quotes_and_backslashes() {
        let secret = "sk-\"quoted\"-\\slash";
        let body = body(
            serde_json::json!({"error": "bad", "token": secret}).to_string(),
            false,
        );
        let detail = bounded_detail(&body, &[secret]);
        assert!(!detail.contains(secret), "{detail}");
        assert!(!detail.contains("quoted"), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
    }

    #[test]
    fn truncated_json_is_unescaped_before_redaction() {
        let body = body(
            r#"{"error":"bad","token":"\u0073k-secret","detail":"truncated"#,
            true,
        );
        let detail = bounded_detail(&body, &["sk-secret"]);
        assert!(!detail.contains("sk-secret"), "{detail}");
        assert!(!detail.contains("\\u0073"), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
    }

    #[test]
    fn redacts_a_numeric_credential() {
        let body = body(
            serde_json::json!({"error": "bad", "token": 123456}).to_string(),
            false,
        );
        let detail = bounded_detail(&body, &["123456"]);
        assert!(!detail.contains("123456"), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
    }

    #[test]
    fn decoded_control_characters_are_not_shown_raw() {
        let body = body(r#"{"error":"bad","token":"\u001b[31mred","detail":"#, true);
        let detail = bounded_detail(&body, &[]);
        assert!(
            !detail
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\t')),
            "{detail:?}"
        );
        assert!(detail.contains('\u{FFFD}'), "{detail:?}");
    }

    #[test]
    fn truncated_top_level_string_is_unescaped_before_redaction() {
        let body = body(r#""\u0073k-secret diagnostic"#, true);
        let detail = bounded_detail(&body, &["sk-secret"]);
        assert!(!detail.contains("sk-secret"), "{detail}");
        assert!(!detail.contains("\\u0073"), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
    }

    #[test]
    fn empty_secrets_do_not_rewrite_the_body() {
        assert_eq!(bounded_detail(&body("plain", false), &[""]), "plain");
    }

    #[test]
    fn truncation_is_visible() {
        let detail = bounded_detail(&body("partial", true), &[]);
        assert_eq!(detail, "partial…");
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
        assert!(body.truncated);
        assert_eq!(body.text.len(), MAX_ERROR_BODY_BYTES);
    }
}
