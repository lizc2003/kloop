//! Where an `@mention` starts, shared by prompt injection and the TUI
//! completion trigger.
//!
//! CJK prose separates words without spaces, so `请看@src/ma` must start a
//! mention after `看`. An email's `@` must not: `a@b.com` stays plain text.

/// An email local part may hold ASCII letters, digits, and these punctuation
/// characters. Excluding only this ASCII set leaves CJK, full-width punctuation,
/// brackets, and quotes as valid mention boundaries.
fn is_local_part_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '+')
}

/// Whether the `@` at byte `index` in `text` starts a mention.
///
/// `index` must be a char boundary holding `@`.
pub fn starts_mention(text: &str, index: usize) -> bool {
    match text[..index].chars().next_back() {
        None => true,
        Some(previous) => !is_local_part_char(previous),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_starts_at_text_start_or_after_non_local_chars() {
        assert!(starts_mention("@a", 0));
        assert!(starts_mention("请看@a", "请看".len()));
        assert!(starts_mention("（@a", "（".len()));
        assert!(starts_mention("「@a", "「".len()));
        assert!(starts_mention(" @a", 1));

        for local in ['a', 'Z', '0', '.', '_', '-', '+'] {
            let text = format!("{local}@a");
            assert!(!starts_mention(&text, 1), "{local:?} must block a mention");
        }
    }
}
