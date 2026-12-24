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

/// Whether a character is sentence punctuation that ends a mention. CJK prose
/// uses these without spaces, so `请看@a.rs。详见v1.2` names one file.
fn is_sentence_mark(character: char) -> bool {
    "。，、；：！？…～".contains(character)
}

/// Quotes whose opening and closing glyph is the same character. Only a quote
/// equal to the character before `@` closes the mention, so `O'Brien.md` keeps
/// its apostrophe.
fn is_quote(character: char) -> bool {
    matches!(character, '"' | '\'')
}

enum Delimiter {
    Open(char),
    Close,
}

/// Directional bracket or quote. Symmetric quotes are handled by [`is_quote`].
fn delimiter(character: char) -> Option<Delimiter> {
    match character {
        '(' => Some(Delimiter::Open(')')),
        ')' => Some(Delimiter::Close),
        '[' => Some(Delimiter::Open(']')),
        ']' => Some(Delimiter::Close),
        '{' => Some(Delimiter::Open('}')),
        '}' => Some(Delimiter::Close),
        '<' => Some(Delimiter::Open('>')),
        '>' => Some(Delimiter::Close),
        '（' => Some(Delimiter::Open('）')),
        '）' => Some(Delimiter::Close),
        '［' => Some(Delimiter::Open('］')),
        '］' => Some(Delimiter::Close),
        '｛' => Some(Delimiter::Open('｝')),
        '｝' => Some(Delimiter::Close),
        '“' => Some(Delimiter::Open('”')),
        '”' => Some(Delimiter::Close),
        '‘' => Some(Delimiter::Open('’')),
        '’' => Some(Delimiter::Close),
        '「' => Some(Delimiter::Open('」')),
        '」' => Some(Delimiter::Close),
        '『' => Some(Delimiter::Open('』')),
        '』' => Some(Delimiter::Close),
        '《' => Some(Delimiter::Open('》')),
        '》' => Some(Delimiter::Close),
        '〈' => Some(Delimiter::Open('〉')),
        '〉' => Some(Delimiter::Close),
        '【' => Some(Delimiter::Open('】')),
        '】' => Some(Delimiter::Close),
        '〔' => Some(Delimiter::Open('〕')),
        '〕' => Some(Delimiter::Close),
        _ => None,
    }
}

/// Path characters beyond delimiters and quotes: Unicode letters/digits (so
/// `@docs/设计.md` works) plus the punctuation paths actually carry. `~` and
/// `#` stay out: home expansion and line ranges are deferred.
fn is_path_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '.' | '_' | '-' | '/' | '\\' | '+' | '@')
}

/// The byte offset just past the mention path starting after the `@` at byte
/// `at`. Returns `at + 1` when nothing follows the `@` (or `at` is not `@`).
///
/// The end rule is shared by prompt injection and the TUI completion menu:
/// whitespace, CJK sentence marks, unmatched closing brackets, a quote equal to
/// the character before `@`, prose connectors after an ASCII word, a prose run
/// that leads into the next mention, and any character outside path syntax end
/// the mention. Balanced brackets and inner apostrophes stay in the path, so
/// `(@app/(auth)/login.tsx)` extracts `app/(auth)/login.tsx` and
/// `@docs/O'Brien.md` keeps its apostrophe.
pub fn mention_path_end(text: &str, at: usize) -> usize {
    if text.as_bytes().get(at) != Some(&b'@') {
        return at;
    }
    let opening = text[..at].chars().next_back();
    path_len(text, at + 1, opening, /*virtual_at*/ false)
}

/// Whether the cursor has moved past the end of the mention starting at `at`.
pub fn mention_closed(text: &str, at: usize, cursor: usize) -> bool {
    mention_path_end(text, at) < cursor
}

/// Whether `@path` extracts as exactly `path` when the `@` follows `opening`
/// (the character immediately before it). The TUI menu and the file search
/// drop entries this rejects, so accepting one can never send the model a
/// different file than the one the user picked — `'@docs/O'Brien.md` would
/// otherwise stop at the apostrophe and read `docs/O`.
pub fn path_is_mentionable(path: &str, opening: Option<char>) -> bool {
    !path.is_empty() && path_len(path, 0, opening, /*virtual_at*/ true) == path.len()
}

fn path_len(text: &str, start: usize, opening: Option<char>, virtual_at: bool) -> usize {
    let mut expected: Vec<char> = Vec::new();
    let mut index = start;
    let mut end = start;
    while index < text.len() {
        let character = text[index..]
            .chars()
            .next()
            .expect("index is a char boundary");
        let next = index + character.len_utf8();
        if character.is_whitespace() || is_sentence_mark(character) {
            break;
        }
        match delimiter(character) {
            Some(Delimiter::Open(counterpart)) => {
                expected.push(counterpart);
                end = next;
                index = next;
                continue;
            }
            Some(Delimiter::Close) => {
                if expected.last() == Some(&character) {
                    expected.pop();
                    end = next;
                    index = next;
                    continue;
                }
                break;
            }
            None => {}
        }
        if is_quote(character) {
            if opening == Some(character) {
                break;
            }
            end = next;
            index = next;
            continue;
        }
        if !character.is_ascii() && character.is_alphanumeric() {
            let mut run_end = next;
            for (offset, next_character) in text[next..].char_indices() {
                if !next_character.is_ascii() && next_character.is_alphanumeric() {
                    run_end = next + offset + next_character.len_utf8();
                } else {
                    break;
                }
            }
            let run = &text[index..run_end];
            let previous = text[..index].chars().next_back();
            let connector_after_ascii = previous
                .is_some_and(|character| character.is_ascii_alphanumeric())
                && (matches!(run, "和" | "与" | "與" | "及" | "或" | "と" | "や")
                    || run.ends_with('的'));
            // 中文正文紧跟路径并引出下一个提及（`@a.rs并参考@b.rs`、正文和
            // 第二个提及之间还隔着空格的写法）时，在正文前截断，避免把两个
            // 提及并成一个。
            let after_run = &text[run_end..];
            let follows_at = after_run.starts_with('@');
            let gap = after_run.len() - after_run.trim_start().len();
            let spaced_at = gap > 0
                && after_run[gap..].starts_with('@')
                && after_run[..gap].chars().all(char::is_whitespace);
            let leads_to_next_mention = if follows_at {
                starts_mention_prefix(&text[..run_end], virtual_at)
            } else {
                // 正文和下一个提及之间隔了空格时，只有紧跟在 ASCII 词后的中文段
                // 才是正文；`@docs/设计 @b.rs` 里的 `/` 路径仍保留。
                spaced_at && previous.is_some_and(|character| character.is_ascii_alphanumeric())
            };
            if connector_after_ascii || leads_to_next_mention {
                break;
            }
            end = run_end;
            index = run_end;
            continue;
        }
        // 路径开头的第二个 `@`（`@@src`）是转义/普通文本，不构成路径。
        if index == start && character == '@' {
            break;
        }
        if !is_path_char(character) {
            break;
        }
        if character == '@' && starts_mention_prefix(&text[..index], virtual_at) {
            break;
        }
        end = next;
        index = next;
    }
    end
}

/// Whether the byte at `index` starts a mention when the text before it is
/// `prefix`. `virtual_at` emulates the leading `@` of a standalone `@path`
/// token, so a file-search path and the text after completion take the same
/// branch without allocating the joined token.
fn starts_mention_prefix(prefix: &str, virtual_at: bool) -> bool {
    let Some(previous) = prefix.chars().next_back() else {
        return !virtual_at;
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
    let before_prose = prefix
        .trim_end_matches(|character: char| !character.is_ascii() && character.is_alphanumeric());
    let prose = &prefix[before_prose.len()..];
    // `.图标` / `.设计` 这类带点的扩展名里，CJK 段不是正文，后面的 @ 仍属于同一路径。
    if before_prose.ends_with('.') {
        return false;
    }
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
    if before_stem.is_empty() && virtual_at {
        return false;
    }
    !before_stem.ends_with(['/', '\\', '@'])
}

/// Whether the `@` at byte `index` in `text` starts a mention.
///
/// 文本开头、空白、ASCII 开括号或引号、非 ASCII 非字母数字字符都能分隔提及。
/// 紧邻 `@` 的非 ASCII 字母数字需要回看前缀，因为它也可能是文件名的一部分。
pub fn starts_mention(text: &str, index: usize) -> bool {
    if text.as_bytes().get(index) != Some(&b'@') {
        return false;
    }
    starts_mention_prefix(&text[..index], /*virtual_at*/ false)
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
