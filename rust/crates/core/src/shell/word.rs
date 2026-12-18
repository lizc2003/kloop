//! 从语法树保存词的组成。权限层消费求值结果，不再从去引号的字符串猜展开。

use std::path::Path;

use tree_sitter::Node;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quoting {
    Bare,
    Single,
    Double,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PartKind {
    Text(String),
    Home,
    Variable(String),
    Pattern(String),
    ScalarExpansion,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WordPart {
    pub(super) kind: PartKind,
    pub(super) quoting: Quoting,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShellWord {
    pub(super) parts: Vec<WordPart>,
}

/// 部分拼写中的 NUL 代表未知片段，永远不能成为真实路径或授权证据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WordEvaluation {
    Resolved(String),
    Partial(String),
    Unknown,
}

impl ShellWord {
    pub(super) fn from_node(node: Node<'_>, src: &str) -> Self {
        let mut word = Self::default();
        word.collect(node, src, Quoting::Bare, node.start_byte(), node.end_byte());
        word
    }

    pub fn unknown() -> Self {
        Self {
            parts: vec![WordPart {
                kind: PartKind::Unknown,
                quoting: Quoting::Bare,
            }],
        }
    }

    /// xargs 直接改写 exec 参数，不再经过 shell 展开；已知前后缀仍可区分选项与值。
    pub fn replaced(argument: &str, marker: &str) -> Self {
        if marker.is_empty() {
            return Self::unknown();
        }
        let mut word = Self::default();
        for (index, text) in argument.split(marker).enumerate() {
            if index > 0 {
                word.push(PartKind::Unknown, Quoting::Single);
            }
            word.push(PartKind::Text(text.into()), Quoting::Single);
        }
        word
    }

    /// 带引号的单值展开不会把 env 赋值拆成新选项或命令；多值展开不获此例外。
    pub fn fixed_assignment(&self) -> Option<String> {
        let WordEvaluation::Partial(value) = self.evaluate(None) else {
            return None;
        };
        (value
            .split_once('=')
            .is_some_and(|(name, _)| !name.is_empty() && !name.contains('\0'))
            && self.parts.iter().all(|part| match &part.kind {
                PartKind::Text(_) => true,
                PartKind::Variable(name) => part.quoting == Quoting::Double && name != "@",
                PartKind::ScalarExpansion => part.quoting == Quoting::Double,
                PartKind::Home | PartKind::Pattern(_) | PartKind::Unknown => false,
            }))
        .then_some(value)
    }

    /// 只细化风险事实；调用方须先证明循环值固定且正文不会改写变量。
    pub(super) fn bind_quoted_variable(&mut self, name: &str, value: &str) -> bool {
        let [part] = self.parts.as_mut_slice() else {
            return false;
        };
        if part.quoting == Quoting::Double
            && matches!(&part.kind, PartKind::Variable(variable) if variable == name)
        {
            part.kind = PartKind::Text(value.into());
            true
        } else {
            false
        }
    }

    /// 严格授权用的字面拼写：引号与转义已经解码，裸 `~` 保留为单个固定词。
    /// glob、变量、替换与 `~user` 都可能变成别的词形，裸 `=cmd` 是 zsh 的
    /// EQUALS 展开，一律拒绝。
    pub(crate) fn strict_literal(&self) -> Option<String> {
        let mut text = String::new();
        let mut at_start = true;
        for part in &self.parts {
            match &part.kind {
                PartKind::Text(value) => {
                    if at_start && !value.is_empty() {
                        if part.quoting == Quoting::Bare && value.starts_with('=') {
                            return None;
                        }
                        at_start = false;
                    }
                    text.push_str(value);
                }
                PartKind::Home => {
                    at_start = false;
                    text.push('~');
                }
                PartKind::Pattern(_)
                | PartKind::Variable(_)
                | PartKind::ScalarExpansion
                | PartKind::Unknown => return None,
            }
        }
        (!self.parts.is_empty()).then_some(text)
    }

    /// 词首是否有未引用的 `=`（zsh 的 EQUALS 展开）；只看第一个非空片段。
    pub(crate) fn starts_with_bare_equals(&self) -> bool {
        for part in &self.parts {
            match &part.kind {
                PartKind::Text(value) if value.is_empty() => {}
                PartKind::Text(value) | PartKind::Pattern(value) => {
                    return part.quoting == Quoting::Bare && value.starts_with('=');
                }
                _ => return false,
            }
        }
        false
    }

    pub(crate) fn may_expand_equals_path(&self, spelling: &str) -> bool {
        spelling.starts_with('=') && spelling.len() > 1 && self.starts_with_bare_equals()
    }

    /// zsh EQUALS 展开后的词（去掉一层开头的裸 `=`）；转义/引用开头的 `=` 和
    /// `==cmd` 不展开。
    pub(crate) fn bare_equals_expansion(&self) -> Option<String> {
        if !self.starts_with_bare_equals() {
            return None;
        }
        let WordEvaluation::Resolved(text) = self.evaluate(None) else {
            return None;
        };
        let rest = text.strip_prefix('=')?;
        (!rest.is_empty() && !rest.starts_with('=')).then(|| rest.to_string())
    }

    pub fn evaluate(&self, home: Option<&Path>) -> WordEvaluation {
        let mut text = String::new();
        let mut partial = false;
        let mut evidence = false;
        for part in &self.parts {
            match &part.kind {
                PartKind::Text(value) => {
                    evidence |= !value.is_empty();
                    text.push_str(value);
                }
                PartKind::Pattern(value) => {
                    partial = true;
                    evidence |= !value.is_empty();
                    text.push_str(value);
                }
                PartKind::Home | PartKind::Variable(_) => {
                    let value = match &part.kind {
                        PartKind::Home => home.and_then(Path::to_str),
                        PartKind::Variable(name) if name == "HOME" => home.and_then(Path::to_str),
                        _ => None,
                    };
                    if let Some(value) = value {
                        // 展开是字符串拼接；`$HOME.bak` 并不是 home 下的 `.bak`。
                        text.push_str(value);
                        evidence = true;
                        // 未引用变量还会分词/glob；不能把多参数当成单一路径。
                        partial |= part.quoting == Quoting::Bare
                            && matches!(part.kind, PartKind::Variable(_))
                            && (value.is_empty()
                                || value.contains([' ', '\t', '\n', '*', '?', '[']));
                    } else {
                        text.push('\0');
                        partial = true;
                    }
                }
                PartKind::ScalarExpansion | PartKind::Unknown => {
                    text.push('\0');
                    partial = true;
                }
            }
        }
        if !partial {
            WordEvaluation::Resolved(text)
        } else if evidence {
            WordEvaluation::Partial(text)
        } else {
            WordEvaluation::Unknown
        }
    }

    pub(super) fn append(&mut self, mut suffix: Self) {
        if self.parts.len() == 1 && self.parts[0].kind == PartKind::Home {
            let slash = suffix.parts.first().is_some_and(|part| {
                part.quoting == Quoting::Bare
                    && matches!(&part.kind, PartKind::Text(text) if text.starts_with('/'))
            });
            if !slash {
                self.parts[0].kind = if suffix
                    .parts
                    .first()
                    .is_some_and(|part| part.quoting != Quoting::Bare)
                {
                    PartKind::Text("~".into())
                } else {
                    PartKind::Unknown
                };
            }
        }
        // 换行续接后的片段不是词首，`a\<newline>~/b` 中的 ~ 不展开。
        for part in &mut suffix.parts {
            if part.kind == PartKind::Home {
                part.kind = PartKind::Text("~".into());
            }
        }
        self.parts.extend(suffix.parts);
    }

    fn push(&mut self, kind: PartKind, quoting: Quoting) {
        if matches!(&kind, PartKind::Text(text) if text.is_empty()) {
            return;
        }
        self.parts.push(WordPart { kind, quoting });
    }

    fn collect(&mut self, node: Node<'_>, src: &str, quoting: Quoting, start: usize, end: usize) {
        let raw = node.utf8_text(src.as_bytes()).unwrap_or_default();
        match node.kind() {
            "concatenation" => {
                let mut offset = node.start_byte();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.text(&src[offset..child.start_byte()], quoting);
                    self.collect(child, src, quoting, start, end);
                    offset = child.end_byte();
                }
                self.text(&src[offset..node.end_byte()], quoting);
            }
            "string" => {
                if raw == "\"\"" {
                    self.parts.push(WordPart {
                        kind: PartKind::Text(String::new()),
                        quoting: Quoting::Double,
                    });
                    return;
                }
                let mut offset = node.start_byte() + 1;
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.text(&src[offset..child.start_byte()], Quoting::Double);
                    self.collect(child, src, Quoting::Double, start, end);
                    offset = child.end_byte();
                }
                self.text(&src[offset..node.end_byte() - 1], Quoting::Double);
            }
            "raw_string" => self.parts.push(WordPart {
                kind: PartKind::Text(raw[1..raw.len() - 1].into()),
                quoting: Quoting::Single,
            }),
            "simple_expansion" | "expansion" => {
                if matches!(raw, "$*" | "${*}") {
                    self.push(PartKind::ScalarExpansion, quoting);
                    return;
                }
                let mut cursor = node.walk();
                let children: Vec<_> = node.named_children(&mut cursor).collect();
                let name = children
                    .first()
                    .filter(|child| child.kind() == "variable_name")
                    .and_then(|child| child.utf8_text(src.as_bytes()).ok());
                if let Some(name) = name.filter(|name| {
                    children.len() == 1
                        && (raw == format!("${name}") || raw == format!("${{{name}}}"))
                }) {
                    self.push(PartKind::Variable(name.into()), quoting);
                } else {
                    self.push(PartKind::Unknown, quoting);
                }
            }
            "word" | "number" | "string_content" if node.named_child_count() == 0 => {
                if quoting == Quoting::Bare
                    && node.start_byte() == start
                    && raw.starts_with('~')
                    && (node.end_byte() == end || raw.contains('/'))
                    && !raw.split('/').next().unwrap_or_default().contains('\\')
                {
                    let prefix_end = raw.find('/').unwrap_or(raw.len());
                    self.push(
                        if &raw[..prefix_end] == "~" {
                            PartKind::Home
                        } else {
                            PartKind::Unknown
                        },
                        quoting,
                    );
                    self.text(&raw[prefix_end..], quoting);
                } else {
                    self.text(raw, quoting);
                }
            }
            "command_substitution" | "arithmetic_expansion" => {
                self.push(PartKind::ScalarExpansion, quoting);
            }
            _ => self.push(PartKind::Unknown, quoting),
        }
    }

    fn text(&mut self, raw: &str, quoting: Quoting) {
        let mut chars = raw.chars();
        let mut text = String::new();
        let mut pattern = false;
        while let Some(ch) = chars.next() {
            if ch == '\\' && quoting != Quoting::Single {
                if let Some(escaped) = chars.next() {
                    if escaped == '\n' {
                        continue;
                    }
                    if quoting == Quoting::Double && !matches!(escaped, '"' | '\\' | '$' | '`') {
                        text.push('\\');
                    }
                    if quoting == Quoting::Bare && escaped == '=' && text.is_empty() && !pattern {
                        // 转义后的 `=` 不是 zsh EQUALS 展开，单独记成已引用片段。
                        self.push(PartKind::Text("=".into()), Quoting::Single);
                        continue;
                    }
                    text.push(escaped);
                } else {
                    self.push(PartKind::Unknown, quoting);
                }
            } else {
                pattern |= quoting == Quoting::Bare && matches!(ch, '*' | '?' | '[' | '{');
                text.push(ch);
            }
        }
        self.push(
            if pattern {
                PartKind::Pattern(text)
            } else {
                PartKind::Text(text)
            },
            quoting,
        );
    }
}

/// 解码双引号内一段纯文本（含转义），不做任何展开。
pub(super) fn decode_double_quoted(raw: &str) -> Option<String> {
    let mut word = ShellWord::default();
    word.text(raw, Quoting::Double);
    match word.parts.as_slice() {
        [] => Some(String::new()),
        [
            WordPart {
                kind: PartKind::Text(text),
                ..
            },
        ] => Some(text.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::analyze_bash_facts;

    fn word(src: &str) -> ShellWord {
        let facts = analyze_bash_facts(&format!("printf %s {src}"));
        assert!(facts.reliable, "{src}: {facts:#?}");
        facts
            .commands
            .iter()
            .find(|command| command.range.start == 0)
            .unwrap()
            .words[2]
            .syntax
            .clone()
    }

    /// 与真实 shell 的参数字节对照，覆盖等价拼写及必须保持不等价的反例。
    #[cfg(unix)]
    #[test]
    fn resolved_words_agree_with_bash() {
        let home = Path::new("/tmp/kloop-word-home");
        for src in [
            "~",
            "~/notes.txt",
            "~/'notes.txt'",
            "~/\"notes.txt\"",
            "$HOME/notes.txt",
            "${HOME}/notes.txt",
            "\"$HOME/notes.txt\"",
            "\"${HOME}/notes.txt\"",
            "\"\"$HOME/notes.txt",
            "''${HOME}/notes.txt",
            "$HOME/'notes.txt'",
            "\"$HOME\"/'notes.txt'",
            "\"\"\"$HOME\"/notes.txt",
            "\"$HOME.notes.txt\"",
            "${HOME}.notes.txt",
            "\"$HOME/O'Brien.txt\"",
            "\"$HOME\"/'a b.txt'",
            "\"~/.bashrc\"",
            "'~/.bashrc'",
            "''~/notes.txt",
            "\\~/notes.txt",
            "'${HOME}/notes.txt'",
            "\"\\$HOME/notes.txt\"",
            "a\\ b.txt",
            "\"a\\q.txt\"",
            "'a\\b.txt'",
            "\"a\\\"b.txt\"",
            "\"a\\\\b.txt\"",
            "a\\\nb.txt",
            "\"a\\\nb.txt\"",
            "'中文.txt'",
            "'*.txt'",
            "\\*.txt",
            "\"\"",
            "''",
            "123",
            "\"a'b\"",
            "~\"/notes.txt\"",
            "~''/notes.txt",
            "~\\/notes.txt",
            "a\\\n~/notes.txt",
            "~\\\n/notes.txt",
            "~\\\n\"/notes.txt\"",
        ] {
            let actual = std::process::Command::new("/bin/bash")
                .args([
                    "--noprofile",
                    "--norc",
                    "-c",
                    &format!("printf '%s\\0' {src}"),
                ])
                .env_clear()
                .env("HOME", home)
                .output()
                .unwrap();
            assert!(actual.status.success(), "{src}: {actual:?}");
            let WordEvaluation::Resolved(expected) = word(src).evaluate(Some(home)) else {
                panic!("expected resolved word: {src}: {:?}", word(src));
            };
            let mut expected = expected.into_bytes();
            expected.push(0);
            assert_eq!(actual.stdout, expected, "{src}");
        }
    }

    #[test]
    fn variable_boundaries_and_unknown_parts_stay_explicit() {
        let home = Some(Path::new("/tmp/home"));
        assert_eq!(
            word("\"$HOMEBREW_PREFIX/notes\"").evaluate(home),
            WordEvaluation::Partial("\0/notes".into())
        );
        assert_eq!(
            word("\"$HOME_SUFFIX\"").evaluate(home),
            WordEvaluation::Unknown
        );
        assert_eq!(
            word("${HOME:-/tmp}/notes").evaluate(home),
            WordEvaluation::Partial("\0/notes".into())
        );
        assert_eq!(
            word("\"$(printf x)/.bashrc\"").evaluate(home),
            WordEvaluation::Partial("\0/.bashrc".into())
        );
        assert_eq!(
            word(".en?").evaluate(home),
            WordEvaluation::Partial(".en?".into())
        );
        assert_eq!(
            word(".env{a,b}").evaluate(home),
            WordEvaluation::Partial(".env{a,b}".into())
        );
        assert_eq!(
            word("$HOME/.bashrc").evaluate(None),
            WordEvaluation::Partial("\0/.bashrc".into())
        );
        assert_eq!(
            word("$HOME/notes").evaluate(Some(Path::new("/tmp/a b"))),
            WordEvaluation::Partial("/tmp/a b/notes".into())
        );
        assert_eq!(
            word("\"$HOME/notes\"").evaluate(Some(Path::new("/tmp/a b"))),
            WordEvaluation::Resolved("/tmp/a b/notes".into())
        );
        assert_eq!(
            word("~other/notes").evaluate(home),
            WordEvaluation::Partial("\0/notes".into())
        );
    }

    #[test]
    fn quotation_belongs_to_each_part() {
        assert_eq!(
            word("$HOME/'.bashrc'"),
            ShellWord {
                parts: vec![
                    WordPart {
                        kind: PartKind::Variable("HOME".into()),
                        quoting: Quoting::Bare
                    },
                    WordPart {
                        kind: PartKind::Text("/".into()),
                        quoting: Quoting::Bare
                    },
                    WordPart {
                        kind: PartKind::Text(".bashrc".into()),
                        quoting: Quoting::Single
                    },
                ]
            }
        );
        assert_eq!(
            word("\"$HOME/O'Brien.txt\""),
            ShellWord {
                parts: vec![
                    WordPart {
                        kind: PartKind::Variable("HOME".into()),
                        quoting: Quoting::Double
                    },
                    WordPart {
                        kind: PartKind::Text("/O'Brien.txt".into()),
                        quoting: Quoting::Double
                    },
                ]
            }
        );
    }
}
