//! Minimal HTML→text: drop script/style/comments, turn block boundaries
//! into newlines, strip tags, decode common entities. Good enough for docs
//! pages; deliberately not a spec-grade parser (no extra dependencies).

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Syntax {
    Html,
    Xhtml,
}

pub(crate) fn html_to_text(html: &str, syntax: Syntax) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() / 2);
    let mut from = 0;
    while from < html.len() {
        let rest = &html[from..];
        let Some(c) = rest.chars().next() else {
            break;
        };
        match c {
            '<' if rest.starts_with("<!--") => from = skip_comment(bytes, from),
            // A `<` not followed by a tag-name start is text: `a < b` must keep
            // its tail instead of swallowing everything up to the next `>`.
            '<' if is_tag_start(bytes, from) => {
                let Some(end) = tag_end(bytes, from, syntax) else {
                    break; // unterminated tag: drop the trailing fragment
                };
                let markup = &html[from + 1..end];
                let tag = markup
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                from = end + 1;
                if matches!(tag.as_str(), "script" | "style") && !markup.starts_with('/') {
                    if syntax == Syntax::Html || !markup.ends_with('/') {
                        from = skip_raw_element(bytes, from, tag.as_bytes(), syntax);
                    }
                    continue;
                }
                if is_block_tag(&tag) {
                    out.push('\n');
                }
                if tag == "li" && !markup.starts_with('/') {
                    out.push_str("- ");
                }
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
    html_to_text(text, Syntax::Html).replace('\n', " ")
}

/// 从 script/style 的起始标签后找结束标签。内容里的注释和起始标签无需解析。
fn skip_raw_element(bytes: &[u8], mut from: usize, name: &[u8], syntax: Syntax) -> usize {
    while let Some(offset) = find_bytes(&bytes[from..], b"</") {
        let start = from + offset;
        let tail = &bytes[start + 2..];
        if let Some(candidate) = tail.get(..name.len())
            && candidate.eq_ignore_ascii_case(name)
            && tail
                .get(name.len())
                .is_some_and(|byte| byte.is_ascii_whitespace() || matches!(*byte, b'/' | b'>'))
        {
            return tag_end(bytes, start, syntax).map_or(bytes.len(), |end| end + 1);
        }
        from = start + 2;
    }
    bytes.len()
}

/// Whether the `<` at `start` opens a tag rather than being prose. Anything
/// else after it (`a < b`) is text.
pub(crate) fn is_tag_start(bytes: &[u8], start: usize) -> bool {
    bytes
        .get(start + 1)
        .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(*byte, b'/' | b'!' | b'?'))
}

/// 返回标签或 XHTML 处理指令末尾 `>` 的字节下标。
pub(crate) fn tag_end(bytes: &[u8], start: usize, syntax: Syntax) -> Option<usize> {
    let tag = &bytes[start..];
    if syntax == Syntax::Xhtml
        && let Some(data) = tag.strip_prefix(b"<?")
    {
        return find_bytes(data, b"?>").map(|end| start + 2 + end + 1);
    }

    enum AttributeValue {
        Outside,
        BeforeValue,
        Unquoted,
        Quoted(u8),
    }
    use AttributeValue::*;

    let mut state = Outside;
    for (offset, &byte) in tag.iter().enumerate() {
        state = match (state, byte) {
            (Quoted(open), byte) if byte == open => Outside,
            (quoted @ Quoted(_), _) => quoted,
            (_, b'>') => return Some(start + offset),
            (Outside, b'=') => BeforeValue,
            (BeforeValue, b'"' | b'\'') => Quoted(byte),
            (BeforeValue, byte) if !byte.is_ascii_whitespace() => Unquoted,
            (Unquoted, byte) if byte.is_ascii_whitespace() => Outside,
            (state, _) => state,
        };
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
            <script type="text/javascript">alert("<!--")</SCRIPT>
            </head><body>
            <!-- hidden note <script> -->
            <h1>Title</h1>
            <p>First <b>bold</b> paragraph.</p>
            <ul><li>one</li><li>two</li></ul>
            </body></html>"#;
        let text = html_to_text(html, Syntax::Html);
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
        assert_eq!(
            html_to_text("a < b and c > d", Syntax::Html),
            "a < b and c > d"
        );
        assert_eq!(
            html_to_text("<p>1 < 2 and 3 > 2</p>", Syntax::Html),
            "1 < 2 and 3 > 2"
        );
        assert_eq!(html_to_text("x <", Syntax::Html), "x <");
    }

    /// A `>` inside a quoted attribute value does not close the tag.
    #[test]
    fn a_gt_inside_an_attribute_value_does_not_end_the_tag() {
        assert_eq!(
            html_to_text(r#"<a href=/z title = "x>y">kept</a>"#, Syntax::Html),
            "kept"
        );
        assert_eq!(
            html_to_text("<p data-q='a>b'>only</p>", Syntax::Html),
            "only"
        );
    }

    #[test]
    fn an_apostrophe_in_an_unquoted_value_does_not_hide_the_tag_end() {
        for markup in [
            "<a href=/authors/O'Reilly>kept</a>",
            "<a href=/search?q='term>kept</a>",
        ] {
            assert_eq!(html_to_text(markup, Syntax::Html), "kept");
        }
    }

    #[test]
    fn doctype_and_processing_instructions_are_dropped() {
        assert_eq!(
            html_to_text("<!DOCTYPE html><p>body</p>", Syntax::Html),
            "body"
        );
        assert_eq!(
            html_to_text("<?xml version=\"1.0\"?><p>body</p>", Syntax::Html),
            "body"
        );
        assert_eq!(html_to_text("<?note Bob's?>kept", Syntax::Html), "kept");
        assert_eq!(html_to_text("<?note>kept", Syntax::Html), "kept");
    }

    /// A `<!--` inside a quoted attribute value is data; treating it as a
    /// comment start would delete the whole rest of the page.
    #[test]
    fn a_comment_marker_inside_an_attribute_is_not_a_comment() {
        assert_eq!(
            html_to_text("<div data-marker=\"<!--\"><p>kept</p></div>", Syntax::Html),
            "kept"
        );
        assert_eq!(
            html_to_text("<p>a</p><!-- real comment --><p>b</p>", Syntax::Html),
            "a\n\nb"
        );
        assert_eq!(html_to_text("<<!-- comment -->a", Syntax::Html), "<a");
    }

    /// A body full of stray `<` must be scanned once, not once per `<`: the
    /// conversion is synchronous, so a quadratic scan over a 20 MiB download
    /// cannot be interrupted by the HTTP timeout.
    #[test]
    fn stray_angle_brackets_do_not_rescan_the_tail() {
        let stray = "<".repeat(1_000_000);
        for (input, expected) in [
            (stray.clone(), stray),
            ("<a".repeat(500_000), String::new()),
        ] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(html_to_text(&input, Syntax::Html));
            });
            let out = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("html_to_text rescanned the tail for every `<`");
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn decodes_entities() {
        assert_eq!(
            html_to_text(
                "a &amp; b &lt;c&gt; &quot;d&quot; &#39;e&#39; &#x41;&nbsp;f",
                Syntax::Html
            ),
            "a & b <c> \"d\" 'e' A f"
        );
        // Unknown / malformed entities pass through literally.
        assert_eq!(
            html_to_text("R&D &unknown; &#zzz;", Syntax::Html),
            "R&D &unknown; &#zzz;"
        );
    }

    #[test]
    fn bare_amp_before_multibyte_char_does_not_panic() {
        // A bare '&' followed by ~10 ASCII then a multibyte char once put the
        // 12-byte cutoff mid-character and panicked on untrusted web content.
        assert_eq!(
            html_to_text("&aaaaaaaaaa中文", Syntax::Html),
            "&aaaaaaaaaa中文"
        );
        // The multibyte char landing exactly on the byte-12 boundary.
        assert_eq!(
            html_to_text("x &bbbbbbbbbb好 y", Syntax::Html),
            "x &bbbbbbbbbb好 y"
        );
        // A real entity right before multibyte text still decodes.
        assert_eq!(html_to_text("&amp;中文", Syntax::Html), "&中文");
    }

    #[test]
    fn block_tags_become_newlines_and_blanks_collapse() {
        let text = html_to_text(
            "<p>a</p><div><div><div>b</div></div></div><h2>c</h2>",
            Syntax::Html,
        );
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
        assert_eq!(html_to_text("plain no tags", Syntax::Html), "plain no tags");
        assert_eq!(
            html_to_text("broken <tag never closes", Syntax::Html),
            "broken"
        );
        assert_eq!(html_to_text("<script>never closed", Syntax::Html), "");
    }
}
