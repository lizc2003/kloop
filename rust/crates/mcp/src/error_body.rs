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

    // A JSON body is normalized first: an upstream that echoes a credential as
    // `\u0073...` would otherwise survive a raw string replacement. Non-JSON
    // bodies (HTML, plain text) stay as they came.
    let mut text = match serde_json::from_str::<Value>(&body.text) {
        Ok(value) => serde_json::to_string(&value).unwrap_or_else(|_| body.text.clone()),
        Err(_) => body.text.clone(),
    };
    for secret in needles {
        text = text.replace(secret, REDACTED);
    }
    let mut detail = clip_chars(&text, MAX_ERROR_DETAIL_CHARS, "…").into_owned();
    if body.truncated {
        detail.push('…');
    }
    detail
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
