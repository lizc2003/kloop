use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use std::time::SystemTime;

use futures::Stream;
use futures::StreamExt;
use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ReasoningRemovals;
use kloop_protocol::StreamEvent;
use kloop_protocol::Usage;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio::time::Sleep;

use crate::ProviderFailure;
use crate::TimeoutStage;
use crate::classify;
use crate::failure::HttpRetry;
use crate::sse::SseFrame;
use crate::sse::SseParser;

/// How long to wait for response *headers*. Generous because on some proxies the
/// headers do not arrive until the model starts producing, which folds thinking
/// time into this window: measured TTFT on one real gateway is ~3s at low effort but
/// 69–238s at xhigh. At 45s a slow-but-healthy xhigh request looked like a dead
/// connection — one real review burned 34 timeouts, each costing the wait plus a
/// full re-request. Codex's comparable knob (`stream_idle_timeout`) defaults to
/// 300s. A genuinely dead connection is still caught, just later; the wall
/// timeout below remains the real backstop.
pub(crate) const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub(crate) const STREAM_WALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub(crate) const STREAM_MAX_RESPONSE_BYTES: usize = 10 * 1024 * 1024;
pub(crate) const STREAM_MAX_FRAME_BYTES: usize = 1024 * 1024;
const HTTP_ERROR_BODY_BYTES: usize = 64 * 1024;
/// An error body is a short write-up, not a model that has yet to start: 300s
/// (the header budget) would delay a failed request by minutes for no gain.
const HTTP_ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

pub type StreamResult = Result<StreamEvent, ProviderFailure>;

#[derive(Debug)]
pub(crate) struct StreamCompletion {
    pub(crate) outcome: AssistantOutcome,
    pub(crate) usage: Option<Usage>,
    pub(crate) reasoning_removals: ReasoningRemovals,
}

impl StreamCompletion {
    pub(crate) fn new(outcome: AssistantOutcome, usage: Option<Usage>) -> Self {
        Self {
            outcome,
            usage,
            reasoning_removals: ReasoningRemovals::new(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct StreamSink {
    tx: mpsc::Sender<StreamResult>,
}

impl StreamSink {
    pub(crate) async fn text_delta(&self, text: String) -> Result<(), ProviderFailure> {
        self.send(StreamEvent::TextDelta(text)).await
    }

    pub(crate) async fn thinking_delta(&self, text: String) -> Result<(), ProviderFailure> {
        self.send(StreamEvent::ThinkingDelta(text)).await
    }

    pub(crate) async fn block_done(&self, block: AssistantBlock) -> Result<(), ProviderFailure> {
        if !block.has_semantic_payload() {
            return Ok(());
        }
        self.send(StreamEvent::BlockDone(block)).await
    }

    async fn send(&self, event: StreamEvent) -> Result<(), ProviderFailure> {
        self.tx
            .send(Ok(event))
            .await
            .map_err(|_| ProviderFailure::cancelled())
    }
}

/// A stream receiver that owns its producer. Dropping it aborts an in-flight
/// HTTP body read immediately instead of leaving a detached task alive until
/// the provider sends another chunk.
pub struct ProviderStream {
    rx: mpsc::Receiver<StreamResult>,
    producer: JoinHandle<()>,
    semantic_output: bool,
    terminal_seen: bool,
}

impl ProviderStream {
    pub async fn recv(&mut self) -> Option<StreamResult> {
        if self.terminal_seen {
            return None;
        }
        match self.rx.recv().await {
            Some(Ok(event)) => {
                self.semantic_output |= semantic_event(&event);
                self.terminal_seen = matches!(event, StreamEvent::Terminal { .. });
                Some(Ok(event))
            }
            Some(Err(error)) => {
                self.terminal_seen = true;
                Some(Err(error.with_semantic_output(self.semantic_output)))
            }
            None => {
                self.terminal_seen = true;
                Some(Err(ProviderFailure::incomplete_protocol(
                    "provider producer closed without a terminal event",
                )
                .with_semantic_output(self.semantic_output)))
            }
        }
    }
}

fn semantic_event(event: &StreamEvent) -> bool {
    match event {
        StreamEvent::TextDelta(text) | StreamEvent::ThinkingDelta(text) => !text.is_empty(),
        StreamEvent::BlockDone(block) => block.has_semantic_payload(),
        StreamEvent::Terminal { .. } => false,
    }
}

impl Drop for ProviderStream {
    fn drop(&mut self) {
        self.producer.abort();
    }
}

pub(crate) fn spawn_stream<F, Fut>(run: F) -> ProviderStream
where
    F: FnOnce(StreamSink) -> Fut + Send + 'static,
    Fut: Future<Output = Result<StreamCompletion, ProviderFailure>> + Send + 'static,
{
    let (tx, rx) = mpsc::channel(64);
    let sink = StreamSink { tx: tx.clone() };
    let producer = tokio::spawn(async move {
        let terminal = match run(sink).await {
            Ok(completion) => Ok(StreamEvent::Terminal {
                outcome: completion.outcome,
                usage: completion.usage,
                reasoning_removals: completion.reasoning_removals,
            }),
            Err(error) => Err(error),
        };
        let _ = tx.send(terminal).await;
    });
    ProviderStream {
        rx,
        producer,
        semantic_output: false,
        terminal_seen: false,
    }
}

#[derive(Clone, Copy)]
struct StreamLimits {
    idle: Duration,
    wall: Duration,
    response_bytes: usize,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            idle: STREAM_IDLE_TIMEOUT,
            wall: STREAM_WALL_TIMEOUT,
            response_bytes: STREAM_MAX_RESPONSE_BYTES,
        }
    }
}

pub(crate) struct GuardedBody<S> {
    stream: S,
    received: usize,
    limits: StreamLimits,
    idle_sleep: Pin<Box<Sleep>>,
    wall_sleep: Pin<Box<Sleep>>,
}

impl<S> GuardedBody<S> {
    pub(crate) fn new(stream: S) -> Self {
        Self::from_limits(stream, StreamLimits::default())
    }

    #[cfg(test)]
    fn with_limits(stream: S, idle: Duration, wall: Duration, response_bytes: usize) -> Self {
        Self::from_limits(
            stream,
            StreamLimits {
                idle,
                wall,
                response_bytes,
            },
        )
    }

    fn from_limits(stream: S, limits: StreamLimits) -> Self {
        let now = Instant::now();
        Self {
            stream,
            received: 0,
            limits,
            idle_sleep: Box::pin(tokio::time::sleep_until(now + limits.idle)),
            wall_sleep: Box::pin(tokio::time::sleep_until(now + limits.wall)),
        }
    }

    pub(crate) async fn next<T, E>(&mut self) -> Result<Option<T>, ProviderFailure>
    where
        S: Stream<Item = Result<T, E>> + Unpin,
        T: AsRef<[u8]>,
        E: fmt::Display,
    {
        self.idle_sleep
            .as_mut()
            .reset(Instant::now() + self.limits.idle);
        let next = tokio::select! {
            biased;
            _ = self.wall_sleep.as_mut() => {
                return Err(ProviderFailure::timeout(
                    TimeoutStage::Wall,
                    format!("stream exceeded {}s", self.limits.wall.as_secs()),
                ));
            }
            _ = self.idle_sleep.as_mut() => {
                return Err(ProviderFailure::timeout(
                    TimeoutStage::Idle,
                    format!("no response chunk for {}s", self.limits.idle.as_secs()),
                ));
            }
            value = self.stream.next() => value,
        };
        let Some(chunk) = next else {
            return Ok(None);
        };
        let chunk = chunk.map_err(|error| {
            ProviderFailure::transport(format!("response body read failed: {error}"))
        })?;
        self.received = self
            .received
            .checked_add(chunk.as_ref().len())
            .ok_or_else(|| {
                ProviderFailure::response_too_large("response byte counter overflowed")
            })?;
        if self.received > self.limits.response_bytes {
            return Err(ProviderFailure::response_too_large(format!(
                "response exceeded {} bytes",
                self.limits.response_bytes
            )));
        }
        Ok(Some(chunk))
    }
}

/// One SSE response, read frame by frame. A rail keeps its own event state
/// machine and nothing else: the guards around it — idle and wall timeouts, the
/// response byte cap, the frame size cap, whole-frame UTF-8 decoding, and the
/// EOF residue classification — live here once, for all three rails.
pub(crate) struct SseFrames<S> {
    parser: SseParser,
    body: GuardedBody<S>,
    /// Frames already parsed out of the chunk being drained.
    ready: VecDeque<SseFrame>,
    stopped: bool,
    /// Absolute bound on further reads, set once the rail has its semantic
    /// terminal; see [`SseFrames::finish_after`].
    tail_deadline: Option<Instant>,
}

impl<S> SseFrames<S> {
    pub(crate) fn new(stream: S) -> Self {
        Self {
            parser: SseParser::default(),
            body: GuardedBody::new(stream),
            ready: VecDeque::new(),
            stopped: false,
            tail_deadline: None,
        }
    }

    /// The rail holds its terminal. What the current chunk still has is
    /// delivered first — a rail fails closed on frames that follow its
    /// terminal, and those frames have already been paid for — and reading
    /// stops there.
    pub(crate) fn stop(&mut self) {
        self.stopped = true;
    }

    /// Keep reading past the terminal, but only for `wait`. A chat stream's
    /// `finish_reason` frame is followed by the authoritative `include_usage`
    /// report on a later flush and (usually) `[DONE]`; a provider is allowed to
    /// omit `[DONE]` and hold the connection open, so the tail needs its own
    /// bound instead of the 15-minute idle timeout. Frames already parsed are
    /// still delivered; this only caps the wait for more bytes.
    pub(crate) fn finish_after(&mut self, wait: Duration) {
        self.tail_deadline
            .get_or_insert_with(|| Instant::now() + wait);
    }

    /// The next complete frame, or `None` once the rail has stopped or the body
    /// reached EOF. `SseParser::finish` runs only on the EOF path: residue left
    /// by a stream we deliberately stopped reading is not a protocol violation.
    pub(crate) async fn next<T, E>(&mut self) -> Result<Option<SseFrame>, ProviderFailure>
    where
        S: Stream<Item = Result<T, E>> + Unpin,
        T: AsRef<[u8]>,
        E: fmt::Display,
    {
        loop {
            if let Some(frame) = self.ready.pop_front() {
                return Ok(Some(frame));
            }
            if self.stopped {
                return Ok(None);
            }
            let next = match self.tail_deadline {
                Some(deadline) => match tokio::time::timeout_at(deadline, self.body.next()).await {
                    Ok(next) => next,
                    Err(_) => {
                        return Err(ProviderFailure::timeout(
                            TimeoutStage::Idle,
                            "stream tail did not close within its post-terminal grace",
                        ));
                    }
                },
                None => self.body.next().await,
            };
            let Some(chunk) = next? else {
                self.parser.finish()?;
                return Ok(None);
            };
            self.ready.extend(self.parser.feed(chunk.as_ref())?);
        }
    }
}

/// `url` rides along in every failure message. A gateway answers a wrong path
/// with a 404 whose body says nothing about which path it was, and the endpoint
/// is assembled from a configured base plus a rail-chosen suffix — so without it
/// the reader cannot tell a wrong base from a dead gateway. It carries no
/// secret: `validate_base_url` rejects userinfo and query strings.
pub(crate) async fn send_checked(
    req: reqwest::RequestBuilder,
    label: &str,
    url: &str,
    secret: &str,
) -> Result<reqwest::Response, ProviderFailure> {
    let resp = match wait_for_open(req.send(), STREAM_OPEN_TIMEOUT).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            return Err(ProviderFailure::transport(format!(
                "{label} request to {url} failed: {error}"
            )));
        }
        Err(()) => {
            return Err(ProviderFailure::timeout(
                TimeoutStage::Open,
                format!(
                    "{label} response headers from {url} did not arrive within {}s",
                    STREAM_OPEN_TIMEOUT.as_secs()
                ),
            ));
        }
    };
    if resp.status().is_success() {
        if resp
            .content_length()
            .is_some_and(|bytes| bytes > STREAM_MAX_RESPONSE_BYTES as u64)
        {
            return Err(ProviderFailure::response_too_large(format!(
                "response Content-Length exceeded {} bytes",
                STREAM_MAX_RESPONSE_BYTES
            )));
        }
        return Ok(resp);
    }

    let status = resp.status().as_u16();
    let headers = resp.headers();
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let retry_after = header("retry-after-ms")
        .and_then(retry_after_ms_delay)
        .or_else(|| {
            header("retry-after").and_then(|value| retry_after_delay(value, SystemTime::now()))
        });
    let should_retry = match header("x-should-retry") {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    };
    let text = bounded_http_error_body(resp).await;
    // Overflow is the request's own fault, which a server answers with a 4xx.
    // A 429 is excluded outright: `Too many tokens, please wait` is a throttle
    // that the overflow table would otherwise claim, and a summary cannot
    // fix what waiting does. 5xx is the server's fault by definition.
    if (400..500).contains(&status) && status != 429 && classify::is_overflow_text(&text) {
        return Err(ProviderFailure::context_overflow());
    }
    let retry = match should_retry {
        Some(false) => HttpRetry::Never,
        _ if classify::is_quota_text(&text) => HttpRetry::Never,
        Some(true) => HttpRetry::Always,
        None => HttpRetry::ByStatus,
    };
    let text = sanitized_http_error(&text, secret);
    Err(ProviderFailure::http_decided(
        status,
        format!("{label} http {status} from {url}: {text}"),
        retry_after,
        retry,
    ))
}

async fn wait_for_open<F, T>(future: F, limit: Duration) -> Result<T, ()>
where
    F: Future<Output = T>,
{
    tokio::time::timeout(limit, future).await.map_err(|_| ())
}

async fn bounded_http_error_body(mut response: reqwest::Response) -> String {
    let read = async {
        let mut bytes = Vec::new();
        let mut truncated = false;
        loop {
            let next = response.chunk().await;
            match next {
                Ok(Some(chunk)) => {
                    let remaining = HTTP_ERROR_BODY_BYTES.saturating_sub(bytes.len());
                    if chunk.len() >= remaining {
                        bytes.extend_from_slice(&chunk[..remaining]);
                        // Stop at the cap even when this chunk lands exactly on
                        // it: waiting for another byte/EOF would hold the
                        // request open until the error-body timeout.
                        truncated = true;
                        break;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(error) => {
                    return format!("[failed to read response body: {error}]");
                }
            }
        }
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if truncated {
            text.push_str("… [truncated]");
        }
        text
    };
    match tokio::time::timeout(HTTP_ERROR_BODY_TIMEOUT, read).await {
        Ok(text) => text,
        Err(_) => "[response body read timed out]".into(),
    }
}

/// Strip a known credential out of provider-authored text. `None` means the
/// text cannot be made safe and the caller must drop it wholesale: a secret
/// short enough to occur by chance cannot be substring-matched without risking
/// both false negatives on the real thing and mangled output. Every path that
/// surfaces upstream-authored text goes through here — an SSE error frame is as
/// capable of echoing an Authorization header as an HTTP body is.
pub(crate) fn redact_secret(text: &str, secret: &str) -> Option<String> {
    if secret.is_empty() {
        return Some(text.to_string());
    }
    if secret.len() < 8 {
        return None;
    }
    Some(text.replace(secret, "[redacted]"))
}

pub(crate) fn sanitized_http_error(text: &str, secret: &str) -> String {
    let Some(redacted) = redact_secret(text, secret) else {
        return "[response body redacted]".into();
    };
    let mut chars = redacted.chars();
    let mut bounded: String = chars.by_ref().take(4096).collect();
    if chars.next().is_some() {
        bounded.push_str("… [truncated]");
    }
    bounded
}

pub(crate) fn retry_after_delay(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    let delay = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else {
        httpdate::parse_http_date(value)
            .ok()?
            .duration_since(now)
            .unwrap_or(Duration::ZERO)
    };
    Some(delay.min(MAX_RETRY_AFTER))
}

/// `retry-after-ms`, the OpenAI/Anthropic SDKs' millisecond-precision sibling
/// of `Retry-After`: a non-negative float. Capped like `Retry-After`, and in
/// float space first, so an absurd value cannot overflow `Duration`.
pub(crate) fn retry_after_ms_delay(value: &str) -> Option<Duration> {
    let millis = value.trim().parse::<f64>().ok()?;
    if !millis.is_finite() || millis < 0.0 {
        return None;
    }
    let seconds = (millis / 1000.0).min(MAX_RETRY_AFTER.as_secs_f64());
    Duration::try_from_secs_f64(seconds).ok()
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::future::pending;

    use futures::stream;

    use super::*;

    #[test]
    fn fixed_guard_defaults_are_the_public_contract() {
        // 300s, not 45s: on this proxy the headers wait on the model's first
        // token, and xhigh thinking runs past 45s routinely.
        assert_eq!(STREAM_OPEN_TIMEOUT, Duration::from_secs(300));
        assert!(
            STREAM_OPEN_TIMEOUT < STREAM_WALL_TIMEOUT,
            "the wall timeout must stay the outer backstop"
        );
        assert_eq!(STREAM_IDLE_TIMEOUT, Duration::from_secs(15 * 60));
        assert_eq!(STREAM_WALL_TIMEOUT, Duration::from_secs(30 * 60));
        assert_eq!(STREAM_MAX_RESPONSE_BYTES, 10 * 1024 * 1024);
        assert_eq!(STREAM_MAX_FRAME_BYTES, 1024 * 1024);
        assert_eq!(HTTP_ERROR_BODY_TIMEOUT, Duration::from_secs(30));
        assert!(
            HTTP_ERROR_BODY_TIMEOUT < STREAM_OPEN_TIMEOUT,
            "an error body must not wait out the model-start budget"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn open_wait_is_bounded() {
        let result = wait_for_open(pending::<()>(), Duration::from_secs(45)).await;
        assert_eq!(result, Err(()));
    }

    #[tokio::test(start_paused = true)]
    async fn post_terminal_tail_wait_is_bounded() {
        let mut frames = SseFrames::new(stream::pending::<Result<Vec<u8>, Infallible>>());
        frames.finish_after(Duration::from_secs(5));
        let error = frames.next().await.unwrap_err();
        assert_eq!(
            error.kind(),
            &crate::ProviderFailureKind::Timeout {
                stage: TimeoutStage::Idle
            }
        );
        // The bound is absolute rather than refreshed per read, so a caller
        // that ignores the first timeout does not get another grace period.
        let error = frames.next().await.unwrap_err();
        assert!(matches!(
            error.kind(),
            crate::ProviderFailureKind::Timeout { .. }
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn body_distinguishes_idle_and_wall_timeouts() {
        let mut idle = GuardedBody::with_limits(
            stream::pending::<Result<Vec<u8>, Infallible>>(),
            Duration::from_secs(5),
            Duration::from_secs(20),
            100,
        );
        let idle_error = idle.next().await.unwrap_err();
        assert_eq!(
            idle_error.kind(),
            &crate::ProviderFailureKind::Timeout {
                stage: TimeoutStage::Idle
            }
        );

        let mut wall = GuardedBody::with_limits(
            stream::pending::<Result<Vec<u8>, Infallible>>(),
            Duration::from_secs(20),
            Duration::from_secs(5),
            100,
        );
        let wall_error = wall.next().await.unwrap_err();
        assert_eq!(
            wall_error.kind(),
            &crate::ProviderFailureKind::Timeout {
                stage: TimeoutStage::Wall
            }
        );
    }

    #[tokio::test]
    async fn body_caps_total_response_bytes() {
        let chunks: Vec<Result<Vec<u8>, Infallible>> = vec![Ok(vec![0; 6]), Ok(vec![0; 5])];
        let mut body = GuardedBody::with_limits(
            stream::iter(chunks),
            Duration::from_secs(1),
            Duration::from_secs(2),
            10,
        );
        assert_eq!(body.next().await.unwrap().unwrap().len(), 6);
        let error = body.next().await.unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::ResponseTooLarge);
    }

    #[test]
    fn retry_after_supports_seconds_dates_and_cap() {
        let now = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        assert_eq!(retry_after_delay("12", now), Some(Duration::from_secs(12)));
        assert_eq!(
            retry_after_delay("Sun, 06 Nov 1994 08:50:07 GMT", now),
            Some(Duration::from_secs(30))
        );
        assert_eq!(retry_after_delay("600", now), Some(Duration::from_secs(60)));
        assert_eq!(retry_after_delay("later", now), None);
    }

    #[test]
    fn retry_after_ms_is_fractional_non_negative_and_capped() {
        let parsed: Vec<Option<Duration>> = [
            "1500", "0.5", " 250 ", "-1", "soon", "NaN", "inf", "600000", "1e300",
        ]
        .into_iter()
        .map(retry_after_ms_delay)
        .collect();
        assert_eq!(
            parsed,
            vec![
                Some(Duration::from_millis(1500)),
                Some(Duration::from_micros(500)),
                Some(Duration::from_millis(250)),
                None,
                None,
                None,
                None,
                Some(MAX_RETRY_AFTER),
                Some(MAX_RETRY_AFTER),
            ]
        );
    }

    #[test]
    fn http_errors_redact_known_keys_and_bound_untrusted_bodies() {
        let secret = "SENTINEL-provider-key";
        let error = sanitized_http_error(
            &format!("upstream reflected Authorization: Bearer {secret}"),
            secret,
        );
        assert!(!error.contains(secret));
        assert!(error.contains("[redacted]"));

        let long = "界".repeat(5000);
        let bounded = sanitized_http_error(&long, secret);
        assert!(bounded.chars().count() < 4200);
        assert!(bounded.ends_with("… [truncated]"));
    }

    #[test]
    fn short_credentials_redact_the_entire_response_body() {
        assert_eq!(
            sanitized_http_error("server echoed abc", "abc"),
            "[response body redacted]"
        );
    }
}
