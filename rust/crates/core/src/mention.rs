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
/// 文本开头、空白、ASCII 开括号或引号、非 ASCII 非字母数字字符都能分隔提及。
/// 紧邻 `@` 的非 ASCII 字母数字需要回看前缀，因为它也可能是文件名的一部分。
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
    let prefix = &text[..index];
    let before_prose = prefix
        .trim_end_matches(|character: char| !character.is_ascii() && character.is_alphanumeric());
    let prose = &prefix[before_prose.len()..];
    // ASCII 文件名或术语后紧跟连接词或「的」字短语时，下一次 @ 开始新的提及。
    if before_prose.ends_with(|character: char| character.is_ascii_alphanumeric())
        && (prose.ends_with('的')
            || matches!(prose, "和" | "与" | "與" | "及" | "或" | "と" | "や"))
    {
        return true;
    }
    // 连字符和下划线常出现在文件名中，回看时也要越过它们。扫描止于路径标记或分隔符。
    let before_stem = before_prose.trim_end_matches(|character: char| {
        character.is_alphanumeric() || matches!(character, '-' | '_' | '+')
    });
    !before_stem.ends_with(['/', '\\', '@'])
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
            "修改crates/tui里的@menu.rs",
            "支持macOS/Linux的@a.rs",
            "请看@Makefile和@b.rs",
            "请看@docs/README和@b.rs",
            "请对比@Makefile和@Dockerfile",
            "给foo@bar发的@a.rs",
            "@READMEと@LICENSE",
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
            "assets/logo-图标@2x.png",
            "assets/logo_图标@2x.png",
            "docs\\图标@2x",
            "@图标@2x",
            "@logo图标@2x",
            "@logo-图标@2x",
            "@图标和@2x",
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
