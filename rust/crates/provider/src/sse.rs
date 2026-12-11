//! Incremental SSE parser: feed arbitrary byte chunks, get complete frames.
//! Handles frames split across chunk boundaries, LF/CRLF/lone-CR line
//! terminators, multi-line data.
//!
//! Byte-level framing lives in [`kloop_protocol::sse`]; this module keeps only
//! the provider interpretation: `event:` and `data:` fields.

use kloop_protocol::sse::SseFeedError;
use kloop_protocol::sse::SseFramer;
use kloop_protocol::sse::frame_lines;

#[derive(Default)]
pub struct SseParser {
    framer: SseFramer,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

impl SseParser {
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseFrame>, crate::ProviderFailure> {
        let mut frames = Vec::new();
        self.framer
            .feed(chunk, crate::stream::STREAM_MAX_FRAME_BYTES, |frame| {
                let raw = std::str::from_utf8(frame).map_err(|invalid| {
                    crate::ProviderFailure::protocol(format!(
                        "SSE frame was not valid UTF-8: {invalid}"
                    ))
                })?;
                frames.extend(parse_frame(raw));
                Ok(())
            })
            .map_err(|error| match error {
                SseFeedError::TooLarge(_) => crate::ProviderFailure::response_too_large(format!(
                    "SSE frame exceeded {} bytes",
                    crate::stream::STREAM_MAX_FRAME_BYTES
                )),
                SseFeedError::Frame(error) => error,
            })?;
        // Same rule as a complete frame: trailing line terminators may be the
        // start of the blank-line separator, so the unfinished frame is capped
        // by its content too. Otherwise the verdict would depend on how many
        // separator bytes happened to arrive with the last chunk.
        if self.framer.buffered_content_len() > crate::stream::STREAM_MAX_FRAME_BYTES {
            return Err(crate::ProviderFailure::response_too_large(format!(
                "unterminated SSE frame exceeded {} bytes",
                crate::stream::STREAM_MAX_FRAME_BYTES
            )));
        }
        Ok(frames)
    }

    /// Validate bytes left when the HTTP body reaches EOF. Invalid UTF-8 is a
    /// non-retryable protocol violation; valid bytes without a blank-line frame
    /// terminator retain Plan 64's retryable incomplete-protocol classification.
    pub fn finish(&self) -> Result<(), crate::ProviderFailure> {
        let buf = self.framer.residual();
        // A lone CR can only be resolved at EOF; a residual made of line
        // terminators is a trailing blank line, not an unfinished frame.
        if buf.iter().all(|byte| matches!(byte, b'\r' | b'\n')) {
            return Ok(());
        }
        std::str::from_utf8(buf).map_err(|error| {
            crate::ProviderFailure::protocol(format!("SSE residual was not valid UTF-8: {error}"))
        })?;
        Err(crate::ProviderFailure::incomplete_protocol(
            "SSE stream ended with an unterminated frame",
        ))
    }
}

/// One complete frame's text, parsed in place. Returns `None` for a frame with
/// no `data:` field: `event: ping\n\n` carries none, and the SSE dispatch
/// algorithm drops a frame whose data buffer stayed empty. A present-but-empty
/// `data:` line still dispatches (the buffer held a newline). Comments (":…")
/// and other fields are ignored.
fn parse_frame(raw: &str) -> Option<SseFrame> {
    let mut event = None;
    let mut data: Option<String> = None;
    for line in frame_lines(raw) {
        if let Some(rest) = line.strip_prefix("event:") {
            event = Some(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let rest = rest.strip_prefix(' ').unwrap_or(rest);
            match &mut data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(rest);
                }
                None => data = Some(rest.to_string()),
            }
        }
    }
    data.map(|data| SseFrame { event, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_thousands_of_frames_in_one_chunk() {
        let mut parser = SseParser::default();
        let mut chunk = String::new();
        for index in 0..5_000 {
            chunk.push_str(&format!("event: e{index}\ndata: {index}\n\n"));
        }
        let frames = parser.feed(chunk.as_bytes()).unwrap();
        assert_eq!(frames.len(), 5_000);
        assert_eq!(
            frames.first().unwrap(),
            &SseFrame {
                event: Some("e0".into()),
                data: "0".into(),
            }
        );
        assert_eq!(
            frames.last().unwrap(),
            &SseFrame {
                event: Some("e4999".into()),
                data: "4999".into(),
            }
        );
        parser.finish().unwrap();
    }

    #[test]
    fn complete_frames_are_delivered_before_an_incomplete_tail() {
        let mut parser = SseParser::default();
        let frames = parser.feed(b"data: one\n\ndata: two\n\ndata: thr").unwrap();
        assert_eq!(
            frames,
            vec![
                SseFrame {
                    event: None,
                    data: "one".into()
                },
                SseFrame {
                    event: None,
                    data: "two".into()
                },
            ]
        );
        let frames = parser.feed(b"ee\n\n").unwrap();
        assert_eq!(
            frames,
            vec![SseFrame {
                event: None,
                data: "three".into()
            }]
        );
    }

    #[test]
    fn parses_frames_split_across_chunks() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"event: message_start\ndata: {\"a\"").unwrap(),
            vec![]
        );
        let frames = p.feed(b":1}\n\ndata: [DONE]\n\n").unwrap();
        assert_eq!(
            frames,
            vec![
                SseFrame {
                    event: Some("message_start".into()),
                    data: "{\"a\":1}".into()
                },
                SseFrame {
                    event: None,
                    data: "[DONE]".into()
                },
            ]
        );
    }

    #[test]
    fn handles_crlf_and_comments() {
        let mut p = SseParser::default();
        let frames = p.feed(b": keepalive\r\ndata: x\r\n\r\n").unwrap();
        assert_eq!(
            frames,
            vec![SseFrame {
                event: None,
                data: "x".into()
            }]
        );
    }

    #[test]
    fn ignores_extra_blank_lines_between_and_after_frames() {
        let mut parser = SseParser::default();
        let frames = parser
            .feed(b"data: one\n\n\ndata: two\r\n\r\n\r\n")
            .unwrap();
        assert_eq!(
            frames,
            vec![
                SseFrame {
                    event: None,
                    data: "one".into(),
                },
                SseFrame {
                    event: None,
                    data: "two".into(),
                },
            ]
        );
        parser.finish().unwrap();
    }

    #[test]
    fn event_value_removes_only_one_optional_space() {
        let mut parser = SseParser::default();
        let frames = parser
            .feed(
                b"event: message_stop\ndata: one\n\nevent:  message_stop\ndata: two\n\nevent: message_stop \ndata: three\n\nevent:\tmessage_stop\ndata: four\n\n",
            )
            .unwrap();
        assert_eq!(
            frames
                .into_iter()
                .map(|frame| frame.event.unwrap())
                .collect::<Vec<_>>(),
            vec![
                "message_stop",
                " message_stop",
                "message_stop ",
                "\tmessage_stop",
            ]
        );
    }

    #[test]
    fn event_only_frames_are_not_dispatched() {
        let mut parser = SseParser::default();
        assert_eq!(
            parser
                .feed(b"event: ping\n\nevent: message_start\ndata: one\n\n")
                .unwrap(),
            vec![SseFrame {
                event: Some("message_start".into()),
                data: "one".into(),
            }]
        );

        // A `data:` line is a field even when its value is empty; the frame
        // still dispatches with an empty payload.
        assert_eq!(
            parser.feed(b"data:\n\n").unwrap(),
            vec![SseFrame {
                event: None,
                data: String::new(),
            }]
        );
    }

    #[test]
    fn multibyte_char_split_across_chunks_is_not_mangled() {
        // "你好" is 6 bytes (3 each). Split the frame mid-character: the '你'
        // straddles the chunk boundary. Per-chunk decoding would corrupt it;
        // whole-frame decoding recovers it intact.
        let mut p = SseParser::default();
        let full = "data: 你好\n\n".as_bytes();
        let split = 8; // 'data: ' (6) + first byte of '你'
        assert_eq!(p.feed(&full[..split]).unwrap(), vec![]);
        let frames = p.feed(&full[split..]).unwrap();
        assert_eq!(
            frames,
            vec![SseFrame {
                event: None,
                data: "你好".into()
            }]
        );
    }

    #[test]
    fn one_byte_chunks_preserve_cross_chunk_separator_detection() {
        let mut parser = SseParser::default();
        let mut frames = Vec::new();
        for byte in b"data: ok\r\n\r\n" {
            frames.extend(parser.feed(&[*byte]).unwrap());
        }
        assert_eq!(
            frames,
            vec![SseFrame {
                event: None,
                data: "ok".into(),
            }]
        );
    }

    #[test]
    fn lone_cr_separates_lines_and_frames() {
        let mut parser = SseParser::default();
        let frames = parser.feed(b"event: one\rdata: a\rdata: b\r\r").unwrap();
        assert_eq!(
            frames,
            vec![SseFrame {
                event: Some("one".into()),
                data: "a\nb".into(),
            }]
        );
        parser.finish().unwrap();
    }

    #[test]
    fn mixed_line_endings_close_frames() {
        let mut parser = SseParser::default();
        let frames = parser
            .feed(b"data: one\r\n\rdata: two\n\r\ndata: three\r\r")
            .unwrap();
        assert_eq!(
            frames,
            vec![
                SseFrame {
                    event: None,
                    data: "one".into(),
                },
                SseFrame {
                    event: None,
                    data: "two".into(),
                },
                SseFrame {
                    event: None,
                    data: "three".into(),
                },
            ]
        );
        parser.finish().unwrap();
    }

    #[test]
    fn trailing_cr_at_chunk_boundary_waits_for_the_next_byte() {
        let mut parser = SseParser::default();
        // A CR may be a lone terminator or half of CRLF: neither choice can
        // complete a frame, so nothing is emitted yet.
        assert_eq!(parser.feed(b"data: ok\r").unwrap(), vec![]);
        // The LF turns that CR into one CRLF terminator, still not a blank line.
        assert_eq!(parser.feed(b"\n").unwrap(), vec![]);
        assert_eq!(
            parser.feed(b"\n").unwrap(),
            vec![SseFrame {
                event: None,
                data: "ok".into(),
            }]
        );
        parser.finish().unwrap();
    }

    #[test]
    fn trailing_cr_that_closes_a_frame_needs_no_more_bytes() {
        let mut parser = SseParser::default();
        assert_eq!(
            parser.feed(b"data: ok\r\r").unwrap(),
            vec![SseFrame {
                event: None,
                data: "ok".into(),
            }]
        );
        // A later LF would only be the leading blank line of the next frame.
        assert_eq!(parser.feed(b"\n").unwrap(), vec![]);
        parser.finish().unwrap();
    }

    #[test]
    fn ignores_extra_blank_lines_using_cr() {
        let mut parser = SseParser::default();
        let frames = parser.feed(b"data: one\r\r\rdata: two\r\r").unwrap();
        assert_eq!(
            frames,
            vec![
                SseFrame {
                    event: None,
                    data: "one".into(),
                },
                SseFrame {
                    event: None,
                    data: "two".into(),
                },
            ]
        );
        parser.finish().unwrap();
    }

    #[test]
    fn frame_cap_counts_content_not_separator_bytes() {
        const MAX: usize = crate::stream::STREAM_MAX_FRAME_BYTES;
        // Content is MAX - 3 bytes; with `\r\n\r\n` the raw frame is MAX + 1.
        let frame = format!("data: {}\r\n\r\n", "x".repeat(MAX - 9));

        let mut whole = SseParser::default();
        assert_eq!(whole.feed(frame.as_bytes()).unwrap().len(), 1);
        whole.finish().unwrap();

        // The same bytes with the final LF in the next chunk: the frame closes
        // on the trailing CR, so the verdict must not change.
        let split = frame.len() - 1;
        let mut chunked = SseParser::default();
        assert_eq!(chunked.feed(&frame.as_bytes()[..split]).unwrap().len(), 1);
        assert_eq!(chunked.feed(b"\n").unwrap(), vec![]);
        chunked.finish().unwrap();

        // Content exactly at the cap whose separator arrives separately: the
        // unfinished-frame check must not count those separator bytes either.
        let at_cap = format!("data: {}\r\n\r\n", "x".repeat(MAX - 6));
        let mut chunked = SseParser::default();
        assert_eq!(chunked.feed(&at_cap.as_bytes()[..MAX + 1]).unwrap(), vec![]);
        assert_eq!(chunked.feed("\n\r\n".as_bytes()).unwrap().len(), 1);
        chunked.finish().unwrap();

        // Over the cap regardless of where the chunk boundary falls.
        let oversized = format!("data: {}\r\n\r\n", "x".repeat(MAX));
        let error = SseParser::default().feed(oversized.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::ResponseTooLarge);
        let split = oversized.len() - 1;
        let mut chunked = SseParser::default();
        let error = chunked.feed(&oversized.as_bytes()[..split]).unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::ResponseTooLarge);
    }

    #[test]
    fn eof_settles_a_trailing_lone_cr_blank_line() {
        let mut parser = SseParser::default();
        assert_eq!(
            parser.feed(b"data: ok\r\r\r").unwrap(),
            vec![SseFrame {
                event: None,
                data: "ok".into(),
            }]
        );
        parser.finish().unwrap();
    }

    #[test]
    fn eof_still_rejects_an_unterminated_cr_frame() {
        let mut parser = SseParser::default();
        assert_eq!(parser.feed(b"data: ok\r").unwrap(), vec![]);
        let error = parser.finish().unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::Protocol);
        assert!(error.is_retryable());
        assert!(error.to_string().contains("unterminated frame"));
    }

    #[test]
    fn rejects_invalid_utf8_in_complete_frame_and_eof_residual() {
        let mut complete = SseParser::default();
        let error = complete.feed(b"data: \xff\n\n").unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::Protocol);
        assert!(!error.is_retryable());
        assert!(error.to_string().contains("not valid UTF-8"));

        let mut residual = SseParser::default();
        assert!(residual.feed(b"data: \xf0\x9f").unwrap().is_empty());
        let error = residual.finish().unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::Protocol);
        assert!(!error.is_retryable());
        assert!(error.to_string().contains("residual"));
    }

    #[test]
    fn eof_distinguishes_empty_and_valid_unterminated_residual() {
        let mut complete = SseParser::default();
        complete.feed(b"data: ok\n\n").unwrap();
        complete.finish().unwrap();

        let mut residual = SseParser::default();
        residual.feed("data: 你好".as_bytes()).unwrap();
        let error = residual.finish().unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::Protocol);
        assert!(error.is_retryable());
        assert!(error.to_string().contains("unterminated frame"));
    }

    #[test]
    fn rejects_complete_and_unterminated_oversized_frames() {
        let mut complete = SseParser::default();
        let complete_frame = format!(
            "data: {}\n\n",
            "x".repeat(crate::stream::STREAM_MAX_FRAME_BYTES)
        );
        let error = complete.feed(complete_frame.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::ResponseTooLarge);

        let mut open = SseParser::default();
        let open_frame = vec![b'x'; crate::stream::STREAM_MAX_FRAME_BYTES + 1];
        let error = open.feed(&open_frame).unwrap_err();
        assert_eq!(error.kind(), &crate::ProviderFailureKind::ResponseTooLarge);
    }
}
