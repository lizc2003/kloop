//! Where an `@mention` starts, shared by prompt injection and the TUI
//! completion trigger.
//!
//! CJK prose separates words without spaces, so `请看@src/ma` must start a
//! mention after `看`. Code and URLs are dense in punctuation, so only prose
//! separators count: an email's `@` in `a@b.com`, a path component's `@` in
//! `packages/@scope/pkg`, and an escaped or shell `\@` / `$@` stay plain text.

/// ASCII characters that may directly precede a mention besides whitespace:
/// common opening brackets and quotes.
fn is_opening(character: char) -> bool {
    matches!(character, '(' | '[' | '{' | '<' | '"' | '\'')
}

/// Whether the `@` at byte `index` in `text` starts a mention.
///
/// A mention starts at the beginning of the text, after whitespace, after a
/// common ASCII opening bracket or quote, after non-ASCII punctuation, or after
/// a run of letters. Every other ASCII character rejects: `/`, `\`, `@`, `$`,
/// `:`, `=`, and the email local-part characters all keep `@` inside a word or
/// address.
///
/// A letter can end prose (`请看@a.rs和@b.rs`) but can also be the tail of a
/// path or an earlier mention's query. The whole alphanumeric run is skipped
/// backwards and the character before it is checked: `assets/logo图标@2x` and
/// `@logo图标@2x` are rejected, while `用Rust写@src` and `请看@a.rs和@b.rs`
/// are accepted. Stopping at the first non-alphanumeric keeps the scan bounded
/// by the gap since the previous `@` or separator.
pub fn starts_mention(text: &str, index: usize) -> bool {
    if text.as_bytes().get(index) != Some(&b'@') {
        return false;
    }
    let Some(previous) = text[..index].chars().next_back() else {
        return true;
    };
    if previous.is_whitespace() {
        return true;
    }
    if previous.is_ascii() {
        return is_opening(previous);
    }
    if !previous.is_alphanumeric() {
        return true;
    }
    let before_stem = text[..index]
        .chars()
        .rev()
        .find(|character| !character.is_alphanumeric());
    !matches!(before_stem, Some('/' | '\\' | '@'))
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
        assert!(starts_mention("、@a", "、".len()));
        assert!(starts_mention(" @a", 1));
        for opening in ['(', '[', '{', '<', '"', '\''] {
            let text = format!("{opening}@a");
            assert!(starts_mention(&text, 1), "{opening:?} must start a mention");
        }
    }

    #[test]
    fn mention_starts_after_mixed_prose_and_later_mentions() {
        for text in [
            "请看@a.rs和@b.rs",
            "对比@a.rs、@b.rs",
            "请看@a.rs，再看@b.rs",
            "（@a.rs）和（@b.rs）",
            "foo（@a.rs）",
            "用Rust写@src/main.rs",
            "检查TUI的@menu.rs",
            "1、@src/main.rs",
            "**请看@src/main.rs**",
            "[Image #1]请看@sr",
            "my中文@src",
        ] {
            assert!(starts_mention(text, text.rfind('@').unwrap()), "{text:?}");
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
        // A letter tail of a path or an earlier mention is not a boundary.
        for text in [
            "assets/图标@2x.png",
            "assets/logo图标@2x.png",
            "docs\\图标@2x",
            "@图标@2x",
            "@logo图标@2x",
            "请看@图标@2x",
        ] {
            assert!(!starts_mention(text, text.rfind('@').unwrap()), "{text:?}");
        }
    }

    #[test]
    fn invalid_positions_are_not_mentions() {
        assert!(!starts_mention("abc", 0));
        assert!(!starts_mention("", 0));
        assert!(!starts_mention("@a", 1));
        assert!(!starts_mention("@a", 5));
        // Index 1 is `界`'s first byte (a char boundary but not `@`); 2 and 3
        // are continuation bytes. The byte check rejects all of them before
        // slicing.
        assert!(!starts_mention("@界", 1));
        assert!(!starts_mention("@界", 2));
        assert!(!starts_mention("@界", 3));
    }
}
