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

/// Non-ASCII prose (CJK text, full-width punctuation, Chinese quotes) or one of
/// the ASCII opening characters. Used to reject an `@` embedded in a mixed token
/// such as `assets/图标@2x.png`.
fn is_prose_character(character: char) -> bool {
    !character.is_ascii() || is_opening(character)
}

/// Whether the `@` at byte `index` in `text` starts a mention.
///
/// A mention starts at the beginning of the text, after whitespace, after a
/// common ASCII opening bracket or quote, or after a non-ASCII prose character.
/// Every other ASCII character rejects: `/`, `\`, `@`, `$`, `:`, `=`, and the
/// email local-part characters all keep `@` inside a word or address.
///
/// A non-ASCII character only starts a mention when the rest of its token is
/// prose too. `请看@src` has no ASCII before the `@`, while `assets/图标@2x` and
/// `@图标@2x` contain ASCII path or trigger characters and keep the whole token
/// as one path.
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
    let token_start = text[..index]
        .char_indices()
        .rev()
        .find(|(_, character)| character.is_whitespace())
        .map(|(index, character)| index + character.len_utf8())
        .unwrap_or(0);
    text[token_start..index].chars().all(is_prose_character)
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
        assert!(starts_mention("“请看@a", "“请看".len()));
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
        // A CJK letter can end prose, but not when the token before `@` is a
        // mixed path or another mention's path.
        for text in [
            "assets/图标@2x",
            "@图标@2x",
            "my中文@src",
            "foo@bar请看@src",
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
