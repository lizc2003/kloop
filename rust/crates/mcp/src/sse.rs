//! Incremental SSE parser for streamable-HTTP responses: feed arbitrary byte
//! chunks, get complete frames. Each MCP SSE frame's `data` is one JSON-RPC
//! message. (A near-twin of provider's parser; kept local so the two crates
//! stay decoupled and can diverge.)
//!
//! Buffers raw bytes and decodes only whole frames — a multibyte UTF-8
//! character split across a chunk boundary would mangle into `U+FFFD` if each
//! chunk were decoded on its own; a complete frame is always valid UTF-8
//! because the `\n`/`\r` separators are ASCII.
//!
//! Line endings follow the SSE spec: CRLF, LF, or a lone CR. A lone CR separates
//! both lines and (twice in a row) frames, which `str::lines` would not do.
//!
//! Scanning resumes where the previous feed stopped (minus a few bytes for a
//! separator split across the boundary): a large frame arriving in many chunks
//! costs one pass, not one pass per chunk.

#[derive(Default)]
pub(crate) struct SseParser {
    buf: Vec<u8>,
    /// Bytes of `buf` already searched for a frame separator.
    scanned: usize,
    #[cfg(test)]
    pub(crate) examined: usize,
}

impl SseParser {
    /// Feed a chunk; return the `data` payloads of any frames it completed.
    pub(crate) fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            // A terminator and the CR/LF pair it may extend may straddle the
            // previous scan point.
            let start = self.scanned.saturating_sub(2);
            #[cfg(test)]
            {
                self.examined += self.buf.len().saturating_sub(start);
            }
            let Some(end) = frame_end(&self.buf, start) else {
                self.scanned = self.buf.len();
                break;
            };
            let raw: Vec<u8> = self.buf.drain(..end).collect();
            self.scanned = self.scanned.saturating_sub(end);
            let raw = String::from_utf8_lossy(&raw);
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
        }
        out
    }

    /// Bytes buffered for an unfinished frame.
    pub(crate) fn buffered_len(&self) -> usize {
        self.buf.len()
    }
}

/// Split a frame into lines, treating CRLF, LF, and a lone CR as terminators.
/// Blank lines are dropped: inside a complete frame the only blank lines are
/// the separator already split on.
fn frame_lines(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(['\r', '\n']).filter(|line| !line.is_empty())
}

/// Byte index just past the first blank-line frame separator at or after
/// `from`, or None if no complete frame is buffered yet. A blank line is any two
/// consecutive line terminators: `\n\n`, `\r\n\r\n`, `\r\r`, `\r\n\n`,
/// `\n\r\n`, `\r\n\r`, and so on.
///
/// A CR at the end of the buffer is ambiguous: a lone CR terminator, or the
/// first half of a CRLF the next chunk completes. It cannot finish a frame as
/// the first terminator; as the second it ends the frame either way, leaving at
/// most a leading LF on the next frame, which line splitting ignores.
fn frame_end(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut after_terminator = false;
    while i < buf.len() {
        let terminator = match buf[i] {
            b'\n' => 1,
            b'\r' if buf.get(i + 1) == Some(&b'\n') => 2,
            b'\r' => 1,
            _ => {
                after_terminator = false;
                i += 1;
                continue;
            }
        };
        if after_terminator {
            return Some(i + terminator);
        }
        after_terminator = true;
        i += terminator;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_data_payloads_across_chunks() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"event: message\ndata: {\"a\""),
            Vec::<String>::new()
        );
        assert_eq!(
            p.feed(b":1}\n\n: keepalive\r\ndata: two\r\n\r\n"),
            vec!["{\"a\":1}".to_string(), "two".to_string()]
        );
    }

    #[test]
    fn multibyte_split_is_not_mangled() {
        let mut p = SseParser::default();
        let full = "data: 你好\n\n".as_bytes();
        let split = 8; // 'data: ' (6) + first byte of '你'
        assert_eq!(p.feed(&full[..split]), Vec::<String>::new());
        assert_eq!(p.feed(&full[split..]), vec!["你好".to_string()]);
    }

    #[test]
    fn lone_cr_separates_lines_and_frames() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"event: one\rdata: a\rdata: b\r\r"),
            vec!["a\nb".to_string()]
        );
        assert_eq!(p.buffered_len(), 0);
    }

    #[test]
    fn mixed_line_endings_close_frames() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"data: one\r\n\rdata: two\n\r\ndata: three\r\r"),
            vec!["one".to_string(), "two".to_string(), "three".to_string(),]
        );
        assert_eq!(p.buffered_len(), 0);
    }

    #[test]
    fn trailing_cr_at_chunk_boundary_waits_for_the_next_byte() {
        let mut p = SseParser::default();
        // A CR may be a lone terminator or half of CRLF: neither choice can
        // complete a frame, so nothing is emitted yet.
        assert_eq!(p.feed(b"data: ok\r"), Vec::<String>::new());
        // The LF turns that CR into one CRLF terminator, still not a blank line.
        assert_eq!(p.feed(b"\n"), Vec::<String>::new());
        assert_eq!(p.feed(b"\n"), vec!["ok".to_string()]);
        assert_eq!(p.buffered_len(), 0);
    }

    #[test]
    fn trailing_cr_that_closes_a_frame_needs_no_more_bytes() {
        let mut p = SseParser::default();
        assert_eq!(p.feed(b"data: ok\r\r"), vec!["ok".to_string()]);
        // A later LF is only the leading blank line of the next frame.
        assert_eq!(p.feed(b"\ndata: next\r\r"), vec!["next".to_string()]);
        assert_eq!(p.buffered_len(), 0);
    }

    #[test]
    fn ignores_extra_blank_lines_using_cr() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"data: one\r\r\rdata: two\r\r"),
            vec!["one".to_string(), "two".to_string()]
        );
        assert_eq!(p.buffered_len(), 0);
    }

    /// A frame split across many chunks is scanned once, not once per chunk.
    #[test]
    fn unfinished_frame_is_not_rescanned_from_the_start() {
        const CHUNK: usize = 16 * 1024;
        const CHUNKS: usize = 64; // 1 MiB, below the wire cap
        let mut p = SseParser::default();
        for _ in 0..CHUNKS {
            assert!(p.feed(&vec![b'x'; CHUNK]).is_empty());
        }
        assert_eq!(p.buffered_len(), CHUNK * CHUNKS);
        // The old parser examined the whole buffer every feed (CHUNKS/2 × the
        // buffer size, ~32 MiB); the resuming scan touches each byte about once.
        assert!(
            p.examined < 2 * CHUNK * CHUNKS,
            "examined {} bytes",
            p.examined
        );

        // A separator that straddles the boundary still closes the frame.
        assert!(p.feed(b"\n\n").is_empty());
        assert_eq!(p.buffered_len(), 0);
    }
}
