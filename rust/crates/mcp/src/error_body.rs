//! Bounded, redacted rendering of an upstream HTTP error body.
//!
//! Error bodies are attacker-controlled text that ends up in the model context
//! and the UI. Read at most [`MAX_ERROR_BODY_BYTES`], replace known secrets,
//! then clip on a character boundary. Provider adapters apply the same limits
//! to their own error text.

use anyhow::Context;
use futures::StreamExt;
use kloop_protocol::clip_chars;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 4096;
const REDACTED: &str = "[redacted]";

/// Read at most [`MAX_ERROR_BODY_BYTES`] of a response body as lossy UTF-8.
/// A larger body is truncated, not rejected: the status is the useful part.
pub(crate) async fn read_error_body(resp: reqwest::Response) -> anyhow::Result<String> {
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while body.len() < MAX_ERROR_BODY_BYTES {
        let Some(chunk) = stream.next().await else {
            break;
        };
        let chunk = chunk.context("reading the error response body failed")?;
        let take = chunk.len().min(MAX_ERROR_BODY_BYTES - body.len());
        body.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Redact every known secret (and the token part of a `Bearer …` secret) and
/// clip to [`MAX_ERROR_DETAIL_CHARS`] characters. Empty secrets are ignored:
/// replacing an empty string would rewrite the whole body.
pub(crate) fn bounded_detail(body: &str, secrets: &[&str]) -> String {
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

    let mut text = body.to_string();
    for secret in needles {
        text = text.replace(secret, REDACTED);
    }
    clip_chars(&text, MAX_ERROR_DETAIL_CHARS, "…").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens_and_bounds_the_message() {
        let body = format!(
            "{{\"error\":\"invalid_token\",\"token\":\"sk-secret\",\"header\":\"Bearer sk-secret\"}}{}",
            "x".repeat(MAX_ERROR_DETAIL_CHARS * 2)
        );
        let detail = bounded_detail(&body, &["sk-secret"]);
        assert!(!detail.contains("sk-secret"), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
        assert!(detail.chars().count() <= MAX_ERROR_DETAIL_CHARS + 1);
    }

    #[test]
    fn redacts_the_token_inside_a_static_bearer_header() {
        let detail = bounded_detail("rejected Bearer abc123", &["Bearer abc123"]);
        assert_eq!(detail, "rejected [redacted]");
    }

    #[test]
    fn empty_secrets_do_not_rewrite_the_body() {
        assert_eq!(bounded_detail("plain", &[""]), "plain");
    }
}
