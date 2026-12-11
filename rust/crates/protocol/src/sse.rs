//! Byte-level SSE framing shared by the provider and MCP transports.
//!
//! This module owns only what both consumers must agree on: finding a frame's
//! blank-line separator, splitting a frame into lines, skipping leading blank
//! lines, and measuring the buffered content that is not yet a frame. What a
//! frame means (provider event/data fields vs. an MCP JSON-RPC `data` payload)
//! stays in each crate, as does the wire cap.
//!
//! Line endings follow the SSE spec: CRLF, LF, or a lone CR. A CR at the end of
//! the buffer is ambiguous — a lone terminator or the first half of a CRLF — so
//! it is held until the next byte or end of stream.
//!
//! Buffers raw bytes and decodes only whole frames: a multibyte UTF-8 character
//! split across a chunk boundary would mangle into `U+FFFD` if each chunk were
//! decoded on its own; a complete frame is always valid UTF-8 because the
//! `\n`/`\r` separators are ASCII.

#[derive(Default)]
pub struct SseFramer {
    buf: Vec<u8>,
    /// Rescan start from the previous feed: the last two bytes are examined
    /// again so a separator split across the boundary is not missed.
    scan_from: usize,
}

/// Failure from [`SseFramer::feed`]: the frame cap was exceeded, or the
/// caller's frame handler rejected a frame.
#[derive(Debug, PartialEq, Eq)]
pub enum SseFeedError<E> {
    TooLarge(usize),
    Frame(E),
}

impl SseFramer {
    /// Feed a chunk and hand each completed frame's raw bytes to `on_frame`.
    /// The slice borrows the framer's buffer, so the caller parses in place;
    /// nothing is copied per frame.
    ///
    /// `TooLarge(bytes)` reports a complete frame whose content exceeds
    /// `max_frame_bytes`; the same check must be run on an unfinished frame via
    /// [`Self::buffered_content_len`], so the verdict does not depend on where
    /// the separator falls across chunks. `Frame` carries the handler's own
    /// error and stops at that frame.
    ///
    /// Frames are parsed in place and the consumed prefix is dropped once at
    /// the end: draining per frame memmoves the whole remainder, which goes
    /// quadratic when one chunk carries thousands of small frames.
    pub fn feed<F, E>(
        &mut self,
        chunk: &[u8],
        max_frame_bytes: usize,
        mut on_frame: F,
    ) -> Result<(), SseFeedError<E>>
    where
        F: FnMut(&[u8]) -> Result<(), E>,
    {
        self.buf.extend_from_slice(chunk);
        let mut consumed = 0;
        let mut scan_from = self.scan_from;
        let mut outcome = None;
        loop {
            // Blank lines separate frames, and a stream may open with them.
            // A trailing CR stays: the next chunk decides whether it was a
            // lone CR or the first half of CRLF. Dropping the leading
            // terminators also removes an LF that completed a CR which already
            // closed the previous frame, so it cannot inflate the next frame's
            // budget.
            while consumed < self.buf.len() {
                consumed += match self.buf[consumed] {
                    b'\n' => 1,
                    b'\r' if self.buf.get(consumed + 1) == Some(&b'\n') => 2,
                    b'\r' if consumed + 1 < self.buf.len() => 1,
                    _ => break,
                };
            }
            scan_from = scan_from.max(consumed);
            let Some((content_end, end)) = frame_end(&self.buf, scan_from) else {
                break;
            };
            // Count the frame, not the blank-line separator: the separator's
            // byte length depends on which line ending the server used and on
            // where the chunk boundary fell, and the same frame must get the
            // same verdict either way.
            let content_len = content_end - consumed;
            if content_len > max_frame_bytes {
                outcome = Some(SseFeedError::TooLarge(content_len));
                break;
            }
            let frame_start = consumed;
            consumed = end;
            scan_from = end;
            if let Err(error) = on_frame(&self.buf[frame_start..end]) {
                outcome = Some(SseFeedError::Frame(error));
                break;
            }
        }
        self.buf.drain(..consumed);
        if outcome.is_some() {
            // A callback error stops before scanning the rest of the buffer,
            // and an oversized frame was left unconsumed. The next feed must
            // re-examine from the start of the remaining bytes, not from the
            // old buffer's tail.
            self.scan_from = 0;
        } else {
            self.scan_from = self.buf.len().saturating_sub(2);
        }
        match outcome {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Content bytes buffered for an unfinished frame, excluding the trailing
    /// run of line terminators that may be the start of the blank-line
    /// separator. The wire cap counts this so the same frame gets the same
    /// verdict whatever chunk boundary its separator lands on.
    pub fn buffered_content_len(&self) -> usize {
        self.buf
            .iter()
            .rposition(|byte| !matches!(byte, b'\r' | b'\n'))
            .map_or(0, |last| last + 1)
    }

    /// Bytes left after the last complete frame. Callers decide whether they
    /// are trailing blank lines, invalid UTF-8, or an unfinished frame.
    pub fn residual(&self) -> &[u8] {
        &self.buf
    }
}

/// Split a frame into lines, treating CRLF, LF, and a lone CR as terminators.
/// Blank lines are dropped: inside a complete frame the only blank lines are
/// the separator already split on.
pub fn frame_lines(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(['\r', '\n']).filter(|line| !line.is_empty())
}

/// `(content_end, frame_end)` for the first blank-line frame separator at or
/// after `scan_from`, or None if no complete frame is buffered yet.
/// `content_end` is where the separator's first terminator starts (so it
/// measures the frame itself), and `frame_end` is just past the separator.
///
/// A blank line is any two consecutive line terminators, so besides `\n\n`
/// and `\r\n\r\n` this covers `\r\r`, `\r\n\n`, `\n\r\n`, `\r\n\r`, and the
/// rest.
///
/// A CR at the end of the buffer is ambiguous: it is a lone CR terminator, or
/// the first half of a CRLF that the next chunk completes. As the first
/// terminator that cannot finish a frame, the scan simply stops; as the second
/// it ends the frame either way, and any later LF is a leading blank line of
/// the next frame.
fn frame_end(buf: &[u8], scan_from: usize) -> Option<(usize, usize)> {
    let mut i = scan_from;
    let mut first_terminator = None;
    while i < buf.len() {
        let terminator = match buf[i] {
            b'\n' => 1,
            b'\r' if buf.get(i + 1) == Some(&b'\n') => 2,
            b'\r' => 1,
            _ => {
                first_terminator = None;
                i += 1;
                continue;
            }
        };
        if let Some(content_end) = first_terminator {
            return Some((content_end, i + terminator));
        }
        first_terminator = Some(i);
        i += terminator;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(frame: &[u8]) -> Vec<String> {
        frame_lines(std::str::from_utf8(frame).unwrap())
            .map(str::to_string)
            .collect()
    }

    fn collect(framer: &mut SseFramer, chunk: &[u8], max: usize) -> Result<Vec<Vec<u8>>, usize> {
        let mut frames = Vec::new();
        match framer.feed(chunk, max, |frame| {
            frames.push(frame.to_vec());
            Ok::<(), std::convert::Infallible>(())
        }) {
            Ok(()) => Ok(frames),
            Err(SseFeedError::TooLarge(content_len)) => Err(content_len),
            Err(SseFeedError::Frame(never)) => match never {},
        }
    }

    #[test]
    fn frames_split_across_chunks_and_leading_blank_lines() {
        let mut framer = SseFramer::default();
        assert!(
            collect(&mut framer, b"\r\ndata: one\r", 64)
                .unwrap()
                .is_empty()
        );
        let frames = collect(&mut framer, b"\n\r\ndata: two\n\n", 64).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(lines(&frames[0]), vec!["data: one"]);
        assert_eq!(lines(&frames[1]), vec!["data: two"]);
        assert_eq!(framer.buffered_content_len(), 0);
    }

    #[test]
    fn trailing_cr_at_chunk_boundary_waits_for_the_next_byte() {
        let mut framer = SseFramer::default();
        assert!(collect(&mut framer, b"data: ok\r", 64).unwrap().is_empty());
        assert!(collect(&mut framer, b"\n", 64).unwrap().is_empty());
        let frames = collect(&mut framer, b"\n", 64).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(lines(&frames[0]), vec!["data: ok"]);
    }

    #[test]
    fn complete_and_unfinished_frames_share_the_content_cap() {
        let mut whole = SseFramer::default();
        assert_eq!(collect(&mut whole, b"abc\n\n", 3).unwrap().len(), 1);
        assert_eq!(collect(&mut whole, b"abcd\n\n", 3), Err(4));

        let mut partial = SseFramer::default();
        assert!(collect(&mut partial, b"abc\r", 3).unwrap().is_empty());
        assert_eq!(partial.buffered_content_len(), 3);
    }

    #[test]
    fn a_callback_error_does_not_skip_buffered_frames_on_retry() {
        let mut framer = SseFramer::default();
        let mut first = true;
        let error = framer
            .feed(b"data: one\n\ndata: two\n\ndata: three\n\n", 64, |_| {
                if first {
                    first = false;
                    Err("stop")
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert_eq!(error, SseFeedError::Frame("stop"));

        // Two complete frames were already in the buffer and must both be
        // found again; a cursor at the old tail would skip the first boundary.
        let mut frames = Vec::new();
        framer
            .feed(b"", 64, |frame| {
                frames.push(frame.to_vec());
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(lines(&frames[0]), vec!["data: two"]);
        assert_eq!(lines(&frames[1]), vec!["data: three"]);
        assert_eq!(framer.buffered_content_len(), 0);
    }
}
