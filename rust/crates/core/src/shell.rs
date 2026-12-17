//! shell — bash command analysis on a real parse tree (tree-sitter-bash),
//! ported from codex's `codex-shell-command` crate (Apache-2.0).
//!
//! 一棵树同时提供严格授权分析与局部风险证据。并发、只读、前缀与路径授权只消费
//! 完整分析；deny、敏感读取和危险判定还消费保留参数位置的局部事实。
//! The core rule is a *whitelist walk*: a script is only
//! [`BashAnalysis::Commands`] when every node in its parse tree is a plain
//! word-only command joined by `&&`/`||`/`;`/`|`/newline. Anything else —
//! subshells, command/process substitution, general expansions, variable assignments,
//! control flow, and input or dynamic output redirects — makes the
//! whole script [`BashAnalysis::Opaque`]: no classifier can vouch for what it
//! runs；manual 下不能靠内容分类自动放行，沙箱、bypass 与逐字会话批准另行决定。
//! Stream-only redirects (`2>&1`,
//! `>/dev/null`) are the exception: they add nothing the argv does not
//! already say ([`redirect_write`]). 固定文件输出进入 `WithWrites`，
//! 同时保留 argv 与目标；只有 echo 参数的退出码展开例外地按纯数据分析。

mod facts;
mod word;
pub(crate) use facts::analyze as analyze_bash_facts;
pub(crate) use facts::{BashFacts, CommandFact, Context, Direction, WordValue};
#[cfg(test)]
pub(crate) use facts::{analyses as bash_analyses, reset_analyses as reset_bash_analyses};
pub(crate) use word::{ShellWord, WordEvaluation};

use tree_sitter::Node;
use tree_sitter::Parser;
use tree_sitter::Tree;
use tree_sitter_bash::LANGUAGE as BASH;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BashAnalysis {
    /// Every command in the script, as plain argv words, in source order.
    Commands(Vec<Vec<String>>),
    /// 固定输出重定向显式保留；它始终有写入效果，不能按 argv 当作只读。
    WithWrites {
        commands: Vec<Vec<String>>,
        paths: Vec<String>,
    },
    /// The script contains constructs the word-only parser cannot vouch for.
    Opaque,
}

impl BashAnalysis {
    pub fn commands(&self) -> Option<&[Vec<String>]> {
        match self {
            Self::Commands(commands) | Self::WithWrites { commands, .. } => Some(commands),
            Self::Opaque => None,
        }
    }

    pub fn writes(&self) -> &[String] {
        match self {
            Self::WithWrites { paths, .. } => paths,
            Self::Commands(_) | Self::Opaque => &[],
        }
    }

    pub fn is_readonly(&self) -> bool {
        matches!(self, Self::Commands(commands)
            if !commands.is_empty() && commands.iter().all(|argv| argv_is_readonly(argv)))
    }
}

/// How deep `bash -c "…"` nesting is unwrapped before giving up.
const MAX_UNWRAP_DEPTH: u8 = 2;

pub fn analyze_bash(script: &str) -> BashAnalysis {
    analyze_bash_facts(script).analysis
}

fn strict_analysis(
    commands: Vec<Vec<String>>,
    mut paths: Vec<String>,
    depth: u8,
    nested: &[(Vec<String>, BashAnalysis)],
) -> BashAnalysis {
    // 只用同一轮解析已采集的嵌套结论；未知 shell 选项或正文保持 opaque，
    // 不能退回 wrapper argv 后反而命中更宽的 allow。
    let mut flattened = Vec::with_capacity(commands.len());
    for argv in commands {
        let wrapped = extract_wrapped_script(&argv);
        if argv
            .first()
            .is_some_and(|name| matches!(executable_name(name), "bash" | "sh" | "zsh"))
            && argv.get(1).is_some_and(|arg| arg.starts_with('-'))
            && wrapped.is_none()
        {
            return BashAnalysis::Opaque;
        }
        match wrapped {
            Some(_) if depth < MAX_UNWRAP_DEPTH => match nested
                .iter()
                .find(|(outer, _)| outer == &argv)
                .map(|(_, analysis)| analysis.clone())
                .unwrap_or(BashAnalysis::Opaque)
            {
                BashAnalysis::Commands(inner_cmds) => flattened.extend(inner_cmds),
                BashAnalysis::WithWrites {
                    commands,
                    paths: inner_paths,
                } => {
                    flattened.extend(commands);
                    paths.extend(inner_paths);
                }
                BashAnalysis::Opaque => return BashAnalysis::Opaque,
            },
            // A `bash -c` wrapper past the unwrap limit must NOT be kept as a
            // trusted plain command：其正文未经分析，危险命令与 deny 前缀都看不到它。
            // Opaque 让 manual 不会靠内容分类自动放行；沙箱与 bypass 的决定另行保留。
            Some(_) => return BashAnalysis::Opaque,
            None => flattened.push(argv),
        }
    }
    if paths.is_empty() {
        BashAnalysis::Commands(flattened)
    } else if flattened.is_empty()
        || (flattened.len() != 1 && paths.iter().any(|path| !path.starts_with('/')))
    {
        // 多命令中 cwd 可能已经变化；不把相对目标错误地锚定到工具初始 cwd。
        BashAnalysis::Opaque
    } else {
        BashAnalysis::WithWrites {
            commands: flattened,
            paths,
        }
    }
}

fn extract_wrapped_script(argv: &[String]) -> Option<&str> {
    let [shell, flag, script] = argv else {
        return None;
    };
    let shell_name = executable_name(shell);
    if matches!(shell_name, "bash" | "sh" | "zsh") && matches!(flag.as_str(), "-c" | "-lc") {
        Some(script)
    } else {
        None
    }
}

fn parse_bash(script: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parser
        .set_language(&BASH.into())
        .expect("bash grammar always loads");
    parser.parse(script, None)
}

/// The whitelist walk (codex `try_parse_word_only_commands_sequence`): any
/// named node outside ALLOWED_KINDS, or any operator token outside
/// `&& || ; |` (plus quotes/whitespace), rejects the whole script.
fn word_only_commands_sequence(tree: &Tree, src: &str) -> Option<(Vec<Vec<String>>, Vec<String>)> {
    if tree.root_node().has_error() {
        return None;
    }
    const ALLOWED_KINDS: &[&str] = &[
        "program",
        "list",
        "pipeline",
        "command",
        "command_name",
        "word",
        "string",
        "string_content",
        "raw_string",
        "number",
        "concatenation",
        "comment",
        // 重定向独立解析并保留固定输出目标；heredoc/herestring 不在白名单。
        "redirected_statement",
    ];
    const ALLOWED_PUNCT_TOKENS: &[&str] = &["&&", "||", ";", "|", "\"", "'"];

    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut stack = vec![root];
    let mut command_nodes = Vec::new();
    let mut redirect_nodes = Vec::new();
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if node.is_named() {
            // A redirect is judged whole and never descended into: its operator
            // tokens (`>`, `>&`, …) are not punctuation the rest of the walk
            // should learn to accept, and its destination is not an argument.
            if kind == "file_redirect" {
                redirect_nodes.push(node);
                continue;
            }
            if echo_status_expansion(node, src) {
                continue;
            }
            if !ALLOWED_KINDS.contains(&kind) {
                return None;
            }
            if kind == "command" {
                command_nodes.push(node);
            }
        } else {
            // One rule covers the operators too: a token containing `&;|` is never
            // whitespace, so anything not on the punctuation allowlist rejects here.
            if !(ALLOWED_PUNCT_TOKENS.contains(&kind) || kind.trim().is_empty()) {
                return None;
            }
        }
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }

    // The stack walk is LIFO; restore source order.
    command_nodes.sort_by_key(Node::start_byte);

    let mut commands = Vec::with_capacity(command_nodes.len());
    for node in command_nodes {
        commands.push(plain_command_argv(node, src)?);
    }
    redirect_nodes.sort_by_key(Node::start_byte);
    let mut paths = Vec::new();
    for node in redirect_nodes {
        paths.extend(output_redirect_paths(node, src)?);
    }
    Some((commands, paths))
}

/// What one redirect does to the filesystem. The strict word-only walk
/// ([`output_redirect_paths`]) and the permission facts (`facts::RedirectFact`)
/// both classify through [`redirect_write`], so "does this redirect write?"
/// has one definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedirectWrite<'a> {
    /// Nothing is written: a fixed descriptor duplication (`2>&1`) or a
    /// discard to `/dev/null` in any quoting (`>/dev/null`, `>|/dev/null`).
    None,
    /// A fixed output path is written.
    Path(&'a str),
    /// An output write whose operator or target cannot be pinned down, or a
    /// descriptor close (`3>&-`) the strict walk keeps opaque.
    Unknown,
}

impl RedirectWrite<'_> {
    pub(crate) fn opens_for_write(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// One redirect's write effect, from its operator and resolved target.
/// `target` is `None` when the destination is not a fixed word (a variable, a
/// glob, or no destination at all).
pub(crate) fn redirect_write<'a>(operator: &str, target: Option<&'a str>) -> RedirectWrite<'a> {
    const OUTPUT_OPS: &[&str] = &[">", ">>", ">|", "&>", "&>>"];
    match (operator, target) {
        (op, Some(target)) if OUTPUT_OPS.contains(&op) => fixed_output_write(target),
        // `>&word` writes a file unless word is a descriptor number or `-`
        // (close). `<&` only accepts a descriptor.
        (">&", Some(target)) => {
            if !target.is_empty() && target.bytes().all(|b| b.is_ascii_digit()) {
                RedirectWrite::None
            } else if target == "-" {
                RedirectWrite::Unknown
            } else {
                fixed_output_write(target)
            }
        }
        ("<&", Some(target)) => {
            if !target.is_empty() && target.bytes().all(|b| b.is_ascii_digit()) {
                RedirectWrite::None
            } else {
                RedirectWrite::Unknown
            }
        }
        _ => RedirectWrite::Unknown,
    }
}

fn fixed_output_write(target: &str) -> RedirectWrite<'_> {
    if target == "/dev/null" {
        RedirectWrite::None
    } else if !target.is_empty() && !target.contains(['\\', '\n', '\r']) {
        RedirectWrite::Path(target)
    } else {
        RedirectWrite::Unknown
    }
}

/// 只认固定文件输出与纯流操作（`2>&1`、`>/dev/null`）；输入重定向、动态目标和
/// 尾随关闭符（`3>&-`）保持 opaque。`foo > 1` 与 `2>&1` 的目标节点同为 number，
/// 必须同时看操作符，不能只看树形。
fn output_redirect_paths(node: Node, src: &str) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let mut pending_op = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.is_named() {
            if pending_op.replace(child.kind()).is_some() {
                return None;
            }
        } else if child.kind() == "file_descriptor" {
            if pending_op.is_some() {
                return None;
            }
        } else {
            let op = pending_op.take()?;
            let target = fixed_output_target(child, src)?;
            match redirect_write(op, Some(&target)) {
                RedirectWrite::None => continue,
                RedirectWrite::Path(path) => paths.push(path.to_string()),
                RedirectWrite::Unknown => return None,
            }
        }
    }
    pending_op.is_none().then_some(paths)
}

fn fixed_output_target(node: Node, src: &str) -> Option<String> {
    match node.kind() {
        "word" | "number" => {
            let raw = node.utf8_text(src.as_bytes()).ok()?;
            (!raw.starts_with('=')
                && !raw.contains(['*', '?', '[', ']', '{', '}', '~', '$', '`', '\\']))
            .then(|| raw.to_string())
        }
        "string" | "raw_string" => plain_word(node, src, /*status_allowed*/ false),
        "concatenation" => {
            let mut target = String::new();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                target.push_str(&fixed_output_target(child, src)?);
            }
            Some(target)
        }
        _ => None,
    }
}

/// $? 只在 echo 的参数中降为稳定占位符；命令名和重定向目标不参与此例外。
fn echo_status_expansion(node: Node, src: &str) -> bool {
    if !matches!(node.kind(), "simple_expansion" | "expansion")
        || !matches!(node.utf8_text(src.as_bytes()), Ok("$?" | "${?}"))
    {
        return false;
    }
    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        match parent.kind() {
            "file_redirect" | "command_name" => return false,
            "command" => {
                return parent
                    .child_by_field_name("name")
                    .is_some_and(|name| name.utf8_text(src.as_bytes()) == Ok("echo"));
            }
            _ => ancestor = parent.parent(),
        }
    }
    false
}

fn plain_command_argv(cmd: Node, src: &str) -> Option<Vec<String>> {
    let status_allowed = cmd
        .child_by_field_name("name")
        .is_some_and(|name| name.utf8_text(src.as_bytes()) == Ok("echo"));
    let mut words = Vec::new();
    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        match child.kind() {
            "command_name" => {
                let word = child.named_child(0)?;
                if word.kind() != "word" {
                    return None;
                }
                words.push(plain_word(word, src, /*status_allowed*/ false)?);
            }
            "comment" => {}
            _ => words.push(plain_word(child, src, status_allowed)?),
        }
    }
    (!words.is_empty()).then_some(words)
}

/// 严格授权的词值：按词求值解码引号与转义，只接受固定字面与裸 `~`；
/// `$?` 仅在 echo 参数中降为稳定占位符。
fn plain_word(node: Node, src: &str, status_allowed: bool) -> Option<String> {
    if status_allowed && echo_status_expansion(node, src) {
        return Some("0".to_string());
    }
    match node.kind() {
        "string" => {
            let mut value = String::new();
            let mut start = node.start_byte() + 1;
            let mut cursor = node.walk();
            for part in node.named_children(&mut cursor) {
                if part.kind() == "string_content" {
                    continue;
                }
                if !status_allowed || !echo_status_expansion(part, src) {
                    return None;
                }
                value.push_str(&word::decode_double_quoted(&src[start..part.start_byte()])?);
                value.push('0');
                start = part.end_byte();
            }
            value.push_str(&word::decode_double_quoted(
                &src[start..node.end_byte() - 1],
            )?);
            Some(value)
        }
        "concatenation" => {
            let mut value = String::new();
            let mut cursor = node.walk();
            for part in node.named_children(&mut cursor) {
                value.push_str(&plain_word(part, src, status_allowed)?);
            }
            (!value.is_empty()).then_some(value)
        }
        _ => ShellWord::from_node(node, src).strict_literal(),
    }
}

pub(crate) fn executable_name(raw: &str) -> &str {
    raw.rsplit('/').next().unwrap_or(raw)
}

/// Commands that are read-only whatever arguments follow them. A
/// `sandbox_escalate(<prefix> *)` rule headed by one can never match: escalation
/// keys skip read-only segments (plan 283 stage 1).
pub(crate) fn readonly_whatever_the_arguments(name: &str) -> bool {
    matches!(
        executable_name(name),
        "cat"
            | "cd"
            | "cut"
            | "du"
            | "echo"
            | "expr"
            | "false"
            | "head"
            | "id"
            | "ls"
            | "nl"
            | "paste"
            | "pwd"
            | "rev"
            | "seq"
            | "stat"
            | "tail"
            | "tr"
            | "true"
            | "uname"
            | "wc"
            | "which"
            | "whoami"
    )
}

/// Read-only classifier over one parsed argv (codex
/// `is_safe_to_call_with_exec`): a safelisted NAME is necessary but not
/// sufficient — tools whose options can execute or write are vetted
/// per-option.
pub fn argv_is_readonly(argv: &[String]) -> bool {
    let Some(cmd0) = argv.first() else {
        return false;
    };
    let rest = &argv[1..];
    match executable_name(cmd0) {
        name if readonly_whatever_the_arguments(name) => true,

        "base64" => !rest
            .iter()
            .any(|a| a.starts_with("-o") || a == "--output" || a.starts_with("--output=")),

        // `file -C -m x` compiles a magic file and writes `x.mgc` in cwd.
        // getopt_long accepts unambiguous abbreviations such as `--compil`.
        "file" => !rest.iter().any(|a| {
            let long = a
                .strip_prefix("--")
                .map(|long| long.split_once('=').map_or(long, |(name, _)| name));
            matches!(long, Some(name) if name.len() >= 2 && "compile".starts_with(name))
                || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('C'))
        }),

        // `uniq IN OUT` writes OUT; only a single operand (or stdin) is read-only.
        "uniq" => uniq_operand_count(rest).is_some_and(|operands| operands <= 1),

        // Options that execute commands or write files.
        "find" => !rest.iter().any(|a| {
            matches!(
                a.as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete" | "-fls"
            ) || a.starts_with("-fprint")
        }),

        // --pre / --hostname-bin run arbitrary commands; -z shells out to
        // decompressors.
        "rg" | "grep" => !rest.iter().any(|a| {
            a == "--pre"
                || a.starts_with("--pre=")
                || a.starts_with("--hostname-bin")
                || matches!(a.as_str(), "-z" | "--search-zip")
        }),

        // -o writes the listing; -R re-runs tree with -H and writes
        // 00Tree.html at each depth boundary. Both may sit inside a short
        // cluster (`-ao`, `-aR`), but operands are skipped: `-I -old*` is a
        // pattern, not an output file.
        "tree" => !tree_writes(argv),

        "git" => git_is_readonly(argv),

        // Only the `sed -n {N|M,N}p FILE` query form; GNU sed reorders options,
        // so a 4th token starting with `-` would supply the script instead.
        "sed" => {
            argv.len() <= 4
                && rest.first().map(String::as_str) == Some("-n")
                && is_valid_sed_n_arg(rest.get(1).map(String::as_str))
                && rest.get(2).is_none_or(|arg| !arg.starts_with('-'))
        }

        _ => false,
    }
}

/// `uniq [OPTION]... [INPUT [OUTPUT]]`: counts operands after its own options.
fn uniq_operand_count(args: &[String]) -> Option<usize> {
    let mut operands = 0usize;
    let mut index = 0;
    let mut options_done = false;
    while let Some(raw) = args.get(index) {
        let arg = raw.as_str();
        if options_done || !arg.starts_with('-') || arg == "-" {
            operands += 1;
            index += 1;
            continue;
        }
        if operands > 0 {
            // POSIXLY_CORRECT 下第一个操作数之后的 `-x` 也是文件名。
            operands += 1;
            index += 1;
            continue;
        }
        if arg == "--" {
            options_done = true;
            index += 1;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            const LONG_OPTIONS: &[(&str, bool)] = &[
                ("skip-fields", true),
                ("skip-chars", true),
                ("check-chars", true),
                ("count", false),
                ("repeated", false),
                ("all-repeated", false),
                ("unique", false),
                ("ignore-case", false),
                ("zero-terminated", false),
                ("group", false),
                ("help", false),
                ("version", false),
            ];
            let takes_value = unambiguous_long_option(name, LONG_OPTIONS)?;
            if takes_value && attached.is_none() {
                args.get(index + 1)?;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        let body = &arg[1..];
        let mut cursor = 0;
        let mut consumes_next = false;
        while cursor < body.len() {
            let ch = body[cursor..].chars().next()?;
            let next = cursor + ch.len_utf8();
            match ch {
                'f' | 's' | 'w' => {
                    if next == body.len() {
                        args.get(index + 1)?;
                        consumes_next = true;
                    }
                    break;
                }
                'c' | 'd' | 'D' | 'u' | 'i' | 'z' | '0'..='9' => cursor = next,
                _ => return None,
            }
        }
        index += if consumes_next { 2 } else { 1 };
    }
    Some(operands)
}

/// getopt_long 的无歧义前缀缩写（`--skip-f` → `--skip-fields`）。
pub(crate) fn unambiguous_long_option<T: Copy>(name: &str, options: &[(&str, T)]) -> Option<T> {
    if let Some((_, value)) = options.iter().find(|(full, _)| *full == name) {
        return Some(*value);
    }
    let mut matches = options.iter().filter(|(full, _)| full.starts_with(name));
    let (_, value) = matches.next()?;
    matches.next().is_none().then_some(*value)
}

/// How one `tree` option is spelled. The read-only classifier and the
/// path-role table (`permissions/argv_roles.rs`) both consult this one table;
/// they had grown separate lists that already disagreed about `--json`,
/// `--ignore`, `--matchdirs` and `--info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TreeOption {
    /// Takes no operand.
    Flag,
    /// Consumes one token that is not a path (`-L`, `-I`, `--sort`…).
    Value,
    /// Consumes one token that is opened (`--infofile`, `--hintro`…).
    Path,
    /// Consumes one token it writes (`-o`, `--outfile`).
    Write,
    /// Writes without an operand (`-R`).
    WriteFlag,
}

impl TreeOption {
    pub(crate) fn takes_value(self) -> bool {
        matches!(self, Self::Value | Self::Path | Self::Write)
    }

    pub(crate) fn writes(self) -> bool {
        matches!(self, Self::Write | Self::WriteFlag)
    }
}

pub(crate) fn tree_short_option(ch: char) -> Option<TreeOption> {
    match ch {
        'o' => Some(TreeOption::Write),
        'R' => Some(TreeOption::WriteFlag),
        'H' | 'I' | 'L' | 'P' | 'T' => Some(TreeOption::Value),
        'A' | 'C' | 'D' | 'F' | 'J' | 'N' | 'Q' | 'S' | 'U' | 'X' | 'a' | 'c' | 'd' | 'f' | 'g'
        | 'h' | 'i' | 'l' | 'n' | 'p' | 'q' | 'r' | 's' | 't' | 'u' | 'v' | 'x' => {
            Some(TreeOption::Flag)
        }
        _ => None,
    }
}

pub(crate) fn tree_long_option(name: &str) -> Option<TreeOption> {
    match name {
        "outfile" => Some(TreeOption::Write),
        // Files the command opens for input.
        "gitfile" | "infofile" | "hintro" | "houtro" => Some(TreeOption::Path),
        // Values that are text, not paths.
        "charset" | "timefmt" | "filelimit" | "sort" | "scheme" | "authority" | "ignore"
        | "match" | "level" | "title" | "baseHREF" => Some(TreeOption::Value),
        "all" | "ansi" | "color" | "device" | "dirs-only" | "dirsfirst" | "du" | "fflinks"
        | "filesfirst" | "fromfile" | "fromtabfile" | "full-path" | "gitignore" | "help"
        | "hyperlink" | "ignore-case" | "inodes" | "info" | "json" | "matchdirs" | "metafirst"
        | "no-indent" | "nocolor" | "nolinks" | "noreport" | "opt-toggle" | "prune" | "quote"
        | "si" | "version" | "xml" => Some(TreeOption::Flag),
        _ => None,
    }
}

/// `tree` writes when `-o`/`--outfile` (an output file) or `-R` (re-runs with
/// -H and writes 00Tree.html at each depth boundary) appears as an option.
/// Operand-taking options consume following argv tokens, so `-I -old*` is a
/// pattern, not an output file, and `--` ends option parsing.
fn tree_writes(argv: &[String]) -> bool {
    let mut pending_operands = 0_usize;
    let mut options_done = false;
    let mut index = 1;
    while let Some(raw) = argv.get(index) {
        let arg = raw.as_str();
        if pending_operands > 0 {
            pending_operands -= 1;
            index += 1;
            continue;
        }
        if options_done || !arg.starts_with('-') || arg == "-" {
            index += 1;
            continue;
        }
        if arg == "--" {
            options_done = true;
            index += 1;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            // 未识别的长选项可能带操作数，把后面的 `--` 或 `-o` 吞进去；
            // 无法担保时按非只读处理。
            let Some(option) = tree_long_option(name) else {
                return true;
            };
            if option.writes() {
                return true;
            }
            if option.takes_value() && attached.is_none() {
                pending_operands += 1;
            }
            index += 1;
            continue;
        }
        let body = &arg[1..];
        let mut cursor = 0;
        while cursor < body.len() {
            let ch = body[cursor..].chars().next().expect("cursor is on a char");
            let next = cursor + ch.len_utf8();
            // 未知短选项也可能吞掉后面的 token。
            let Some(option) = tree_short_option(ch) else {
                return true;
            };
            if option.writes() {
                return true;
            }
            if ch == 'L' {
                // `-L<digits>` carries its operand; bare `-L` takes the next token.
                let digits = body[next..].bytes().take_while(u8::is_ascii_digit).count();
                if digits == 0 {
                    pending_operands += 1;
                }
                cursor = next + digits;
            } else if option.takes_value() {
                // `tree` takes these operands from the next argv token, never
                // from the rest of the cluster: `-Io out.txt` is `-I out.txt`
                // plus `-o` (which then takes the next token), not a pattern
                // spelled `o`. Keep scanning the cluster so the `o` is seen.
                pending_operands += 1;
                cursor = next;
            } else {
                cursor = next;
            }
        }
        index += 1;
    }
    false
}

/// Dangerous classifier (codex `is_dangerous_to_call_with_exec`),
/// deliberately independent from the read-only one: a command can be
/// neither, and the middle ground is where "just ask" lives. Checked on the
/// wrapper-stripped argv too, so `sudo rm -rf` and `env rm -rf` both hit.
///
/// This is a blocklist, and a blocklist is never complete — so what it holds is
/// chosen by one rule rather than by how alarming a command looks: **the damage
/// is irreversible and git is not the way back**. That admits `rm -rf`, `dd`
/// writing to a destination, `mkfs*`, and `shred`; it deliberately leaves out
/// `git clean -fdx` and `git reset --hard`, which inside a repository are the
/// recovery path rather than the threat. 固定输出设备目标（`… > /dev/sda`）
/// 由权限门独立检查；未知目标仍使整个脚本 [`BashAnalysis::Opaque`]。
///
/// 这是 manual 下需要强制审批的短名单，不提供 OS containment 保证；bypass 跳过它。
pub fn argv_is_dangerous(argv: &[String]) -> bool {
    let Some(cmd0) = argv.first() else {
        return false;
    };
    let name = executable_name(cmd0);
    // mkfs, mkfs.ext4, mkfs.xfs, …: every spelling formats, whatever the flags.
    if name.starts_with("mkfs") {
        return true;
    }
    match name {
        "rm" => argv[1..].iter().any(|a| {
            matches!(a.as_str(), "--force" | "--recursive")
                || (a.starts_with('-')
                    && !a.starts_with("--")
                    && a.chars().any(|c| c == 'r' || c == 'R' || c == 'f'))
        }),
        // `of=` is where the bytes land, and what was there is gone. Without it
        // dd only reads (to stdout or a pipe), which is no more dangerous than
        // `cat`.
        "dd" => argv[1..].iter().any(|a| a.starts_with("of=")),
        // Overwrites in place by design; that is the whole point of the tool.
        "shred" => true,
        "sudo" => argv.len() > 1 && argv_is_dangerous(&argv[1..]),
        _ => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ArgumentReplacement<'a> {
    pub marker: &'a str,
    /// 替换只作用于这条 xargs 后面的参数，不能污染它自己的选项操作数。
    pub argv: &'a [String],
}

/// 包装器剥离与执行上下文共用一份分析；未知选项不能被猜成无操作数开关。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WrapperAnalysis<'a> {
    pub argv: &'a [String],
    /// 选项语法完整，被包命令的位置已知；不代表参数或写效果没有变化。
    pub complete: bool,
    pub environment_unknown: bool,
    pub cwd_unknown: bool,
    pub arguments_unknown: bool,
    pub writes_unknown: bool,
    pub replacements: Vec<ArgumentReplacement<'a>>,
    pub wrapper_commands: Vec<&'a [String]>,
}

impl WrapperAnalysis<'_> {
    pub fn rewrites_argument(&self, argument: &str) -> bool {
        self.replacements
            .iter()
            .any(|replacement| argument.contains(replacement.marker))
    }

    pub fn rewrites_wrapper(&self) -> bool {
        self.replacements.iter().any(|replacement| {
            let Some(consumed) = replacement.argv.len().checked_sub(self.argv.len()) else {
                return true;
            };
            replacement.argv[..consumed]
                .iter()
                .any(|argument| argument.contains(replacement.marker))
        })
    }
}

/// Every command that [`analyze_wrappers`] strips and [`argv_prefix_is_unstable`]
/// treats as a wrapper. Keep the match in [`analyze_wrappers`] aligned.
fn is_wrapper(name: &str) -> bool {
    matches!(
        name,
        "env"
            | "sudo"
            | "doas"
            | "nohup"
            | "nice"
            | "time"
            | "timeout"
            | "xargs"
            | "command"
            | "builtin"
            | "exec"
            | "noglob"
            | "nocorrect"
            | "-"
    )
}

pub(crate) fn analyze_wrappers(argv: &[String]) -> WrapperAnalysis<'_> {
    let mut analysis = WrapperAnalysis {
        argv,
        complete: true,
        environment_unknown: false,
        cwd_unknown: false,
        arguments_unknown: false,
        writes_unknown: false,
        replacements: Vec::new(),
        wrapper_commands: Vec::new(),
    };
    let mut rest = argv;
    while let Some(first) = rest.first() {
        let wrapper = executable_name(first);
        if !is_wrapper(wrapper) {
            break;
        }
        let next = match wrapper {
            "env" => env_command(&rest[1..], &mut analysis),
            "sudo" => sudo_command(&rest[1..], &mut analysis),
            "doas" => doas_command(&rest[1..], &mut analysis),
            // 查询模式不执行后面的名字，不能把它当成被包命令。
            "command"
                if rest
                    .get(1)
                    .is_some_and(|flag| matches!(flag.as_str(), "-v" | "-V")) =>
            {
                break;
            }
            "command" => command_command(&rest[1..]),
            "exec" => exec_command(&rest[1..], &mut analysis),
            // `builtin NAME …` 只调用 shell 内建；后面不是内建时 shell 直接报错，多剥一层无害。
            // bash 接受一个 `--` 结束选项（`builtin -- exec sh -c …` 照常执行），一并剥掉。
            "builtin" => {
                let after = &rest[1..];
                Some(match after.first() {
                    Some(word) if word == "--" => &after[1..],
                    _ => after,
                })
            }
            "nohup" | "nice" | "time" | "timeout" | "xargs" => {
                transparent_wrapper_command(wrapper, &rest[1..], &mut analysis)
            }
            // zsh 预命令修饰符：没有选项，只是标记随后命令的执行方式。
            "noglob" | "nocorrect" | "-" => Some(&rest[1..]),
            _ => {
                debug_assert!(!is_wrapper(wrapper));
                break;
            }
        };
        analysis.wrapper_commands.push(rest);
        rest = match next {
            Some(next) => next,
            None => {
                analysis.complete = false;
                // 不完整分析上的替换记录长度不再可信，直接清掉。
                analysis.replacements.clear();
                // 保留原有 deny/危险前缀的近似剥离；事实层不能把它当成完整命令。
                risk_wrapper_command(&rest[1..], &mut analysis)
            }
        };
    }
    analysis.argv = rest;
    analysis
}

/// `exec [-cl] [-a name] [命令 …]`（bash、zsh）。`exec sh -c '…'` 与直接写 `sh -c '…'`
/// 执行同一段正文，不剥掉它正文就无人分析（plan 281 实测放行 `cat .env`）。`-c` 清空
/// 环境；`-l` 与 `-a` 改写 argv[0]，可能让 shell 按登录 shell 读启动文件，HOME 与 cwd 未知。
fn exec_command<'a>(
    mut rest: &'a [String],
    analysis: &mut WrapperAnalysis<'_>,
) -> Option<&'a [String]> {
    while let Some(token) = rest.first().filter(|token| token.starts_with('-')) {
        if token == "--" {
            rest = &rest[1..];
            break;
        }
        let cluster = &token[1..];
        if cluster.is_empty() {
            return None;
        }
        let mut last = rest;
        for (index, flag) in cluster.char_indices() {
            match flag {
                'c' => analysis.environment_unknown = true,
                'l' | 'a' => {
                    analysis.environment_unknown = true;
                    analysis.cwd_unknown = true;
                    if flag == 'a' {
                        if index + 1 == cluster.len() {
                            last = rest.get(1..).filter(|value| !value.is_empty())?;
                        }
                        break;
                    }
                }
                _ => return None,
            }
        }
        rest = &last[1..];
    }
    Some(rest)
}

fn command_command(mut rest: &[String]) -> Option<&[String]> {
    while let Some(option) = rest.first().filter(|word| word.starts_with('-')) {
        match option.as_str() {
            "-p" => rest = &rest[1..],
            "--" => return Some(&rest[1..]),
            _ => return None,
        }
    }
    Some(rest)
}

/// Options that consume the token after them. A wrapper's operand is not the
/// wrapped command, so stripping has to walk past it: `xargs -I {} rm -rf {}`
/// must leave `rm -rf {}`, not `{} rm -rf {}`.
fn wrapper_option_takes_value(wrapper: &str, token: &str) -> bool {
    match wrapper {
        "nice" => matches!(token, "-n" | "--adjustment"),
        "timeout" => matches!(token, "-s" | "--signal" | "-k" | "--kill-after"),
        "time" => matches!(token, "-o" | "--output" | "-f" | "--format"),
        // xargs' long optional-argument forms (`--replace`, `--eof`,
        // `--max-lines`) only take an operand when it is attached with `=`.
        "xargs" => matches!(
            token,
            "-I" | "--max-args"
                | "-n"
                | "--max-procs"
                | "-P"
                | "--max-chars"
                | "-s"
                | "--delimiter"
                | "-d"
                | "--arg-file"
                | "-a"
                | "-E"
                | "-L"
        ),
        _ => false,
    }
}

fn wrapper_option_is_attached(wrapper: &str, token: &str) -> bool {
    match wrapper {
        "nice" => {
            token.starts_with("--adjustment=")
                || (token.starts_with("-n") && token.len() > 2)
                || token[1..].chars().all(|ch| ch.is_ascii_digit())
        }
        "timeout" => {
            token.starts_with("--signal=")
                || token.starts_with("--kill-after=")
                || (token.len() > 2 && (token.starts_with("-s") || token.starts_with("-k")))
        }
        "time" => {
            token.starts_with("--output=")
                || token.starts_with("--format=")
                || (token.len() > 2 && (token.starts_with("-o") || token.starts_with("-f")))
        }
        "xargs" => {
            token.starts_with("--replace=")
                || token.starts_with("--eof=")
                || token.starts_with("--max-lines=")
                || token.starts_with("--max-args=")
                || token.starts_with("--max-procs=")
                || token.starts_with("--max-chars=")
                || token.starts_with("--delimiter=")
                || token.starts_with("--arg-file=")
                || token.starts_with("--process-slot-var=")
                || (token.len() > 2
                    && token.starts_with('-')
                    && !token.starts_with("--")
                    && matches!(
                        token.as_bytes()[1],
                        b'I' | b'L' | b'n' | b'P' | b's' | b'd' | b'E' | b'a' | b'i'
                    ))
        }
        _ => false,
    }
}

fn wrapper_option_takes_no_value(wrapper: &str, token: &str) -> bool {
    match wrapper {
        "time" => matches!(
            token,
            "-p" | "--portability"
                | "-a"
                | "--append"
                | "-v"
                | "--verbose"
                | "-q"
                | "--quiet"
                | "--help"
                | "--version"
        ),
        "timeout" => matches!(
            token,
            "--foreground" | "--preserve-status" | "-v" | "--verbose"
        ),
        "xargs" => matches!(
            token,
            "-0" | "--null"
                | "-r"
                | "--no-run-if-empty"
                | "-t"
                | "--verbose"
                | "-p"
                | "--interactive"
                | "-x"
                | "--exit"
                | "-o"
                | "--open-tty"
                | "--show-limits"
                | "--replace"
                | "--eof"
                | "--max-lines"
                | "-i"
                | "-l"
                | "--help"
                | "--version"
        ),
        "nohup" => matches!(token, "--help" | "--version"),
        _ => false,
    }
}

fn xargs_replaces_arguments(token: &str) -> bool {
    matches!(token, "-I" | "-i" | "--replace")
        || token.starts_with("--replace=")
        || (token.len() > 2 && (token.starts_with("-I") || token.starts_with("-i")))
}

fn time_writes_a_report(token: &str) -> bool {
    matches!(token, "-o" | "--output")
        || token.starts_with("--output=")
        || (token.len() > 2 && token.starts_with("-o"))
}

fn transparent_wrapper_command<'a>(
    wrapper: &str,
    mut rest: &'a [String],
    analysis: &mut WrapperAnalysis<'a>,
) -> Option<&'a [String]> {
    let replacement_start = analysis.replacements.len();
    while let Some(token) = rest.first().filter(|token| token.starts_with('-')) {
        let token = token.as_str();
        if token == "--" {
            rest = &rest[1..];
            break;
        }
        if wrapper == "xargs" && xargs_replaces_arguments(token) {
            analysis.arguments_unknown = true;
            let (marker, argv) = match token {
                "-I" => (rest.get(1)?.as_str(), &rest[2..]),
                "-i" | "--replace" => ("{}", &rest[1..]),
                _ => (
                    token
                        .strip_prefix("--replace=")
                        .or_else(|| token.strip_prefix("-I"))
                        .or_else(|| token.strip_prefix("-i"))?,
                    &rest[1..],
                ),
            };
            analysis.replacements.truncate(replacement_start);
            analysis
                .replacements
                .push(ArgumentReplacement { marker, argv });
        }
        if wrapper == "xargs" && token.starts_with("--process-slot-var=") {
            // GNU xargs sets this variable per child, overriding whatever the
            // parent had (including HOME).
            analysis.environment_unknown = true;
        }
        if wrapper == "time" && time_writes_a_report(token) {
            // 报告由包装器自身写入，不在内层脚本的重定向里。
            analysis.writes_unknown = true;
        }
        if wrapper_option_takes_value(wrapper, token) {
            rest = rest.get(1..)?;
            rest.first()?;
        } else if !wrapper_option_is_attached(wrapper, token)
            && !wrapper_option_takes_no_value(wrapper, token)
        {
            return None;
        }
        rest = &rest[1..];
    }
    if wrapper == "timeout" {
        let duration = rest.first()?;
        if !is_duration(duration) {
            return None;
        }
        rest = &rest[1..];
    }
    if let Some(replacement) = analysis.replacements.get_mut(replacement_start) {
        replacement.argv = rest;
    }
    Some(rest)
}

fn is_duration(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 's' | 'm' | 'h' | 'd'))
        && token.chars().any(|c| c.is_ascii_digit())
}

fn risk_wrapper_command<'a>(
    mut rest: &'a [String],
    analysis: &mut WrapperAnalysis<'_>,
) -> &'a [String] {
    while let Some(tok) = rest.first() {
        if tok.starts_with('-') || environment_assignment(tok) || is_duration(tok) {
            analysis.environment_unknown |= environment_assignment(tok);
            rest = &rest[1..];
        } else {
            break;
        }
    }
    rest
}

fn environment_assignment(token: &str) -> bool {
    token
        .split_once('=')
        .is_some_and(|(name, _)| !name.is_empty())
}

fn env_command<'a>(
    mut rest: &'a [String],
    analysis: &mut WrapperAnalysis<'_>,
) -> Option<&'a [String]> {
    while let Some(token) = rest.first().filter(|token| token.starts_with('-')) {
        let token = token.as_str();
        // split-string 把一个词拆成整条命令行，被包命令不在任何单个参数里：
        // `env -S 'cat .env'` 会读 `.env`，只能当未知执行体。
        if env_splits_string(token) {
            analysis.arguments_unknown = true;
            return None;
        }
        let located = match token {
            "--" => {
                rest = &rest[1..];
                break;
            }
            "-" | "--ignore-environment" => {
                analysis.environment_unknown = true;
                Some(rest)
            }
            "--unset" | "--chdir" | "--argv0" => {
                analysis.environment_unknown = true;
                analysis.cwd_unknown |= token != "--unset";
                rest.get(1..).filter(|value| !value.is_empty())
            }
            _ if token.starts_with("--unset=") => {
                analysis.environment_unknown = true;
                Some(rest)
            }
            _ if token.starts_with("--chdir=") || token.starts_with("--argv0=") => {
                analysis.environment_unknown = true;
                analysis.cwd_unknown = true;
                Some(rest)
            }
            // 短选项按 getopt 读簇：`-iuNAME`、`-iu NAME`、`-iv` 都要能定位被包命令，
            // 否则 `env -iuSSH_AUTH_SOCK sh -c 'cat .env'` 的正文不会被分析。
            _ if !token.starts_with("--") => env_short_cluster(&token[1..], rest, analysis),
            _ => None,
        };
        let Some(located) = located else {
            // 未知选项可能带操作数，此后分不清哪个词是选项：`env --debug -S 'cat .env'`
            // 里的 `-S` 仍会生效。后面任何位置像 split-string 都按未知执行体处理；
            // 被包命令自己的 `-S`（`env --debug sort -S 1G`）也会被算进去，只多拒一次。
            analysis.arguments_unknown |= rest[1..].iter().any(|token| env_splits_string(token));
            return None;
        };
        rest = &located[1..];
    }
    while rest
        .first()
        .is_some_and(|token| environment_assignment(token))
    {
        analysis.environment_unknown = true;
        rest = &rest[1..];
    }
    Some(rest)
}

/// 按 getopt 读 `env` 的一个短选项簇（不含前导 `-`）。返回的切片以本选项的最后一个词
/// 开头：簇本身，或带操作数字母的独立操作数；调用方再前进一个词。无参字母 `i`/`0`/`v`
/// 可连写；带操作数的字母 `u`/`C`/`P`/`a` 取簇里余下的部分，余下为空时取下一个词。
/// 四者都让环境未知；`C`（换目录）与 `a`（改 argv[0]，可能变成登录 shell）还让 cwd 未知。
/// 认不出的字母返回 None，按未知选项处理。
fn env_short_cluster<'a>(
    cluster: &str,
    rest: &'a [String],
    analysis: &mut WrapperAnalysis<'_>,
) -> Option<&'a [String]> {
    for (index, flag) in cluster.char_indices() {
        match flag {
            'i' => analysis.environment_unknown = true,
            '0' | 'v' => {}
            'u' | 'C' | 'P' | 'a' => {
                analysis.environment_unknown = true;
                // `-a` 改写 argv[0]：以 `-` 开头时 shell 按登录 shell 读启动文件，HOME 与
                // cwd 都可能被改；其它值也会改变程序行为，一律当未知。
                analysis.cwd_unknown |= matches!(flag, 'C' | 'a');
                if index + flag.len_utf8() < cluster.len() {
                    return Some(rest);
                }
                return rest.get(1..).filter(|value| !value.is_empty());
            }
            _ => return None,
        }
    }
    (!cluster.is_empty()).then_some(rest)
}

/// `env` 的这个词是否打开 split-string：`--split-string` 及其无歧义缩写（GNU 接受
/// `--s=…`），或短选项簇里在带操作数的字母之前出现 `S`。带操作数的字母之后整簇都是
/// 它的值：`-uSSH_AUTH_SOCK` 的 `S` 属于变量名，`-CS` 的属于目录名。
fn env_splits_string(token: &str) -> bool {
    if let Some(long) = token.strip_prefix("--") {
        let name = long.split_once('=').map_or(long, |(name, _)| name);
        return !name.is_empty() && "split-string".starts_with(name);
    }
    let Some(cluster) = token.strip_prefix('-') else {
        return false;
    };
    for flag in cluster.chars() {
        match flag {
            'S' => return true,
            'u' | 'C' | 'P' | 'a' => return false,
            _ => {}
        }
    }
    false
}

fn sudo_command<'a>(
    mut rest: &'a [String],
    analysis: &mut WrapperAnalysis<'_>,
) -> Option<&'a [String]> {
    // sudo 的环境重置由系统策略决定，连不带 -E/-H 的形式也不能沿用父 HOME。
    analysis.environment_unknown = true;
    const VALUE_OPTIONS: &[&str] = &[
        "-u",
        "--user",
        "-g",
        "--group",
        "-h",
        "--host",
        "-p",
        "--prompt",
        "-C",
        "--close-from",
        "-T",
        "--command-timeout",
        "-D",
        "--chdir",
        "-r",
        "--role",
        "-t",
        "--type",
    ];
    while let Some(token) = rest.first().filter(|token| token.starts_with('-')) {
        let token = token.as_str();
        let option = token.split_once('=').map_or(token, |(name, _)| name);
        if token == "--" {
            rest = &rest[1..];
            break;
        }
        if VALUE_OPTIONS.contains(&option) {
            analysis.cwd_unknown |= matches!(option, "-D" | "--chdir");
            if !token.contains('=') {
                rest = rest.get(1..)?;
                rest.first()?;
            }
        } else if let Some(option) = VALUE_OPTIONS
            .iter()
            .find(|option| option.len() == 2 && token.starts_with(**option) && token.len() > 2)
        {
            analysis.cwd_unknown |= *option == "-D";
        } else if matches!(token, "-i" | "--login" | "-s" | "--shell") {
            analysis.cwd_unknown = true;
        } else if !matches!(
            option,
            "--preserve-env"
                | "--set-home"
                | "--non-interactive"
                | "--stdin"
                | "--background"
                | "--reset-timestamp"
                | "--remove-timestamp"
        ) && !(token.starts_with('-')
            && !token.starts_with("--")
            && token.len() > 1
            && token[1..].chars().all(|ch| "nEHkKSb".contains(ch)))
        {
            return None;
        }
        rest = &rest[1..];
    }
    while rest
        .first()
        .is_some_and(|token| environment_assignment(token))
    {
        rest = &rest[1..];
    }
    Some(rest)
}

/// `doas [-Lns] [-u user] [-C config] command …`：与 sudo 一样重置环境；
/// `-s` 走 shell，HOME 与 cwd 未知。未知选项定位失败。
fn doas_command<'a>(
    mut rest: &'a [String],
    analysis: &mut WrapperAnalysis<'_>,
) -> Option<&'a [String]> {
    analysis.environment_unknown = true;
    const VALUE_OPTIONS: &[&str] = &["-u", "-C"];
    while let Some(token) = rest.first().filter(|token| token.starts_with('-')) {
        let token = token.as_str();
        if token == "--" {
            rest = &rest[1..];
            break;
        }
        let option = token.split_once('=').map_or(token, |(name, _)| name);
        if VALUE_OPTIONS.contains(&option) {
            if !token.contains('=') {
                rest = rest.get(1..)?;
                rest.first()?;
            }
        } else if !VALUE_OPTIONS
            .iter()
            .any(|option| token.starts_with(*option) && token.len() > 2)
        {
            if matches!(token, "-L" | "-n" | "-s") {
                analysis.cwd_unknown |= token == "-s";
            } else {
                return None;
            }
        }
        rest = &rest[1..];
    }
    Some(rest)
}

/// 仅供 deny/危险判断；allow 与只读判定不消费剥离后的命令。
#[cfg(test)]
pub fn strip_wrappers(argv: &[String]) -> Vec<String> {
    analyze_wrappers(argv).argv.to_vec()
}

/// deny 与危险判定保留每个已定位的包装器及其命令；只有定位失败时才尝试剩余起点。
/// 参数替换的未知身份由词事实承载，不能把已定位命令的数据参数猜成另一个命令。
/// zsh 的 `=cmd` 是 EQUALS 展开，补一个去掉 `=` 的风险视图。
pub(crate) fn risk_wrapper_views(argv: &[String]) -> Vec<Vec<String>> {
    // 每层视图都是剩余 argv 的拷贝，包装器链很长时无界收集会平方增长；
    // 保留前几层足够覆盖包装器自身的 deny/危险规则，最终命令视图总是保留。
    const MAX_RECORDED_VIEWS: usize = 32;
    let mut views = Vec::new();
    let mut owned = argv.to_vec();
    let mut start = 0usize;
    loop {
        let analysis = analyze_wrappers(&owned[start..]);
        // 每个已定位的包装器本身也可能被显式 deny，继续剥离不能抹掉这份证据。
        for view in analysis
            .wrapper_commands
            .iter()
            .take(MAX_RECORDED_VIEWS.saturating_sub(views.len()))
        {
            views.push(view.to_vec());
        }
        if !analysis.complete {
            if views.len() < MAX_RECORDED_VIEWS {
                for index in 1..analysis.argv.len() {
                    if views.len() == MAX_RECORDED_VIEWS {
                        break;
                    }
                    views.push(analysis.argv[index..].to_vec());
                }
            }
            views.push(analysis.argv.to_vec());
            return views;
        }
        let stripped = owned.len() - start - analysis.argv.len();
        if stripped > 0 {
            start += stripped;
            continue;
        }
        // 包装器之后的命令名或原始命令名也可能带 zsh EQUALS 前缀；只展开一层。
        let Some(first) = owned.get_mut(start) else {
            break;
        };
        let Some(rest) = first.strip_prefix('=') else {
            break;
        };
        if rest.is_empty() || rest.starts_with('=') {
            break;
        }
        *first = rest.to_string();
    }
    if start < owned.len()
        && views
            .last()
            .is_none_or(|last| last.as_slice() != &owned[start..])
    {
        views.push(owned[start..].to_vec());
    }
    views
}

/// zsh 的 EQUALS 展开只做一层：`=cmd` → `cmd`，`==cmd` 不会再展开。
pub(crate) fn equals_expanded_command(argv: &[String]) -> Option<Vec<String>> {
    let first = argv.first()?;
    let stripped = first.strip_prefix('=')?;
    if stripped.is_empty() || stripped.starts_with('=') {
        return None;
    }
    let mut view = argv.to_vec();
    view[0] = stripped.to_string();
    Some(view)
}

/// 两词前缀只在两个词都描述命令本身时才稳：首词是包装器时前缀描述的是包装器，
/// 第二词是选项或赋值时前缀描述的是这一次调用的参数。
pub(crate) fn argv_prefix_is_unstable(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return true;
    };
    is_wrapper(executable_name(first))
        || argv
            .get(1)
            .is_some_and(|second| second.starts_with('-') || second.contains('='))
}

/// Find the git subcommand while skipping global options, and refuse the
/// ones (`-C`, `-c`, `--git-dir`, `--exec-path`, …) that can redirect or
/// reconfigure git into arbitrary execution (codex's git-global-option
/// bypass fix).
fn git_is_readonly(argv: &[String]) -> bool {
    const READONLY_SUBCOMMANDS: &[&str] = &["status", "log", "diff", "show", "branch"];
    const UNSAFE_GLOBAL_EXACT: &[&str] = &[
        "-C",
        "-c",
        "-p",
        "--config-env",
        "--exec-path",
        "--git-dir",
        "--namespace",
        "--paginate",
        "--super-prefix",
        "--work-tree",
    ];
    const UNSAFE_GLOBAL_PREFIX: &[&str] = &[
        "-C",
        "-c",
        "--config-env=",
        "--exec-path=",
        "--git-dir=",
        "--namespace=",
        "--super-prefix=",
        "--work-tree=",
    ];
    // Subcommand options that write or execute (`git log --output=…`,
    // `git diff --ext-diff`, …).
    const UNSAFE_SUBCOMMAND_ARGS: &[&str] = &["--output", "--ext-diff", "--textconv", "--exec"];

    let mut subcommand: Option<(usize, &str)> = None;
    for (idx, arg) in argv.iter().enumerate().skip(1) {
        let arg = arg.as_str();
        if UNSAFE_GLOBAL_EXACT.contains(&arg)
            || UNSAFE_GLOBAL_PREFIX
                .iter()
                .any(|p| arg.starts_with(p) && arg.len() > p.len())
        {
            return false;
        }
        if arg == "--" || arg.starts_with('-') {
            continue;
        }
        if READONLY_SUBCOMMANDS.contains(&arg) {
            subcommand = Some((idx, arg));
        }
        // First non-option token is the subcommand; stop either way so a
        // later positional (e.g. a branch name) is never misread as one.
        break;
    }
    let Some((idx, subcommand)) = subcommand else {
        return false;
    };

    let sub_args = &argv[idx + 1..];
    if sub_args.iter().any(|a| {
        UNSAFE_SUBCOMMAND_ARGS
            .iter()
            .any(|u| a == u || a.starts_with(&format!("{u}=")))
    }) {
        return false;
    }
    match subcommand {
        "branch" => git_branch_is_readonly(sub_args),
        _ => true,
    }
}

/// `git branch` mutates unless its args are clearly a listing query.
fn git_branch_is_readonly(args: &[String]) -> bool {
    if args.is_empty() {
        return true;
    }
    let mut saw_readonly_flag = false;
    for arg in args.iter().map(String::as_str) {
        match arg {
            "--list" | "-l" | "--show-current" | "-a" | "--all" | "-r" | "--remotes" | "-v"
            | "-vv" | "--verbose" => saw_readonly_flag = true,
            _ if arg.starts_with("--format=") => saw_readonly_flag = true,
            _ => return false,
        }
    }
    saw_readonly_flag
}

/// Matches /^(\d+,)?\d+p$/ — the read-only `sed -n` line-query form.
fn is_valid_sed_n_arg(arg: Option<&str>) -> bool {
    let Some(core) = arg.and_then(|s| s.strip_suffix('p')) else {
        return false;
    };
    let parts: Vec<&str> = core.split(',').collect();
    matches!(parts.as_slice(), [a] | [a, _] if !a.is_empty())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn commands(script: &str) -> Option<Vec<Vec<String>>> {
        match analyze_bash(script) {
            BashAnalysis::Commands(c) => Some(c),
            BashAnalysis::WithWrites { .. } | BashAnalysis::Opaque => None,
        }
    }

    #[test]
    fn parses_plain_commands_with_safe_operators() {
        assert_eq!(commands("ls -1").unwrap(), vec![argv(&["ls", "-1"])]);
        assert_eq!(
            commands("ls && pwd; echo 'hi there' | wc -l").unwrap(),
            vec![
                argv(&["ls"]),
                argv(&["pwd"]),
                argv(&["echo", "hi there"]),
                argv(&["wc", "-l"]),
            ]
        );
        // Newlines separate commands like `;` does.
        assert_eq!(
            commands("ls\nrm -rf x").unwrap(),
            vec![argv(&["ls"]), argv(&["rm", "-rf", "x"])]
        );
        // Quoted strings and concatenations are unwrapped literally.
        assert_eq!(
            commands(r#"rg -n "foo" -g"*.py""#).unwrap(),
            vec![argv(&["rg", "-n", "foo", "-g*.py"])]
        );
        assert_eq!(
            commands("git commit -m \"line1\nline2\"").unwrap(),
            vec![argv(&["git", "commit", "-m", "line1\nline2"])]
        );
    }

    #[test]
    fn rejects_constructs_the_walk_cannot_vouch_for() {
        for script in [
            "echo $(pwd)",                // command substitution
            "echo `pwd`",                 // backtick substitution
            "cat <(ls)",                  // process substitution
            "echo $HOME",                 // expansion
            "echo \"hi ${USER}\"",        // expansion inside quotes
            "rg -g\"$(pwd)\" pattern",    // substitution inside concatenation
            "(ls)",                       // subshell
            "ls > \"$LOG\"",              // dynamic redirection target
            "echo hi & echo bye",         // background chaining
            "sleep 60 >/dev/null 2>&1 &", // background `&` (the redirects are fine)
            "FOO=bar ls",                 // assignment prefix
            "for f in *; do rm $f; done", // control flow
            "ls &&",                      // parse error
        ] {
            assert_eq!(analyze_bash(script), BashAnalysis::Opaque, "{script}");
        }
    }

    #[test]
    fn stream_only_redirects_leave_the_script_parseable() {
        // The shape every test run in this repo has: one `2>&1` used to sink the
        // whole script, and with it a `go test` prefix rule nobody could write.
        assert_eq!(
            commands("cd sub && go test ./pkg -count=1 2>&1 | tail -3").unwrap(),
            vec![
                argv(&["cd", "sub"]),
                argv(&["go", "test", "./pkg", "-count=1"]),
                argv(&["tail", "-3"]),
            ]
        );
        // The redirect is a sibling of the command, so it never reaches the argv.
        assert_eq!(
            commands("make >/dev/null 2>&1").unwrap(),
            vec![argv(&["make"])]
        );
        assert_eq!(
            commands("cd /tmp/x 2>/dev/null").unwrap(),
            vec![argv(&["cd", "/tmp/x"])]
        );
        assert_eq!(
            commands("echo hi >&2").unwrap(),
            vec![argv(&["echo", "hi"])]
        );
        assert_eq!(
            commands("cat log &>/dev/null").unwrap(),
            vec![argv(&["cat", "log"])]
        );
        // `>|` and a quoted target are discards too; the strict walk accepts
        // them through the same classification the permission facts use.
        assert_eq!(commands("cat >|/dev/null").unwrap(), vec![argv(&["cat"])]);
        assert_eq!(
            commands("cat >\"/dev/null\"").unwrap(),
            vec![argv(&["cat"])]
        );
    }

    /// The gate reads `RedirectFact::may_open_for_write`; the strict walk reads
    /// the same classification, so a `/dev/null` discard or fd duplication must
    /// never look like a write on one side and not the other.
    #[test]
    fn write_redirect_facts_match_the_strict_classification() {
        for (script, opens_for_write, strict_readonly) in [
            ("cat < in.txt", false, false),
            ("cat > out.log", true, false),
            ("cat >> out.log", true, false),
            ("cat >| out.log", true, false),
            ("cat >/dev/null", false, true),
            ("cat 2>/dev/null", false, true),
            ("cat >|/dev/null", false, true),
            ("cat >\"/dev/null\"", false, true),
            ("cat 2>&1", false, true),
            ("cat >&2", false, true),
            ("cat >&$fd", true, false),
            ("cat 3>&-", true, false),
            ("cat >& -", true, false),
            ("cat >& \"-\"", true, false),
        ] {
            let facts = analyze_bash_facts(script);
            assert!(facts.facts_complete, "{script}");
            assert!(!facts.redirects.is_empty(), "{script}");
            assert_eq!(facts.analysis.is_readonly(), strict_readonly, "{script}");
            for redirect in &facts.redirects {
                assert_eq!(
                    redirect.may_open_for_write, opens_for_write,
                    "{script}: {redirect:?}"
                );
            }
        }
    }

    #[test]
    fn dynamic_and_input_redirects_still_sink_the_script() {
        for script in [
            "cat < in.txt",       // a file read the argv never names
            "foo 3>&-",           // operator with no destination
            "cat <<EOF\nhi\nEOF", // heredoc
            "cat <<< hi",         // herestring
        ] {
            assert_eq!(analyze_bash(script), BashAnalysis::Opaque, "{script}");
        }
    }

    #[test]
    fn fixed_output_redirects_keep_every_write_and_stay_mutating() {
        for (script, paths) in [
            ("make check > out.log 2>&1", vec!["out.log"]),
            ("echo result >> out.log", vec!["out.log"]),
            ("echo result >| out.log", vec!["out.log"]),
            ("make check &> /tmp/out.log", vec!["/tmp/out.log"]),
            ("make check &>> /tmp/out.log", vec!["/tmp/out.log"]),
            (
                "make check > /tmp/one 2> /tmp/two",
                vec!["/tmp/one", "/tmp/two"],
            ),
            (
                "make check > '/tmp/log dir'/result.log",
                vec!["/tmp/log dir/result.log"],
            ),
            ("make check > 1", vec!["1"]),
        ] {
            let analysis = analyze_bash(script);
            assert_eq!(analysis.writes(), paths, "{script}");
            assert!(analysis.commands().is_some(), "{script}");
            assert!(!analysis.is_readonly(), "{script}");
        }
        assert_eq!(
            analyze_bash(
                "cd /tmp && make check > /tmp/check.log; echo \"EXIT:$?\" >> /tmp/check.log"
            ),
            BashAnalysis::WithWrites {
                commands: vec![
                    argv(&["cd", "/tmp"]),
                    argv(&["make", "check"]),
                    argv(&["echo", "EXIT:0"])
                ],
                paths: vec!["/tmp/check.log".into(), "/tmp/check.log".into()],
            }
        );
    }

    #[test]
    fn status_expansion_is_only_echo_data() {
        for script in ["echo $?", "echo ${?}", "echo \"EXIT:$?\"", "echo EXIT:${?}"] {
            assert!(analyze_bash(script).is_readonly(), "{script}");
        }
        for script in [
            "$?",
            "make $?",
            "echo > /tmp/$?",
            "echo > \"/tmp/${?}\"",
            "echo ${?:-fallback}",
            "echo $(touch /tmp/status)",
            "echo $((1 + $?))",
        ] {
            assert_eq!(analyze_bash(script), BashAnalysis::Opaque, "{script}");
        }
    }

    #[test]
    fn output_target_expansions_and_ambiguous_working_directories_stay_opaque() {
        for script in [
            "> /tmp/out.log",
            "make > /tmp/*.log",
            "make > /tmp/'logs'/*.log",
            "make > ~/out.log",
            "make > /tmp/{one,two}",
            "make > \"$LOG\"",
            "make > $(pwd)/out.log",
            "cd sub && make check > out.log",
            "make > out.log; echo done",
            "sh -c 'cd sub && make > out.log'",
            "cd sub && sh -c 'make > out.log'",
        ] {
            assert_eq!(analyze_bash(script), BashAnalysis::Opaque, "{script}");
        }
        assert_eq!(
            analyze_bash("sh -c 'make check > /tmp/nested.log'"),
            BashAnalysis::WithWrites {
                commands: vec![argv(&["make", "check"])],
                paths: vec!["/tmp/nested.log".into()],
            }
        );
    }

    #[test]
    fn unwraps_nested_shell_dash_c() {
        assert_eq!(
            commands("bash -c 'ls && pwd'").unwrap(),
            vec![argv(&["ls"]), argv(&["pwd"])]
        );
        // An opaque inner script poisons the whole analysis.
        assert_eq!(analyze_bash("sh -c 'echo $(pwd)'"), BashAnalysis::Opaque);
        // Non -c shapes are kept as plain argv, not unwrapped.
        assert_eq!(
            commands("bash script.sh").unwrap(),
            vec![argv(&["bash", "script.sh"])]
        );
        // Nesting past the unwrap limit stays a `bash -c` wrapper: it must be
        // Opaque, not a trusted plain command. `whoami` stands in for the real
        // payload (`rm -rf /`); if this returned Commands, the inner command
        // would escape the danger/deny checks and manual could trust a whole-tool rule.
        assert_eq!(
            analyze_bash("bash -c \"bash -c 'bash -c whoami'\""),
            BashAnalysis::Opaque
        );
    }

    #[test]
    fn readonly_classifier_vets_options_not_just_names() {
        assert!(argv_is_readonly(&argv(&["ls", "-la"])));
        assert!(argv_is_readonly(&argv(&["sed", "-n", "1,20p", "f.txt"])));
        assert!(argv_is_readonly(&argv(&["find", ".", "-name", "*.rs"])));
        assert!(argv_is_readonly(&argv(&["rg", "-n", "foo"])));

        assert!(!argv_is_readonly(&argv(&["find", ".", "-delete"])));
        assert!(!argv_is_readonly(&argv(&[
            "find", ".", "-exec", "rm", "{}", ";"
        ])));
        assert!(!argv_is_readonly(&argv(&["rg", "--pre", "evil", "x"])));
        assert!(!argv_is_readonly(&argv(&["rg", "-z", "x"])));
        assert!(!argv_is_readonly(&argv(&["base64", "-o", "out", "f"])));
        assert!(argv_is_readonly(&argv(&[
            "tree",
            "-I",
            "node_modules",
            "."
        ])));
        assert!(!argv_is_readonly(&argv(&["tree", "-o", "out.txt"])));
        assert!(!argv_is_readonly(&argv(&["tree", "-R", "-L", "1", "."])));
        assert!(!argv_is_readonly(&argv(&["tree", "-aR", "."])));
        assert!(!argv_is_readonly(&argv(&["tree", "-ao", "out.txt"])));
        // Operands are skipped: `-I -old*` / `-I -R` are patterns, not writes,
        // and `--` ends option parsing.
        assert!(argv_is_readonly(&argv(&[
            "tree", "-I", "-old*", "-P", ".git", "."
        ])));
        assert!(argv_is_readonly(&argv(&["tree", "-I", "-R", "."])));
        assert!(argv_is_readonly(&argv(&["tree", "--", "-R"])));
        assert!(argv_is_readonly(&argv(&["tree", "--gitignore", "."])));
        // Unknown options may take an operand and swallow a `--`, so they
        // cannot be vouched for.
        assert!(!argv_is_readonly(&argv(&[
            "tree",
            "--compress",
            "--",
            "-o",
            "out.txt",
            "."
        ])));
        assert!(!argv_is_readonly(&argv(&["tree", "--future-flag", "."])));
        // `tree` reads value-taking operands from the next token, not from the
        // rest of a short cluster: the `o` here is still the output option.
        assert!(!argv_is_readonly(&argv(&["tree", "-Io", "out.txt", "."])));
        assert!(!argv_is_readonly(&argv(&["tree", "-Pfoo", "."])));
        assert!(!argv_is_readonly(&argv(&["tree", "-L2o", "out.txt", "."])));
        assert!(!argv_is_readonly(&argv(&["tree", "-Z", "."])));
        assert!(!argv_is_readonly(&argv(&["sed", "-i", "s/a/b/", "f"])));
        assert!(!argv_is_readonly(&argv(&["rm", "-rf", "x"])));
        assert!(!argv_is_readonly(&argv(&["make", "build"])));
    }

    #[test]
    fn strict_analysis_uses_decoded_word_values() {
        // 转义后的选项按真实 argv 分类，不再当字面参数放行。
        for script in [
            r"find . \-delete",
            r"rg \--pre=./x pat",
            r"git log \--output=PATH",
            r"find . -exe\c sh -c 'x' \;",
        ] {
            assert!(!analyze_bash(script).is_readonly(), "{script}");
        }
        // 花括号展开与裸 glob 的 argv 无法确定，整条脚本不透明。
        assert_eq!(analyze_bash("find . -{delete,true}"), BashAnalysis::Opaque);
        assert_eq!(analyze_bash("find . -name *.rs"), BashAnalysis::Opaque);
        assert_eq!(analyze_bash("ls $HOME"), BashAnalysis::Opaque);
        assert_eq!(analyze_bash("=rm -rf build"), BashAnalysis::Opaque);
        // 裸 `~` 仍是单个固定词；双引号里的转义按字面值解码。
        assert!(analyze_bash("ls ~").is_readonly());
        assert_eq!(
            commands(r#"echo "\$HOME""#).unwrap(),
            vec![argv(&["echo", "$HOME"])]
        );
        assert_eq!(
            commands(r#"rg -n "foo" -g"*.py""#).unwrap(),
            vec![argv(&["rg", "-n", "foo", "-g*.py"])]
        );
        assert_eq!(
            commands("git commit -m \"line1\nline2\"").unwrap(),
            vec![argv(&["git", "commit", "-m", "line1\nline2"])]
        );
    }

    #[test]
    fn sed_and_uniq_and_file_check_write_forms() {
        assert!(argv_is_readonly(&argv(&["sed", "-n", "1,20p", "f.txt"])));
        assert!(argv_is_readonly(&argv(&["sed", "-n", "1p"])));
        assert!(!argv_is_readonly(&argv(&[
            "sed",
            "-n",
            "1p",
            "--expression=w /home/u/.bashrc"
        ])));
        assert!(!argv_is_readonly(&argv(&["sed", "-n", "1p", "-fscript"])));

        assert!(argv_is_readonly(&argv(&["uniq", "in.txt"])));
        assert!(argv_is_readonly(&argv(&["uniq", "-f", "2", "in.txt"])));
        assert!(!argv_is_readonly(&argv(&["uniq", "in.txt", "out.txt"])));
        assert!(!argv_is_readonly(&argv(&[
            "uniq", "-f", "2", "in.txt", "out.txt"
        ])));

        assert!(argv_is_readonly(&argv(&["file", "x"])));
        assert!(!argv_is_readonly(&argv(&["file", "-C", "-m", "x"])));
        assert!(!argv_is_readonly(&argv(&["file", "--compile", "-m", "x"])));
        assert!(!argv_is_readonly(&argv(&["file", "--compil", "-m", "x"])));

        assert!(argv_is_readonly(&argv(&["uniq", "-1", "in.txt"])));
        assert!(!argv_is_readonly(&argv(&[
            "uniq", "-1", "in.txt", "out.txt"
        ])));
        assert!(!argv_is_readonly(&argv(&["uniq", "in.txt", "-1"])));
        assert!(argv_is_readonly(&argv(&[
            "uniq", "--skip-f", "2", "in.txt"
        ])));
        assert!(!argv_is_readonly(&argv(&[
            "uniq", "--skip-f", "2", "in.txt", "out.txt"
        ])));
    }

    #[test]
    fn ampersand_file_redirects_are_writes() {
        let facts = analyze_bash_facts("echo x >&/tmp/out");
        assert_eq!(facts.redirects[0].direction, Direction::Write);
        assert_eq!(facts.analysis.writes(), ["/tmp/out"]);
        for (script, direction) in [
            ("echo x >&2", Direction::Descriptor),
            ("echo x >&-", Direction::Descriptor),
            ("echo x >&$fd", Direction::Write),
            ("echo x >&=cmd", Direction::Write),
        ] {
            let facts = analyze_bash_facts(script);
            assert_eq!(facts.redirects[0].direction, direction, "{script}");
        }
        assert_eq!(analyze_bash("echo x >&=cmd"), BashAnalysis::Opaque);
        let escaped = analyze_bash_facts(r"echo x > \=result");
        assert!(!escaped.redirects[0].syntax.starts_with_bare_equals());
        assert_eq!(escaped.redirects[0].direction, Direction::Write);
    }

    #[test]
    fn zsh_equals_command_reaches_risk_views() {
        let views = risk_wrapper_views(&argv(&["=rm", "-rf", "build"]));
        assert!(
            views
                .iter()
                .any(|view| view.as_slice() == argv(&["rm", "-rf", "build"]).as_slice())
        );
        assert!(views.iter().any(|view| argv_is_dangerous(view)));
        let views = risk_wrapper_views(&argv(&["=env", "rm", "-rf", "build"]));
        assert!(views.iter().any(|view| argv_is_dangerous(view)));
        let views = risk_wrapper_views(&argv(&["noglob", "=rm", "-rf", "build"]));
        assert!(views.iter().any(|view| argv_is_dangerous(view)));
        // EQUALS 只展开一层，连续前导 `=` 不再递归复制整份 argv。
        let views = risk_wrapper_views(&argv(&["==rm", "-rf", "build"]));
        assert_eq!(views.len(), 1);
        assert_eq!(views[0][0], "==rm");
        // 多层 `=env` 不再按层无界保留整段 argv，最终命令视图仍在。
        let mut chain = vec!["=env".to_string(); 100];
        chain.extend(argv(&["rm", "-rf", "x"]));
        let views = risk_wrapper_views(&chain);
        assert!(views.len() <= 33, "{}", views.len());
        assert!(views.iter().any(|view| argv_is_dangerous(view)));
    }

    #[test]
    fn git_readonly_blocks_global_and_subcommand_injection() {
        assert!(argv_is_readonly(&argv(&["git", "status"])));
        assert!(argv_is_readonly(&argv(&["git", "log", "-5"])));
        assert!(argv_is_readonly(&argv(&["git", "branch", "--list"])));
        assert!(argv_is_readonly(&argv(&["git", "branch"])));

        assert!(!argv_is_readonly(&argv(&["git", "push"])));
        assert!(!argv_is_readonly(&argv(&["git", "-C", "/x", "status"])));
        assert!(!argv_is_readonly(&argv(&[
            "git",
            "-c",
            "core.pager=evil",
            "log"
        ])));
        assert!(!argv_is_readonly(&argv(&["git", "--git-dir=/x", "status"])));
        assert!(!argv_is_readonly(&argv(&["git", "log", "--output=/tmp/f"])));
        assert!(!argv_is_readonly(&argv(&["git", "diff", "--ext-diff"])));
        assert!(!argv_is_readonly(&argv(&["git", "branch", "-D", "main"])));
        assert!(!argv_is_readonly(&argv(&["git", "branch", "new-branch"])));
    }

    #[test]
    fn dangerous_classifier_sees_through_wrappers() {
        assert!(argv_is_dangerous(&argv(&["rm", "-rf", "x"])));
        assert!(argv_is_dangerous(&argv(&["rm", "-fr", "x"])));
        assert!(argv_is_dangerous(&argv(&["rm", "-r", "dir"])));
        assert!(argv_is_dangerous(&argv(&["rm", "--force", "x"])));
        assert!(argv_is_dangerous(&argv(&["sudo", "rm", "-rf", "x"])));
        assert!(argv_is_dangerous(&strip_wrappers(&argv(&[
            "env", "FOO=1", "rm", "-rf", "x"
        ]))));

        assert!(!argv_is_dangerous(&argv(&["rm", "x"])));
        assert!(!argv_is_dangerous(&argv(&["cargo", "build"])));
    }

    /// The list is chosen by "irreversible, and git is not the way back" — not
    /// by how alarming a command reads. Both halves of that rule are asserted
    /// here, because the tempting failure is to keep adding words until the
    /// blocklist feels complete, which it can never be.
    #[test]
    fn the_danger_list_holds_only_irreversible_loss_git_cannot_undo() {
        // Destination given: the bytes that were there are gone.
        assert!(argv_is_dangerous(&argv(&[
            "dd",
            "if=/dev/zero",
            "of=/dev/sda"
        ])));
        assert!(argv_is_dangerous(&argv(&["dd", "of=disk.img"])));
        assert!(argv_is_dangerous(&argv(&["sudo", "dd", "of=/dev/sda"])));
        // No destination: dd is reading, which is no worse than `cat`.
        assert!(!argv_is_dangerous(&argv(&["dd", "if=/dev/urandom"])));

        // Every mkfs spelling formats, whatever the flags.
        assert!(argv_is_dangerous(&argv(&["mkfs", "/dev/sdb1"])));
        assert!(argv_is_dangerous(&argv(&["mkfs.ext4", "-F", "/dev/sdb1"])));
        assert!(argv_is_dangerous(&argv(&["/sbin/mkfs.xfs", "/dev/sdb1"])));

        // Overwriting in place is the tool's purpose.
        assert!(argv_is_dangerous(&argv(&["shred", "secret.txt"])));

        // Inside a repository these are the recovery path, not the threat —
        // kloop reaches for them itself. Keeping them out is the rule working,
        // not an omission.
        assert!(!argv_is_dangerous(&argv(&["git", "clean", "-fdx"])));
        assert!(!argv_is_dangerous(&argv(&["git", "reset", "--hard"])));

        assert_eq!(
            analyze_bash("cat x > /dev/sda"),
            BashAnalysis::WithWrites {
                commands: vec![argv(&["cat", "x"])],
                paths: vec!["/dev/sda".into()],
            }
        );
    }

    #[test]
    fn wrapper_stripping_reaches_the_wrapped_command() {
        let cases: &[(&[&str], &[&str])] = &[
            (&["sudo", "rm", "-rf", "x"], &["rm", "-rf", "x"]),
            (&["env", "FOO=1", "BAR=2", "rm", "x"], &["rm", "x"]),
            (&["env", "-u", "HOME", "rm", "x"], &["rm", "x"]),
            (
                &["sudo", "-u", "root", "env", "-i", "rm", "x"],
                &["rm", "x"],
            ),
            (&["timeout", "5s", "make", "clean"], &["make", "clean"]),
            (&["nice", "-n", "10", "git", "push"], &["git", "push"]),
            (&["xargs", "rm"], &["rm"]),
            (
                &["timeout", "-s", "KILL", "60", "rm", "-rf", "build"],
                &["rm", "-rf", "build"],
            ),
            (&["env", "-u", "CI", "git", "push"], &["git", "push"]),
            (&["cargo", "build"], &["cargo", "build"]),
            (&["noglob", "rm", "-rf", "build"], &["rm", "-rf", "build"]),
            (
                &["nocorrect", "rm", "-rf", "build"],
                &["rm", "-rf", "build"],
            ),
            (&["-", "rm", "-rf", "build"], &["rm", "-rf", "build"]),
            (&["doas", "rm", "-rf", "/"], &["rm", "-rf", "/"]),
            (&["doas", "-u", "root", "rm", "x"], &["rm", "x"]),
            (&["doas", "-C", "/etc/doas.conf", "rm", "x"], &["rm", "x"]),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_wrappers(&argv(input)), argv(expected), "{input:?}");
        }
        for input in [
            &["xargs", "-z", "{}", "rm", "-rf", "build"][..],
            &["xargs", "-I"][..],
            &["doas", "--bogus", "rm"][..],
        ] {
            assert!(!analyze_wrappers(&argv(input)).complete, "{input:?}");
        }
        for input in [
            &["xargs", "-L", "1", "cat"][..],
            &["xargs", "-l", "cat"][..],
        ] {
            let input = argv(input);
            let analysis = analyze_wrappers(&input);
            assert!(analysis.complete, "{input:?}");
            assert_eq!(analysis.argv, ["cat"], "{input:?}");
        }
        for (input, skipped, replacement_starts, writes_unknown) in [
            (
                &["xargs", "-I", "{}", "rm", "-rf", "{}"][..],
                3,
                &[3][..],
                false,
            ),
            (
                &["xargs", "--replace", "-I", "{}", "rm", "{}"][..],
                4,
                &[4][..],
                false,
            ),
            (
                &["time", "-o", "t.log", "cargo", "build"][..],
                3,
                &[][..],
                true,
            ),
        ] {
            let input = argv(input);
            assert_eq!(
                analyze_wrappers(&input),
                WrapperAnalysis {
                    argv: &input[skipped..],
                    complete: true,
                    environment_unknown: false,
                    cwd_unknown: false,
                    arguments_unknown: !replacement_starts.is_empty(),
                    writes_unknown,
                    replacements: replacement_starts
                        .iter()
                        .map(|&start| ArgumentReplacement {
                            marker: "{}",
                            argv: &input[start..],
                        })
                        .collect(),
                    wrapper_commands: vec![input.as_slice()],
                }
            );
        }
        for (input, expected) in [
            (
                &["xargs", "-I", "{}", "rm", "-rf", "{}"][..],
                &["rm", "-rf", "{}"][..],
            ),
            (
                &["time", "-o", "t.log", "cargo", "build"][..],
                &["cargo", "build"][..],
            ),
        ] {
            let views = risk_wrapper_views(&argv(input));
            assert!(
                views
                    .iter()
                    .any(|view| view.as_slice() == argv(expected).as_slice()),
                "{input:?}: {views:?}"
            );
        }
        assert!(
            analyze_wrappers(&argv(&["xargs", "--process-slot-var=HOME", "printenv"]))
                .environment_unknown,
            "the child environment no longer comes from the parent"
        );
    }

    #[test]
    fn two_word_prefixes_are_only_stable_for_plain_commands() {
        for stable in [
            &["git", "commit", "-m", "x"][..],
            &["cargo", "test", "--workspace"][..],
            &["make", "check"][..],
            &["make"][..],
        ] {
            assert!(!argv_prefix_is_unstable(&argv(stable)), "{stable:?}");
        }
        for unstable in [
            &["timeout", "600", "cargo", "test"][..],
            &["env", "RUST_LOG=1", "cargo", "run"][..],
            &["time", "cargo", "build"][..],
            &["git", "-C", "../lib", "status"][..],
            &["python3", "-c", "print(1)"][..],
            &["./scripts/run", "--fast"][..],
            &["make", "VAR=1", "check"][..],
            &["noglob", "ls"][..],
            &["doas", "rm", "-rf", "x"][..],
        ] {
            assert!(argv_prefix_is_unstable(&argv(unstable)), "{unstable:?}");
        }
    }

    #[test]
    fn wrapper_analysis_keeps_environment_effects() {
        let prefixes: &[(&[&str], &[usize])] = &[
            (&["env", "HOME=/tmp"], &[0]),
            (&["env", "-u", "HOME"], &[0]),
            (&["env", "-uHOME"], &[0]),
            (&["env", "--unset=HOME"], &[0]),
            (&["env", "-i"], &[0]),
            (&["sudo"], &[0]),
            (&["sudo", "-E"], &[0]),
            (&["sudo", "--preserve-env=HOME"], &[0]),
            (&["sudo", "-u", "root", "env", "HOME=/tmp"], &[0, 3]),
            (&["timeout", "5", "/usr/bin/env", "HOME=/tmp"], &[0, 2]),
            (&["doas"], &[0]),
            (&["doas", "-u", "root"], &[0]),
        ];
        for (prefix, wrapper_starts) in prefixes {
            let mut input = argv(prefix);
            input.extend(argv(&["bash", "-c", "printf x"]));
            assert_eq!(
                analyze_wrappers(&input),
                WrapperAnalysis {
                    argv: &input[prefix.len()..],
                    complete: true,
                    environment_unknown: true,
                    cwd_unknown: false,
                    arguments_unknown: false,
                    writes_unknown: false,
                    replacements: Vec::new(),
                    wrapper_commands: wrapper_starts
                        .iter()
                        .map(|&start| &input[start..])
                        .collect(),
                },
                "{prefix:?}"
            );
        }
        let input = argv(&["env", "bash", "-c", "printf x"]);
        assert_eq!(
            analyze_wrappers(&input),
            WrapperAnalysis {
                argv: &input[1..],
                complete: true,
                environment_unknown: false,
                cwd_unknown: false,
                arguments_unknown: false,
                writes_unknown: false,
                replacements: Vec::new(),
                wrapper_commands: vec![input.as_slice()],
            }
        );
        let input = argv(&["env", "-C", "/tmp", "bash", "-c", "printf x"]);
        assert_eq!(
            analyze_wrappers(&input),
            WrapperAnalysis {
                argv: &input[3..],
                complete: true,
                environment_unknown: true,
                cwd_unknown: true,
                arguments_unknown: false,
                writes_unknown: false,
                replacements: Vec::new(),
                wrapper_commands: vec![input.as_slice()],
            }
        );
        for input in [
            argv(&["env", "-u"]),
            argv(&["sudo", "-u"]),
            argv(&["env", "-S", "bash -c x"]),
        ] {
            assert!(!analyze_wrappers(&input).complete, "{input:?}");
        }
        // split-string 的被包命令不在任何单个参数里：只能当未知执行体。
        for input in [
            argv(&["env", "-S", "cat .env"]),
            argv(&["env", "-Scat .env"]),
            argv(&["env", "-iS", "cat .env"]),
            argv(&["env", "--split-string", "cat .env"]),
            argv(&["env", "--split-string=cat .env"]),
            argv(&["env", "--s=cat .env"]),
            argv(&["env", "-C", "/tmp", "-S", "cat .env"]),
            // 未知选项之后的 split-string 仍然生效。
            argv(&["env", "--debug", "-S", "cat .env"]),
            argv(&["env", "-P", "/usr/bin", "-S", "cat .env"]),
        ] {
            let analysis = analyze_wrappers(&input);
            assert!(!analysis.complete, "{input:?}");
            assert!(analysis.arguments_unknown, "{input:?}");
        }
        // 其他未知选项保留原来的近似剥离，不升级成未知执行体。
        let debug = argv(&["env", "--debug", "ls"]);
        let analysis = analyze_wrappers(&debug);
        assert!(!analysis.complete);
        assert!(!analysis.arguments_unknown);
        // 带操作数的字母之后整簇都是值，其中的 `S` 不是选项。
        for (token, splits) in [
            ("-S", true),
            ("-iS", true),
            ("-vS", true),
            ("-Sx", true),
            ("-uSSH_AUTH_SOCK", false),
            ("-CS", false),
            ("-iuSSH", false),
            ("--split", true),
            ("--s=x", true),
            ("--unset=SSH_AUTH_SOCK", false),
            ("--", false),
            ("-", false),
        ] {
            assert_eq!(env_splits_string(token), splits, "{token}");
        }
        // 短选项簇按 getopt 定位被包命令：带操作数的字母取簇余下部分或下一个词。
        for (input, wrapped) in [
            (
                vec!["env", "-uSSH_AUTH_SOCK", "cargo", "test"],
                vec!["cargo", "test"],
            ),
            (
                vec!["env", "-iuSSH_AUTH_SOCK", "sh", "-c", "x"],
                vec!["sh", "-c", "x"],
            ),
            (vec!["env", "-iu", "FOO", "ls"], vec!["ls"]),
            (vec!["env", "-iv", "ls"], vec!["ls"]),
            (vec!["env", "-P", "/usr/bin", "ls"], vec!["ls"]),
            (vec!["env", "-C/tmp", "-i", "ls"], vec!["ls"]),
        ] {
            let input = argv(&input);
            let analysis = analyze_wrappers(&input);
            assert!(analysis.complete, "{input:?}");
            assert_eq!(analysis.argv, wrapped, "{input:?}");
            assert!(analysis.environment_unknown, "{input:?}");
        }
        // 改写 argv[0] 可能让 shell 变成登录 shell，嵌套分析要按 HOME、cwd 未知处理。
        for input in [
            argv(&["env", "-a", "-bash", "bash", "-c", "x"]),
            argv(&["env", "-a-bash", "bash", "-c", "x"]),
            argv(&["env", "--argv0", "-bash", "bash", "-c", "x"]),
            argv(&["env", "--argv0=-bash", "bash", "-c", "x"]),
        ] {
            let analysis = analyze_wrappers(&input);
            assert!(analysis.complete, "{input:?}");
            assert_eq!(analysis.argv, ["bash", "-c", "x"], "{input:?}");
            assert!(analysis.environment_unknown, "{input:?}");
            assert!(analysis.cwd_unknown, "{input:?}");
        }
        // exec / builtin 剥离后定位被包命令；改写 argv[0] 或清空环境的选项记为未知。
        for (input, wrapped, cwd_unknown) in [
            (vec!["exec", "sh", "-c", "x"], vec!["sh", "-c", "x"], false),
            (
                vec!["builtin", "exec", "sh", "-c", "x"],
                vec!["sh", "-c", "x"],
                false,
            ),
            (
                vec!["builtin", "--", "exec", "sh", "-c", "x"],
                vec!["sh", "-c", "x"],
                false,
            ),
            (
                vec!["command", "exec", "env", "-i", "ls"],
                vec!["ls"],
                false,
            ),
            (vec!["exec", "-c", "ls"], vec!["ls"], false),
            (
                vec!["exec", "-l", "bash", "-c", "x"],
                vec!["bash", "-c", "x"],
                true,
            ),
            (
                vec!["exec", "-a", "-bash", "bash", "-c", "x"],
                vec!["bash", "-c", "x"],
                true,
            ),
            (vec!["exec", "-cla", "name", "ls"], vec!["ls"], true),
            (vec!["exec", "-a-bash", "bash"], vec!["bash"], true),
            (vec!["exec", "--", "ls"], vec!["ls"], false),
        ] {
            let input = argv(&input);
            let analysis = analyze_wrappers(&input);
            assert!(analysis.complete, "{input:?}");
            assert_eq!(analysis.argv, wrapped, "{input:?}");
            assert_eq!(analysis.cwd_unknown, cwd_unknown, "{input:?}");
        }
        for input in [argv(&["exec", "-a"]), argv(&["exec", "-x", "ls"])] {
            assert!(!analyze_wrappers(&input).complete, "{input:?}");
        }
        // 带操作数的字母后面没有值：定位失败。
        for input in [argv(&["env", "-iu"]), argv(&["env", "-x", "ls"])] {
            assert!(!analyze_wrappers(&input).complete, "{input:?}");
        }
    }
}
