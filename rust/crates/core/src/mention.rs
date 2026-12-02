//! Where an `@mention` starts, shared by prompt injection and the TUI
//! completion trigger.
//!
//! CJK prose separates words without spaces, so `请看@src/ma` must start a
//! mention after `看`. Code and URLs are dense in punctuation, so only prose
//! separators count: an email's `@` in `a@b.com`, a path component's `@` in
//! `packages/@scope/pkg`, and an escaped or shell `\@` / `$@` stay plain text.

/// Whether the `@` at byte `index` in `text` starts a mention.
///
/// A mention starts at the beginning of the text, after whitespace, after a
/// common ASCII opening bracket or quote, or after any non-ASCII character
/// (CJK prose, full-width punctuation, Chinese quotes). Every other ASCII
/// character rejects: `/`, `\`, `@`, `$`, `:`, `=`, and the email local-part
/// characters all keep `@` inside a word or address.
pub fn starts_mention(text: &str, index: usize) -> bool {
    if text.as_bytes().get(index) != Some(&b'@') {
        return false;
    }
    match text[..index].chars().next_back() {
        None => true,
        Some(previous) => {
            previous.is_whitespace()
                || matches!(previous, '(' | '[' | '{' | '<' | '"' | '\'')
                || !previous.is_ascii()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_starts_after_prose_boundaries() {
        assert!(starts_mention("@a", 0));
        assert!(starts_mention("请看@a", "请看".len()));
        assert!(starts_mention("（@a", "（".len()));
        assert!(starts_mention("「@a", "「".len()));
        assert!(starts_mention(" @a", 1));
        for opening in ['(', '[', '{', '<', '"', '\''] {
            let text = format!("{opening}@a");
            assert!(starts_mention(&text, 1), "{opening:?} must start a mention");
        }
    }

    #[test]
    fn mention_does_not_start_inside_ascii_words_or_code() {
        for symbol in [
            'a', 'Z', '0', '.', '_', '-', '+', '/', '\\', '@', '$', ':', '=',
        ] {
            let text = format!("{symbol}@a");
            assert!(!starts_mention(&text, 1), "{symbol:?} must block a mention");
        }
    }

    #[test]
    fn invalid_positions_are_not_mentions() {
        assert!(!starts_mention("abc", 0));
        assert!(!starts_mention("", 0));
        assert!(!starts_mention("@a", 1));
        assert!(!starts_mention("@a", 5));
        // A byte inside a multi-byte character is not a char boundary, but the
        // leading byte check rejects it before slicing.
        assert!(!starts_mention("@界", 1));
    }
}
