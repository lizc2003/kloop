//! Incremental SSE parser for streamable-HTTP responses: feed arbitrary byte
//! chunks, get complete frames. Each MCP SSE frame's `data` is one JSON-RPC
//! message.
//!
//! Byte-level framing lives in [`kloop_protocol::sse`]; this module keeps only
//! the MCP interpretation: collect `data:` lines and join them with `\n`.

use kloop_protocol::sse::SseFeedError;
use kloop_protocol::sse::SseFramer;
use kloop_protocol::sse::frame_lines;

#[derive(Default)]
pub(crate) struct SseParser {
    framer: SseFramer,
}

impl SseParser {
    /// Feed a chunk; return the `data` payloads of any frames it completed.
    /// `Err(content_bytes)` reports a complete frame whose content exceeds the
    /// crate wire cap; the same check runs on unfinished frames, so the
    /// verdict does not depend on where the separator falls across chunks.
    pub(crate) fn feed(&mut self, chunk: &[u8]) -> Result<Vec<String>, usize> {
        let mut out = Vec::new();
        self.framer
            .feed(chunk, crate::MAX_WIRE_MESSAGE_BYTES, |frame| {
                // A complete frame is valid UTF-8 except for payload bytes the
                // server itself got wrong; keep the old lossy handling rather
                // than failing the whole call.
                let raw = String::from_utf8_lossy(frame);
                let mut data_lines = Vec::new();
                for line in frame_lines(&raw) {
                    if let Some(rest) = line.strip_prefix("data:") {
                        data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                    }
                    // event:/id:/retry:/comments (":...") are irrelevant here.
                }
                if !data_lines.is_empty() {
                    out.push(data_lines.join("\n"));
                }
                Ok::<(), std::convert::Infallible>(())
            })
            .map_err(|error| match error {
                SseFeedError::TooLarge(content_len) => content_len,
                SseFeedError::Frame(never) => match never {},
            })?;
        Ok(out)
    }

    /// Content bytes buffered for an unfinished frame, excluding the trailing
    /// run of line terminators that may be the start of the blank-line
    /// separator. The wire cap counts this so the same frame gets the same
    /// verdict whatever chunk boundary its separator lands on.
    pub(crate) fn buffered_content_len(&self) -> usize {
        self.framer.buffered_content_len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_data_payloads_across_chunks() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"event: message\ndata: {\"a\"").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            p.feed(b":1}\n\n: keepalive\r\ndata: two\r\n\r\n").unwrap(),
            vec!["{\"a\":1}".to_string(), "two".to_string()]
        );
    }

    #[test]
    fn multibyte_split_is_not_mangled() {
        let mut p = SseParser::default();
        let full = "data: 你好\n\n".as_bytes();
        let split = 8; // 'data: ' (6) + first byte of '你'
        assert_eq!(p.feed(&full[..split]).unwrap(), Vec::<String>::new());
        assert_eq!(p.feed(&full[split..]).unwrap(), vec!["你好".to_string()]);
    }

    #[test]
    fn lone_cr_separates_lines_and_frames() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"event: one\rdata: a\rdata: b\r\r").unwrap(),
            vec!["a\nb".to_string()]
        );
        assert_eq!(p.buffered_content_len(), 0);
    }

    #[test]
    fn mixed_line_endings_close_frames() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"data: one\r\n\rdata: two\n\r\ndata: three\r\r")
                .unwrap(),
            vec!["one".to_string(), "two".to_string(), "three".to_string(),]
        );
        assert_eq!(p.buffered_content_len(), 0);
    }

    #[test]
    fn trailing_cr_at_chunk_boundary_waits_for_the_next_byte() {
        let mut p = SseParser::default();
        // A CR may be a lone terminator or half of CRLF: neither choice can
        // complete a frame, so nothing is emitted yet.
        assert_eq!(p.feed(b"data: ok\r").unwrap(), Vec::<String>::new());
        // The LF turns that CR into one CRLF terminator, still not a blank line.
        assert_eq!(p.feed(b"\n").unwrap(), Vec::<String>::new());
        assert_eq!(p.feed(b"\n").unwrap(), vec!["ok".to_string()]);
        assert_eq!(p.buffered_content_len(), 0);
    }

    #[test]
    fn trailing_cr_that_closes_a_frame_needs_no_more_bytes() {
        let mut p = SseParser::default();
        assert_eq!(p.feed(b"data: ok\r\r").unwrap(), vec!["ok".to_string()]);
        // A later LF is only the leading blank line of the next frame.
        assert_eq!(
            p.feed(b"\ndata: next\r\r").unwrap(),
            vec!["next".to_string()]
        );
        assert_eq!(p.buffered_content_len(), 0);
    }

    #[test]
    fn ignores_extra_blank_lines_using_cr() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"data: one\r\r\rdata: two\r\r").unwrap(),
            vec!["one".to_string(), "two".to_string()]
        );
        assert_eq!(p.buffered_content_len(), 0);
    }

    #[test]
    fn lf_completing_a_split_crlf_is_not_buffered_into_the_next_frame() {
        let mut p = SseParser::default();
        assert_eq!(p.feed(b"data: one\r\r").unwrap(), vec!["one".to_string()]);
        // The CR closed the frame, so this LF only completes that separator
        // and must not sit in front of the next frame's bytes.
        assert_eq!(p.feed(b"\ndata: two").unwrap(), Vec::<String>::new());
        assert_eq!(p.buffered_content_len(), "data: two".len());
        assert_eq!(p.feed(b"\r\r").unwrap(), vec!["two".to_string()]);
    }

    #[test]
    fn completed_frame_over_the_cap_is_rejected_regardless_of_chunking() {
        const MAX: usize = crate::MAX_WIRE_MESSAGE_BYTES;
        let content = vec![b'x'; MAX + 1];
        let mut frame = content.clone();
        frame.extend_from_slice(b"\r\n\r\n");

        let mut whole = SseParser::default();
        assert_eq!(whole.feed(&frame), Err(MAX + 1));

        // Same bytes with the separator in the next chunk: the frame is only
        // complete then, and must still be rejected instead of being consumed.
        let mut chunked = SseParser::default();
        assert_eq!(chunked.feed(&content), Ok(vec![]));
        assert_eq!(chunked.feed(b"\r\n\r\n"), Err(MAX + 1));
    }

    #[test]
    fn unfinished_frame_budget_counts_content_not_separator() {
        const MAX: usize = crate::MAX_WIRE_MESSAGE_BYTES;
        let mut p = SseParser::default();
        p.feed(&vec![b'x'; MAX]).unwrap();
        assert_eq!(p.buffered_content_len(), MAX);
        // The first CR of a separator must not push the count past the cap;
        // the same frame in one chunk is accepted after the frame is consumed.
        p.feed(b"\r").unwrap();
        assert_eq!(p.buffered_content_len(), MAX);
        assert!(p.buffered_content_len() <= MAX);
        p.feed(b"\n\r\n").unwrap();
        assert_eq!(p.buffered_content_len(), 0);
    }

    /// One chunk with many frames is not drained per frame.
    #[test]
    fn parses_many_frames_in_one_chunk() {
        let mut p = SseParser::default();
        let mut chunk = String::new();
        for index in 0..5_000 {
            chunk.push_str(&format!("data: {index}\r\r"));
        }
        let frames = p.feed(chunk.as_bytes()).unwrap();
        assert_eq!(frames.len(), 5_000);
        assert_eq!(frames.first().unwrap(), "0");
        assert_eq!(frames.last().unwrap(), "4999");
        assert_eq!(p.buffered_content_len(), 0);
    }

    /// A large frame spread over many chunks completes when its separator
    /// finally arrives.
    #[test]
    fn unfinished_frame_is_buffered_across_chunks() {
        const CHUNK: usize = 16 * 1024;
        const CHUNKS: usize = 64; // 1 MiB, below the wire cap
        let mut p = SseParser::default();
        for _ in 0..CHUNKS {
            assert!(p.feed(&vec![b'x'; CHUNK]).unwrap().is_empty());
        }
        assert_eq!(p.buffered_content_len(), CHUNK * CHUNKS);

        // A separator that straddles the boundary still closes the frame.
        assert!(p.feed(b"\n\n").unwrap().is_empty());
        assert_eq!(p.buffered_content_len(), 0);
    }
}
