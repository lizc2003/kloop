//! Minimal HTML→text: drop script/style/comments, turn block boundaries
//! into newlines, strip tags, decode common entities. Good enough for docs
//! pages; deliberately not a spec-grade parser (no extra dependencies).

pub(crate) fn html_to_text(html: &str) -> String {
    let stripped = strip_container(html, "script");
    let stripped = strip_container(&stripped, "style");
    let stripped = strip_comments(&stripped);
    let bytes = stripped.as_bytes();

    let mut out = String::with_capacity(stripped.len() / 2);
    let mut from = 0;
    while from < stripped.len() {
        let rest = &stripped[from..];
        let Some(c) = rest.chars().next() else {
            break;
        };
        match c {
            // A `<` not followed by a tag-name start is text: `a < b` must keep
            // its tail instead of swallowing everything up to the next `>`.
            '<' if is_tag_start(bytes, from) => {
                let Some(end) = tag_end(bytes, from) else {
                    break; // unterminated tag: drop the trailing fragment
                };
                let tag = stripped[from + 1..end]
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if is_block_tag(&tag) {
                    out.push('\n');
                }
                if tag == "li" && !stripped[from + 1..].starts_with('/') {
                    out.push_str("- ");
                }
                from = end + 1;
            }
            '&' => match decode_entity(rest) {
                Some((decoded, len)) => {
                    out.push_str(&decoded);
                    from += len;
                }
                None => {
                    out.push('&');
                    from += 1;
                }
            },
            _ => {
                out.push(c);
                from += c.len_utf8();
            }
        }
    }
    collapse_whitespace(&out)
}

/// Also used on search snippets, which carry highlight markup.
pub(crate) fn strip_inline_tags(text: &str) -> String {
    html_to_text(text).replace('\n', " ")
}

/// Remove `<tag ...> ... </tag>` blocks (case-insensitive), content and all.
fn strip_container(html: &str, tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::with_capacity(html.len());
    let mut pos = 0;
    while let Some(start) = lower[pos..].find(&open) {
        let start = pos + start;
        out.push_str(&html[pos..start]);
        let after = match lower[start..].find(&close) {
            Some(rel) => {
                let close_at = start + rel;
                match lower[close_at..].find('>') {
                    Some(gt) => close_at + gt + 1,
                    None => lower.len(),
                }
            }
            None => lower.len(),
        };
        pos = after;
    }
    out.push_str(&html[pos..]);
    out
}

/// Only a `<!--` in text starts a comment. A `<!--` inside a quoted attribute
/// value (or inside a tag) is data; treating it as a comment start would drop
/// the rest of the page.
fn strip_comments(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut copied = 0;
    let mut from = 0;
    while let Some(offset) = html[from..].find('<') {
        let start = from + offset;
        if html[start..].starts_with("<!--") {
            out.push_str(&html[copied..start]);
            let end = skip_comment(bytes, start);
            copied = end;
            from = end;
            continue;
        }
        if !is_tag_start(bytes, start) {
            from = start + 1;
            continue;
        }
        // Scanning for the tag end is linear in the tag, so it must only run on
        // an actual tag start. An unterminated tag swallows the rest of the
        // document: there is no text after it, hence no comment start either.
        match tag_end(bytes, start) {
            Some(end) => from = end + 1,
            None => break,
        }
    }
    out.push_str(&html[copied..]);
    out
}

/// Whether the `<` at `start` opens a tag rather than being prose. Anything
/// else after it (`a < b`) is text.
pub(crate) fn is_tag_start(bytes: &[u8], start: usize) -> bool {
    bytes
        .get(start + 1)
        .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(*byte, b'/' | b'!' | b'?'))
}

/// The byte index of the `>` closing the tag that starts at `start`, ignoring a
/// `>` inside a quoted attribute value. Only a quote right after `=` opens a
/// value: an apostrophe anywhere else is data (`<a href=/o'x>`), and treating it
/// as a quote would run the scan to the end of the document.
pub(crate) fn tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = None;
    let mut previous = 0u8;
    for (offset, byte) in bytes[start..].iter().enumerate() {
        match quote {
            Some(open) if *byte == open => quote = None,
            Some(_) => {}
            None if matches!(*byte, b'"' | b'\'') && previous == b'=' => quote = Some(*byte),
            None if *byte == b'>' => return Some(start + offset),
            None => {}
        }
        if !byte.is_ascii_whitespace() {
            previous = *byte;
        }
    }
    None
}

/// The byte index just past the comment that starts at `start` (which begins
/// with `<!--`). An unterminated comment runs to the end of `bytes`.
pub(crate) fn skip_comment(bytes: &[u8], start: usize) -> usize {
    let after_open = start + b"<!--".len();
    match find_bytes(&bytes[after_open..], b"-->") {
        Some(rel) => after_open + rel + b"-->".len(),
        None => bytes.len(),
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "br"
            | "hr"
            | "li"
            | "ul"
            | "ol"
            | "tr"
            | "table"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "blockquote"
            | "pre"
            | "title"
    )
}

/// Decode one entity at the start of `rest` (which begins with '&').
/// Returns (decoded text, byte length consumed).
fn decode_entity(rest: &str) -> Option<(String, usize)> {
    // Entities are short and ASCII; scan only the first dozen bytes for the
    // ';' terminator (a bare '&' in prose must not reach for a distant ';').
    // Walk by chars, not a raw byte slice: `rest` can hold multibyte text
    // right after the '&', and `rest[..12]` would panic on a non-char boundary.
    let semi = rest
        .char_indices()
        .take_while(|(byte, _)| *byte < 12)
        .find(|(_, c)| *c == ';')
        .map(|(byte, _)| byte)?;
    let body = &rest[1..semi];
    let decoded = match body {
        "amp" => "&".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        "nbsp" => " ".to_string(),
        _ => {
            let code = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X"));
            let n = match code {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => body.strip_prefix('#')?.parse().ok()?,
            };
            char::from_u32(n)?.to_string()
        }
    };
    Some((decoded, semi + 1))
}

/// Trim trailing space per line and collapse runs of blank lines.
fn collapse_whitespace(text: &str) -> String {
    let mut out = Vec::new();
    let mut blank_run = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push(String::new());
            }
        } else {
            blank_run = 0;
            out.push(line.to_string());
        }
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_scripts_styles_and_comments() {
        let html = r#"<html><head><title>Doc</title>
            <style>body { color: red }</style>
            <script type="text/javascript">alert("hi")</script>
            </head><body>
            <!-- hidden note -->
            <h1>Title</h1>
            <p>First <b>bold</b> paragraph.</p>
            <ul><li>one</li><li>two</li></ul>
            </body></html>"#;
        let text = html_to_text(html);
        assert!(text.contains("Doc"));
        assert!(text.contains("Title"));
        assert!(text.contains("First bold paragraph."));
        assert!(text.contains("- one"), "{text}");
        assert!(text.contains("- two"));
        assert!(!text.contains("alert"));
        assert!(!text.contains("color: red"));
        assert!(!text.contains("hidden note"));
        assert!(!text.contains('<'));
    }

    /// A `<` that does not start a tag is prose. Treating it as one swallowed
    /// everything up to the next `>`, which is how `a < b and c > d` lost its
    /// middle on text pages.
    #[test]
    fn stray_angle_brackets_stay_in_the_text() {
        assert_eq!(html_to_text("a < b and c > d"), "a < b and c > d");
        assert_eq!(html_to_text("<p>1 < 2 and 3 > 2</p>"), "1 < 2 and 3 > 2");
        assert_eq!(html_to_text("x <"), "x <");
    }

    /// A `>` inside a quoted attribute value does not close the tag.
    #[test]
    fn a_gt_inside_an_attribute_value_does_not_end_the_tag() {
        assert_eq!(html_to_text(r#"<a title="x>y" href="/z">kept</a>"#), "kept");
        assert_eq!(html_to_text("<p data-q='a>b'>only</p>"), "only");
    }

    /// Only a quote that opens an attribute value can hide the `>`. An
    /// apostrophe in an unquoted value or in a processing instruction is data;
    /// treating it as a quote swallowed the rest of the page.
    #[test]
    fn an_apostrophe_outside_a_quoted_value_does_not_hide_the_tag_end() {
        assert_eq!(html_to_text("<a href=/authors/O'Reilly>kept</a>"), "kept");
        assert_eq!(html_to_text("<?note Bob's?>kept"), "kept");
    }

    #[test]
    fn doctype_and_processing_instructions_are_dropped() {
        assert_eq!(html_to_text("<!DOCTYPE html><p>body</p>"), "body");
        assert_eq!(html_to_text("<?xml version=\"1.0\"?><p>body</p>"), "body");
    }

    /// A `<!--` inside a quoted attribute value is data; treating it as a
    /// comment start would delete the whole rest of the page.
    #[test]
    fn a_comment_marker_inside_an_attribute_is_not_a_comment() {
        assert_eq!(
            html_to_text("<div data-marker=\"<!--\"><p>kept</p></div>"),
            "kept"
        );
        assert_eq!(
            html_to_text("<p>a</p><!-- real comment --><p>b</p>"),
            "a\n\nb"
        );
    }

    /// A body full of stray `<` must be scanned once, not once per `<`: the
    /// conversion is synchronous, so a quadratic scan over a 20 MiB download
    /// cannot be interrupted by the HTTP timeout.
    #[test]
    fn stray_angle_brackets_do_not_rescan_the_tail() {
        for input in ["<".repeat(1_000_000), "<a".repeat(500_000)] {
            let expected = input.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(strip_comments(&input));
            });
            let out = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("strip_comments rescanned the tail for every `<`");
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn decodes_entities() {
        assert_eq!(
            html_to_text("a &amp; b &lt;c&gt; &quot;d&quot; &#39;e&#39; &#x41;&nbsp;f"),
            "a & b <c> \"d\" 'e' A f"
        );
        // Unknown / malformed entities pass through literally.
        assert_eq!(html_to_text("R&D &unknown; &#zzz;"), "R&D &unknown; &#zzz;");
    }

    #[test]
    fn bare_amp_before_multibyte_char_does_not_panic() {
        // A bare '&' followed by ~10 ASCII then a multibyte char once put the
        // 12-byte cutoff mid-character and panicked on untrusted web content.
        assert_eq!(html_to_text("&aaaaaaaaaa中文"), "&aaaaaaaaaa中文");
        // The multibyte char landing exactly on the byte-12 boundary.
        assert_eq!(html_to_text("x &bbbbbbbbbb好 y"), "x &bbbbbbbbbb好 y");
        // A real entity right before multibyte text still decodes.
        assert_eq!(html_to_text("&amp;中文"), "&中文");
    }

    #[test]
    fn block_tags_become_newlines_and_blanks_collapse() {
        let text = html_to_text("<p>a</p><div><div><div>b</div></div></div><h2>c</h2>");
        assert_eq!(text, "a\n\nb\n\nc");
    }

    #[test]
    fn strip_inline_tags_flattens_snippets() {
        assert_eq!(
            strip_inline_tags("The <strong>Rust</strong> language"),
            "The Rust language"
        );
    }

    #[test]
    fn survives_malformed_html() {
        assert_eq!(html_to_text("plain no tags"), "plain no tags");
        assert_eq!(html_to_text("broken <tag never closes"), "broken");
        assert_eq!(html_to_text("<script>never closed"), "");
    }
}
