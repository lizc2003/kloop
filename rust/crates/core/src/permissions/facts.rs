//! 调用的 shell、路径、敏感读取与危险特征；不依赖权限管线。

use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;

use crate::path_resolve::resolve_nearest_existing;
use crate::path_resolve::resolve_nearest_existing_loose;
use crate::sandbox::ExecutionContext;
use crate::shell::BashAnalysis;
use crate::shell::analyze_wrappers;
use crate::shell::argv_is_dangerous;
use crate::shell::argv_is_readonly;
use crate::shell::executable_name;
use crate::shell::risk_wrapper_views;
use crate::shell::{
    BashFacts, CommandFact, Context, Direction, WordEvaluation, WordValue, analyze_bash_facts,
};
use crate::tools::Builtin;

use super::argv_roles;
use super::sensitive;
pub(super) use super::sensitive::FS_FOLDS_CASE;
pub(super) use super::sensitive::Sensitivity;
use super::sensitive::fs_fold;

pub(super) struct Hazard {
    pub(super) tag: &'static str,
}

pub(super) enum ShellFacts {
    Bash(BashAnalysis),
    PowerShellOpaque,
}

/// The decomposition one tool call is judged on, gathered once per call. A few
/// built-ins answer [`Builtin::readonly`] from the call rather than the name,
/// so exactly those derived facts are visible to the crate; the rest belong to
/// this module's gate.
pub(crate) struct CallFacts {
    pub(super) shell: Option<ShellFacts>,
    /// Shell 解析树与局部事实是否完整；语法错误或节点上限为 false。
    pub(super) shell_facts_complete: bool,
    pub(super) bash_has_write_redirect: bool,
    pub(super) writes: Vec<PathFacts>,
    pub(super) path: Option<PathFacts>,
    pub(super) path_key: Option<&'static str>,
    pub(super) sensitive_read: bool,
    /// Bash 有读取目标含未知值、但没被硬拒（[`BashRead::Allowed`] 的 `unresolved`，与正文
    /// 保护无关）。plan 284 前这类调用整条硬拒，deny/ask 不必看未知词；现在它们按
    /// “可能命中”保守匹配。
    pub(super) unresolved_read: bool,
    /// The owning source's `readOnlyHint` was declared and the user opted to
    /// trust that server (plan 303). Deny/ask rules, hazards and sensitive
    /// paths still judge the call before this fact is consulted.
    pub(super) trusted_readonly: bool,
    pub(super) sensitive_write: bool,
    /// Bash 只读结论；`cd` 之后的相对递归搜索根不判只读。
    bash_readonly: bool,
    pub(super) risk_commands: Vec<CommandFact>,
    pub(super) risk_writes: Vec<WriteTarget>,
    /// 可解析 Bash 的原文，供逐字会话记忆与升级授权使用；其它工具为空。
    pub(super) command: Option<String>,
    powershell_sensitive: bool,
    entering_existing_worktree: bool,
    pub(crate) removing_worktree: bool,
    /// A `memory` call that creates, updates, or deletes an entry. It is a
    /// durable write that future sessions inject, unlike the session-local
    /// todo list, so plan mode must refuse it and ordinary modes auto-allow it
    /// at the scheduler layer.
    pub(crate) memory_mutation: bool,
    /// Present only when the bash analysis gave up: with no argv to key on, the
    /// script's own text is what rules and session memories are written about.
    pub(super) opaque_script: Option<OpaqueScript>,
    /// 判断 `rm` 的目标是否只在临时目录里（plan 286）要用到的工作目录。
    cwd: PathBuf,
    canonical_cwd: PathBuf,
}

/// An unparseable bash script kept whole.
pub(super) struct OpaqueScript {
    pub(super) command: String,
}

/// 未知效果不能从规则输入中消失；只有 Resolved 可按确切路径排除 deny/ask。
pub(super) enum WriteTarget {
    Resolved(PathFacts),
    Partial {
        sensitivity: Option<Sensitivity>,
        /// 未知词值可能直接指定敏感路径；仅 cwd 未知时沿用按拼写判定。
        value_unknown: bool,
    },
    /// 未建模的执行可能写入，尚未识别出具体的写目标。
    Unknown,
}

impl WriteTarget {
    fn sensitive(&self) -> bool {
        match self {
            Self::Resolved(path) => {
                path.sensitivity(Access::Write).is_some()
                    || (path.normalized.starts_with("/dev")
                        && !is_stream_device(&path.original)
                        && !is_stream_device(&path.normalized))
            }
            Self::Partial { sensitivity, .. } => sensitivity.is_some(),
            Self::Unknown => false,
        }
    }

    fn blocks_sensitive_write(&self) -> bool {
        match self {
            Self::Resolved(path) => path.sensitivity(Access::Write) == Some(Sensitivity::Secret),
            Self::Partial {
                sensitivity,
                value_unknown,
            } => *value_unknown || *sensitivity == Some(Sensitivity::Secret),
            Self::Unknown => false,
        }
    }
}

/// The cwd every path in one call is judged against, canonicalised once.
#[derive(Clone, Copy)]
pub(super) struct PathRoot<'a> {
    pub(super) cwd: &'a Path,
    pub(super) canonical: &'a Path,
}

#[derive(Clone)]
pub(super) struct PathFacts {
    /// Canonical existing ancestor plus any not-yet-created suffix.
    pub(super) normalized: PathBuf,
    /// Resolved path relative to the canonical working directory.
    pub(super) relative: Option<PathBuf>,
    /// Original lexical spelling, retained so explicit path rules keep matching
    /// aliases in addition to the resolved target.
    pub(super) original: PathBuf,
    pub(super) original_relative: Option<PathBuf>,
    /// 物理落点是否可信；断链或解析失败时为 false，只保留原拼写供 deny 使用。
    pub(super) resolved: bool,
    /// 未解析目标的保守祖先别名，仅供 deny/ask 兼顾相对/绝对规则；
    /// allow、containment 与记忆都不消费它。
    pub(super) deny_alias: Option<PathBuf>,
    pub(super) deny_alias_relative: Option<PathBuf>,
    pub(super) inside_cwd: bool,
}

impl CallFacts {
    #[cfg(test)]
    pub(super) fn gather(
        name: &str,
        input: &Value,
        cwd: &Path,
        resolved_path: Option<&Path>,
    ) -> Self {
        Self::gather_with_execution(
            name,
            input,
            cwd,
            resolved_path,
            ExecutionContext::default(),
            None,
        )
    }

    pub(super) fn gather_with_execution(
        name: &str,
        input: &Value,
        cwd: &Path,
        resolved_path: Option<&Path>,
        execution: ExecutionContext<'_>,
        shared_facts: Option<&BashFacts>,
    ) -> Self {
        let canonical = canonical_cwd(cwd);
        let root = PathRoot {
            cwd,
            canonical: &canonical,
        };
        let shell_command = matches!(name, "bash" | "powershell")
            .then(|| input["command"].as_str())
            .flatten();
        // Dispatch parsed this command once and handed it down; a caller
        // without one (a blind gate check, a test) gets the same facts here.
        let computed;
        let bash_facts: Option<&BashFacts> = match (name, shell_command) {
            ("bash", Some(command)) => Some(match shared_facts {
                Some(facts) => facts,
                None => {
                    computed = analyze_bash_facts(command);
                    &computed
                }
            }),
            _ => None,
        };
        let shell = match (name, shell_command) {
            ("bash", Some(_)) => {
                let analysis = bash_facts.as_ref().unwrap().analysis.clone();
                // Git Bash 的 POSIX 路径不能按原生 Windows cwd 规范化；未建模映射前不生成文件授权。
                let analysis = if cfg!(windows) && !analysis.writes().is_empty() {
                    BashAnalysis::Opaque
                } else if bash_facts
                    .as_ref()
                    .is_some_and(|facts| cwd_changed_relative_search(facts))
                {
                    // cwd 变了以后，相对或隐式的递归搜索根不再按会话 cwd 解析：
                    // 不按只读放行，也不让 allow 规则把只读段当成已覆盖。
                    BashAnalysis::Opaque
                } else {
                    analysis
                };
                Some(ShellFacts::Bash(analysis))
            }
            ("powershell", Some(_)) => Some(ShellFacts::PowerShellOpaque),
            _ => None,
        };
        let writes = shell
            .as_ref()
            .and_then(|shell| match shell {
                ShellFacts::Bash(analysis) => Some(analysis.writes()),
                ShellFacts::PowerShellOpaque => None,
            })
            .unwrap_or_default()
            .iter()
            .map(|path| PathFacts::gather_in(Path::new(path), root, None))
            .collect();
        let path_key = match name {
            "write_file" | "edit_file" | "read_file" => Some("path"),
            "notebook_edit" => Some("notebook_path"),
            _ => None,
        };
        let path = path_key
            .and_then(|key| input[key].as_str())
            .map(|raw| PathFacts::gather_in(Path::new(raw), root, resolved_path));
        let bash_read = match (name, shell_command, &shell) {
            ("bash", Some(command), Some(ShellFacts::Bash(_))) => Some(bash_reads_sensitive_path(
                command,
                bash_facts.as_ref().unwrap(),
                root,
                execution,
            )),
            _ => None,
        };
        let sensitive_read = (name == "read_file"
            && path
                .as_ref()
                .is_some_and(|path| path.sensitivity(Access::Read).is_some()))
            || bash_read == Some(BashRead::Blocked);
        let unresolved_read = matches!(
            bash_read,
            Some(BashRead::Allowed {
                unresolved: true,
                ..
            })
        );
        let powershell_sensitive =
            name == "powershell" && shell_command.is_some_and(powershell_mentions_sensitive_path);
        let opaque_script = match (&shell, shell_command) {
            (Some(ShellFacts::Bash(BashAnalysis::Opaque)), Some(command)) => {
                let command = command.trim();
                (!command.is_empty()).then(|| OpaqueScript {
                    command: command.to_string(),
                })
            }
            _ => None,
        };
        let risk_writes = bash_facts
            .as_ref()
            .map_or_else(Vec::new, |facts| write_targets(facts, root, execution));
        let sensitive_write = risk_writes.iter().any(WriteTarget::blocks_sensitive_write)
            || (matches!(name, "write_file" | "edit_file" | "notebook_edit")
                && path.as_ref().is_some_and(|path| {
                    path.sensitivity(Access::Write) == Some(Sensitivity::Secret)
                }));
        let bash_readonly = matches!(&shell, Some(ShellFacts::Bash(_)))
            && bash_facts.is_some_and(bash_facts_are_readonly);
        CallFacts {
            shell,
            shell_facts_complete: bash_facts
                .as_ref()
                .is_some_and(|facts| facts.facts_complete),
            bash_has_write_redirect: bash_facts.is_some_and(|facts| {
                facts
                    .redirects
                    .iter()
                    .any(|redirect| redirect.may_open_for_write)
            }),
            writes,
            path,
            path_key,
            sensitive_read,
            unresolved_read,
            trusted_readonly: false,
            sensitive_write,
            bash_readonly,
            risk_commands: bash_facts
                .as_ref()
                .map_or_else(Vec::new, |facts| facts.commands.clone()),
            risk_writes,
            command: (name == "bash")
                .then_some(shell_command)
                .flatten()
                .map(str::to_string),
            powershell_sensitive,
            entering_existing_worktree: name == "enter_worktree"
                && input.get("path").is_some_and(Value::is_string),
            removing_worktree: name == "exit_worktree"
                && input["action"].as_str() == Some("remove"),
            memory_mutation: name == "memory"
                && matches!(input["action"].as_str(), Some("write" | "delete")),
            opaque_script,
            cwd: cwd.to_path_buf(),
            canonical_cwd: canonical,
        }
    }

    /// 危险命令判定，直接执行的 argv 和剥掉包装器后的各个视图都看。只清理临时目录的
    /// `rm` 不算（plan 286），但整条命令里出现下面两类词时不豁免：`sudo`/`doas` 提权后删的
    /// 东西不再受“只是自己的临时文件”这个前提约束；`xargs` 会从 stdin 往视图后面追加操作数，
    /// 剥掉它看到的 `rm` 只是固定参数那一半。
    fn argv_is_hazardous(&self, argv: &[String]) -> bool {
        let views = risk_wrapper_views(argv);
        // 只看命令位置：原 argv 和每个包装器视图的第一个词。扫每个参数会把名叫 `xargs` 的临时文件
        // （`rm -f /tmp/xargs`）也当成包装器（第二轮复审 P3）。
        let no_exemption = std::iter::once(argv)
            .chain(views.iter().copied())
            .filter_map(|view| view.first())
            .any(|word| matches!(executable_name(word), "sudo" | "doas" | "xargs"));
        let hazardous = |view: &[String]| {
            argv_is_dangerous(view) && (no_exemption || !self.removes_only_scratch(view))
        };
        hazardous(argv) || views.iter().any(|view| hazardous(view))
    }

    /// `rm` 的每个操作数都只落在 `/tmp` 或 `$TMPDIR` 里（plan 286）。选项只认第一个操作数
    /// 之前的：BSD 的 `rm` 把操作数后面的 `-x` 当文件名，这种写法两边语义不同，不豁免。
    fn removes_only_scratch(&self, argv: &[String]) -> bool {
        let Some(command) = argv.first() else {
            return false;
        };
        if executable_name(command) != "rm" {
            return false;
        }
        let roots = scratch_roots();
        if roots.is_empty() {
            return false;
        }
        let root = PathRoot {
            cwd: &self.cwd,
            canonical: &self.canonical_cwd,
        };
        let mut operands = 0;
        let mut options_done = false;
        for arg in &argv[1..] {
            if !options_done && arg.starts_with('-') && arg != "-" {
                if operands > 0 {
                    return false;
                }
                options_done = arg == "--";
                continue;
            }
            if !operand_is_scratch(arg, root, &roots) {
                return false;
            }
            operands += 1;
        }
        operands > 0
    }

    pub(super) fn hazard(&self, name: &str) -> Option<Hazard> {
        if self.entering_existing_worktree {
            return Some(Hazard {
                tag: "existing worktree",
            });
        }
        if self.removing_worktree {
            return Some(Hazard { tag: "destructive" });
        }
        if self.powershell_sensitive {
            return Some(Hazard {
                tag: "sensitive PowerShell path",
            });
        }
        if let Some(cmds) = self.shell.as_ref().and_then(|shell| match shell {
            ShellFacts::Bash(analysis) => analysis.commands(),
            ShellFacts::PowerShellOpaque => None,
        }) && cmds.iter().any(|argv| self.argv_is_hazardous(argv))
        {
            return Some(Hazard { tag: "destructive" });
        }
        if self.risk_commands.iter().any(|command| {
            if command.context.argument_rewrite {
                let words = command.evaluate_words(None);
                if argv_roles::unknown_effects(&placeholder_argv(&words)).dangerous {
                    return true;
                }
            }
            // 循环绑定只细化 syntax，value 保持 Unknown 以免产生授权；危险判定两个视图都看。
            let resolved = command.bound_risk_argv();
            [command.risk_argv(), resolved]
                .iter()
                .any(|argv| self.argv_is_hazardous(argv))
        }) {
            return Some(Hazard { tag: "destructive" });
        }
        if self.risk_writes.iter().any(WriteTarget::sensitive) {
            return Some(Hazard {
                tag: "sensitive redirect path",
            });
        }
        if matches!(name, "write_file" | "edit_file" | "notebook_edit")
            && self
                .path
                .as_ref()
                .is_some_and(|p| p.sensitivity(Access::Write).is_some())
        {
            return Some(Hazard {
                tag: "sensitive path",
            });
        }
        None
    }

    /// Whether this shell call decomposes into nothing but known read-only
    /// commands. Safe-to-run and safe-to-parallelize are two verdicts over this
    /// one decomposition, so `Builtin::concurrency_safe` asks the same question
    /// of its own copy of the analysis.
    pub(crate) fn bash_is_readonly(&self) -> bool {
        self.bash_readonly
    }

    /// Read-only in the permission sense: nothing on the user's system to sign
    /// off on. Built-ins answer for themselves ([`Builtin::readonly`]) — the
    /// verdict is one of the facts a built-in owns, not a second table here.
    pub(super) fn is_readonly(&self, name: &str) -> bool {
        self.is_readonly_without_source_claims(name) || self.trusted_readonly
    }

    /// The read-only verdict Plan mode uses: a source's own claim is not
    /// enough there. Plan mode admits only what kloop can prove without
    /// trusting a server's annotations (plan 303).
    pub(super) fn is_readonly_without_source_claims(&self, name: &str) -> bool {
        if let Some(builtin) = Builtin::from_name(name) {
            return builtin.readonly(self);
        }
        // Listing only discloses the catalog a configured MCP server
        // advertises. Reading a model-selected URI still requires the normal
        // external-tool approval; read-only here would bypass it. Every other
        // source tool is judged not read-only.
        name == "list_mcp_resources"
    }
}

/// 单条 argv 或读重定向的读取判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadVerdict {
    Clear,
    Sensitive,
    /// 读取目标含变量/命令替换，静态定不下来；是否硬拒由整条命令决定，见
    /// [`bash_reads_sensitive_path`]。
    Unresolved,
}

/// 整条 Bash 命令的读取判定。正文保护与未决读取互相独立，可以同时成立：
/// 前者决定能否离开沙箱，后者决定 deny/ask 是否按可能命中匹配，不能互相覆盖。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BashRead {
    /// 明确的敏感读取，或执行体未知、同命令写出凭据文件名时的未决读取。
    Blocked,
    Allowed {
        /// 字面正文点名了凭据路径，只有沙箱本身能保护它。
        requires_protection: bool,
        /// 有读取目标含未知值，且命令名与包装器都已定位。不硬拒：沙箱运行时
        /// 仍挡凭据目录与 `~/.kloop`，其余照普通命令走审批。
        unresolved: bool,
    },
}

/// 访问方向。只影响 `.kloop`：写入不分位置，只豁免 worktree；读取时，落点可信、
/// 且能证明不是私有状态根 `~/.kloop` 的 `.kloop`（项目里的）整个放行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// 落点可信的读取：原生工具解析出的物理路径，或 Bash 里能定位的拼写。
    Read,
    /// 落点不可信的读取（见 [`Placement`]）：`.kloop` 按名字算。
    ReadUnlocated,
    Write,
}

/// 一条 Bash 命令里的读取拼写能否定位到具体目录。只信只读命令：会写或未知的命令
/// 可能自带换目录、换根的选项（`tar -C`、`bwrap --bind`），`git -C` 同理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    Untrusted,
    /// 只读命令，但前面改过 cwd：只信绝对拼写。
    AbsoluteOnly,
    Trusted,
}

impl Placement {
    fn of_command(argv: &[String], context: &Context) -> Self {
        let git = argv
            .first()
            .is_some_and(|arg| executable_name(arg) == "git");
        if !argv_is_readonly(argv) || git {
            Self::Untrusted
        } else {
            Self::of_shell(context)
        }
    }

    /// shell 自己打开的路径（读重定向）：只看 cwd 是否已知。
    fn of_shell(context: &Context) -> Self {
        if context.cwd_unknown {
            Self::AbsoluteOnly
        } else {
            Self::Trusted
        }
    }

    /// `..` 在解析符号链接之前就被词法消掉，含 `..` 的拼写不定位；Windows 上有根无
    /// 盘符的路径（Git Bash 的 `/c/…`，映射未建模）也不定位。
    fn access(self, spelling: &str) -> Access {
        let path = Path::new(spelling);
        let traversal = path
            .components()
            .any(|component| matches!(component, Component::ParentDir));
        let relative =
            !path.has_root() && !matches!(path.components().next(), Some(Component::Prefix(_)));
        let located = !traversal
            && match self {
                Self::Untrusted => false,
                Self::AbsoluteOnly => path.is_absolute(),
                Self::Trusted => path.is_absolute() || relative,
            };
        if located {
            Access::Read
        } else {
            Access::ReadUnlocated
        }
    }
}

/// 未知片段保留成不可执行占位符，只供风险与角色判定，不提供授权证明。
fn placeholder_argv(words: &[WordEvaluation]) -> Vec<String> {
    words
        .iter()
        .map(|word| match word {
            WordEvaluation::Resolved(text) | WordEvaluation::Partial(text) => text.clone(),
            WordEvaluation::Unknown => "\0unknown".into(),
        })
        .collect()
}

fn argv_sensitive_access(
    argv: &[String],
    root: PathRoot<'_>,
    placement: Placement,
    expand_equals: impl Fn(usize) -> bool,
) -> ReadVerdict {
    let wrappers = analyze_wrappers(argv);
    let (prefix, argv) = if wrappers.complete {
        (&argv[..argv.len() - wrappers.argv.len()], wrappers.argv)
    } else {
        (&[][..], argv)
    };
    // 包装器自己的操作数仍须检查，例如 xargs -a 的输入文件。
    if prefix.iter().enumerate().skip(1).any(|(index, arg)| {
        expand_equals(index)
            || path_argument_is_sensitive_in(arg, root, false, placement.access(arg))
    }) {
        return ReadVerdict::Sensitive;
    }
    let paths = argv_roles::path_arguments(argv);
    let sensitive = match paths {
        // 识别出参数角色：只检查命令真正会打开的值。
        Some(paths) => paths
            .into_iter()
            .filter(|path| path.access != argv_roles::PathAccess::Write)
            .any(|path| {
                if expand_equals(prefix.len() + path.index) {
                    return true;
                }
                let word = if path.value.contains('\0') {
                    WordEvaluation::Partial(path.value.into())
                } else {
                    WordEvaluation::Resolved(path.value.into())
                };
                evaluation_is_sensitive(&word, root, path.access.is_metadata(), |value| {
                    placement.access(value)
                })
            }),
        // 未知命令或语法：退回逐参数检查。`--name=value` 同时检查整词与 `=` 后的值
        // （`--` 可能只是前一个选项的值）；`-Xvalue` 分不清选项名与附着值，维持跳过；
        // 普通词里的 `=` 是文件名的一部分，只按整词检查。
        None => argv.iter().enumerate().skip(1).any(|(index, arg)| {
            if expand_equals(prefix.len() + index) {
                return true;
            }
            let check = |candidate: &str| {
                let word = if candidate.contains('\0') {
                    WordEvaluation::Partial(candidate.into())
                } else {
                    WordEvaluation::Resolved(candidate.into())
                };
                evaluation_is_sensitive(&word, root, false, |value| placement.access(value))
            };
            if arg.starts_with("--") {
                if let Some((_, value)) = arg.split_once('=') {
                    check(arg) || check(value)
                } else if arg.contains('/') {
                    check(arg)
                } else {
                    false
                }
            } else if arg.starts_with('-') {
                arg.contains('/') && check(arg)
            } else {
                check(arg)
            }
        }),
    };
    if sensitive || recursive_search_covers_sensitive_path(argv, root.cwd) {
        ReadVerdict::Sensitive
    } else if argv_roles::unknown_effects(argv).unresolved_access {
        // 单值边界只证明 argv 位置；变量、命令替换和 xargs 的未知目标同样未决。
        ReadVerdict::Unresolved
    } else {
        ReadVerdict::Clear
    }
}

fn equals_path_is_unresolved(
    syntax: &crate::shell::ShellWord,
    spelling: &str,
    context: &Context,
    execution: ExecutionContext<'_>,
) -> bool {
    // 嵌套 shell 有自己的选项，外层 Bash 的 flavor 不能替它保证字面值。
    syntax.may_expand_equals_path(spelling)
        && (context.script_depth != 0 || execution.shell_may_expand_equals())
}

fn redirect_equals_path_is_unresolved(
    redirect: &crate::shell::RedirectFact,
    value: &WordEvaluation,
    execution: ExecutionContext<'_>,
) -> bool {
    match value {
        WordEvaluation::Resolved(path) | WordEvaluation::Partial(path) => {
            equals_path_is_unresolved(&redirect.syntax, path, &redirect.context, execution)
        }
        WordEvaluation::Unknown => false,
    }
}

/// 只读命令里能定位、且落在项目 `.kloop` 的参数，原文层不再按名字筛：它们已由
/// 路径判定证明不是私有状态根。`echo`/`printf` 的文本不算——别的命令可能换个目录
/// 重新解释它；嵌套 `-c` 的词范围属于它自己的源字符串，也不算。
fn mask_project_kloop_words(
    masked: &mut String,
    facts: &BashFacts,
    root: PathRoot<'_>,
    home: Option<&Path>,
) {
    let mut mask = |range: &std::ops::Range<usize>, word: &WordEvaluation, placement: Placement| {
        let (WordEvaluation::Resolved(spelling) | WordEvaluation::Partial(spelling)) = word else {
            return;
        };
        if spelling.contains('\0') || !fs_fold(spelling).contains(sensitive::KLOOP_DIR) {
            return;
        }
        let access = placement.access(spelling);
        if access == Access::Read && !path_argument_is_sensitive_in(spelling, root, false, access) {
            masked.replace_range(range.clone(), &" ".repeat(range.len()));
        }
    };
    for command in &facts.commands {
        if command.context.script_depth != 0 || arguments_are_text(command) {
            continue;
        }
        let home = home.filter(|_| !command.context.home_unknown);
        let words = command.evaluate_words(home);
        let placement = Placement::of_command(&placeholder_argv(&words), &command.context);
        for (word, evaluation) in command.words.iter().zip(&words).skip(1) {
            mask(&word.range, evaluation, placement);
        }
    }
    for redirect in &facts.redirects {
        if redirect.direction != Direction::Read || redirect.context.script_depth != 0 {
            continue;
        }
        let home = home.filter(|_| !redirect.context.home_unknown);
        mask(
            &redirect.range,
            &redirect.syntax.evaluate(home),
            Placement::of_shell(&redirect.context),
        );
    }
}

fn bash_reads_sensitive_path(
    command: &str,
    facts: &BashFacts,
    root: PathRoot<'_>,
    execution: ExecutionContext<'_>,
) -> BashRead {
    let home = execution.shell_home();
    let mut masked = command.to_string();
    if facts.reliable {
        mask_project_kloop_words(&mut masked, facts, root, home.as_deref());
    }
    let raw_sensitive = raw_mentions_sensitive_path(&masked);
    let mut requires_protection = false;
    if raw_sensitive && facts.reliable {
        for input in &facts.literal_inputs {
            if !input.eligible {
                continue;
            }
            let body = &command[input.body.clone()];
            if raw_mentions_sensitive_path(body) && protected_body(body, execution) {
                // 只替换正文的字节，保留所有正文外命令与同一行的兄弟节点。
                masked.replace_range(input.body.clone(), &" ".repeat(body.len()));
                requires_protection = true;
            }
        }
    }
    if raw_mentions_sensitive_path(&masked) {
        return BashRead::Blocked;
    }
    // 未决读取不能提前返回：后面的命令或重定向可能是明确的敏感读取。
    let mut unresolved = false;
    for command in &facts.commands {
        let home = home.as_deref().filter(|_| !command.context.home_unknown);
        let words = command.evaluate_words(home);
        let argv = placeholder_argv(&words);
        let placement = Placement::of_command(&argv, &command.context);
        let expand_equals = |index: usize| {
            equals_path_is_unresolved(
                &command.words[index].syntax,
                &argv[index],
                &command.context,
                execution,
            )
        };
        match argv_sensitive_access(&argv, root, placement, expand_equals) {
            ReadVerdict::Clear => {}
            ReadVerdict::Unresolved => unresolved = true,
            ReadVerdict::Sensitive => return BashRead::Blocked,
        }
    }
    for redirect in &facts.redirects {
        if redirect.direction != Direction::Read {
            continue;
        }
        let home = home.as_deref().filter(|_| !redirect.context.home_unknown);
        let target = redirect.syntax.evaluate(home);
        let placement = Placement::of_shell(&redirect.context);
        if redirect_equals_path_is_unresolved(redirect, &target, execution)
            || evaluation_is_sensitive(&target, root, false, |spelling| placement.access(spelling))
        {
            return BashRead::Blocked;
        }
        if matches!(&target, WordEvaluation::Unknown)
            || matches!(&target, WordEvaluation::Partial(value) if value.contains('\0'))
        {
            unresolved = true;
        }
    }
    // 只有每个命令名与包装器都已定位（`reliable`），未决才只是参数值，可以放行；
    // 未知命令名、未支持的包装器、动态 `-c` 正文、xargs 替换仍是未知执行体，硬拒。
    // 沙箱运行时不挡 `.env*` 与 rc 文件；同一条命令里写出了这些名字，未知目标
    // 很可能就是它（`F=.envrc; cat "$F"`），这时也硬拒。
    if unresolved && (!facts.reliable || names_secret_file(command)) {
        return BashRead::Blocked;
    }
    BashRead::Allowed {
        requires_protection,
        unresolved,
    }
}

/// Bash 只读结论：`cd` 之后 cwd 未知，相对或隐式的递归搜索根不再按会话 cwd
/// 解析，不给只读放行（降为询问）。
pub(crate) fn bash_facts_are_readonly(facts: &BashFacts) -> bool {
    facts.analysis.is_readonly() && !cwd_changed_relative_search(facts)
}

fn cwd_changed_relative_search(facts: &BashFacts) -> bool {
    facts.commands.iter().any(|command| {
        if !command.context.cwd_unknown {
            return false;
        }
        let argv = command.bound_risk_argv();
        argv_roles::search_is_recursive(&argv)
            && match argv_roles::search_roots(&argv) {
                Some(roots) => {
                    roots.is_empty() || roots.iter().any(|root| !Path::new(root).is_absolute())
                }
                None => true,
            }
    })
}

/// 命令原文里是否有一个词（按 shell 分隔符与 `/` 切开）是凭据文件名。
fn names_secret_file(command: &str) -> bool {
    command
        .split(|ch: char| ch.is_whitespace() || "\"'`(){}[];,|<>=&$/\\".contains(ch))
        .any(sensitive::file_name_is_secret)
}

/// `echo`/`printf` 的参数只是文本。参数角色表在 argv 完整时才给出这条豁免；
/// 参数里出现动态词（`echo "$PWD/.env"`）走不了角色表，这里补上同一句。
fn arguments_are_text(command: &CommandFact) -> bool {
    matches!(
        command.words.first().map(|word| &word.value),
        Some(WordValue::Literal(name))
            if matches!(executable_name(name), "echo" | "printf")
    )
}

fn protected_body(body: &str, execution: ExecutionContext<'_>) -> bool {
    // 只识别路径样本的词法边界，不解析 Rust/Python；每处 needle 都须落在受保护路径中。
    body.split(|ch: char| ch.is_whitespace() || "\"'`(){}[];,|<>=&".contains(ch))
        .filter(|token| raw_mentions_sensitive_path(token))
        .all(|token| {
            !token.contains(['\\', '$', '*', '?']) && execution.protected_literal_path(token)
        })
}

/// 每个实际启动入口都复核；只有依赖本轮正文例外的调用改变执行契约。
pub(crate) fn bash_protection_requirement(
    command: &str,
    cwd: &Path,
    execution: ExecutionContext<'_>,
    shared_facts: Option<&BashFacts>,
) -> Result<bool, String> {
    // Most commands never name a credential; they cannot protect one either.
    if !raw_mentions_sensitive_path(command) {
        return Ok(false);
    }
    let computed;
    let facts = match shared_facts {
        Some(facts) => facts,
        None => {
            computed = analyze_bash_facts(command);
            &computed
        }
    };
    if !facts
        .literal_inputs
        .iter()
        .any(|input| input.eligible && raw_mentions_sensitive_path(&command[input.body.clone()]))
    {
        return Ok(false);
    }
    let canonical = canonical_cwd(cwd);
    match bash_reads_sensitive_path(
        command,
        facts,
        PathRoot {
            cwd,
            canonical: &canonical,
        },
        execution,
    ) {
        BashRead::Allowed {
            requires_protection,
            ..
        } => Ok(requires_protection),
        BashRead::Blocked => Err(crate::sandbox::PROTECTION_REQUIRED.into()),
    }
}

#[cfg(test)]
fn path_argument_is_sensitive(raw: &str, cwd: &Path, metadata: bool, access: Access) -> bool {
    let canonical = canonical_cwd(cwd);
    path_argument_is_sensitive_in(
        raw,
        PathRoot {
            cwd,
            canonical: &canonical,
        },
        metadata,
        access,
    )
}

fn path_argument_is_sensitive_in(
    raw: &str,
    root: PathRoot<'_>,
    metadata: bool,
    access: Access,
) -> bool {
    sensitivity_blocks_read(
        path_argument_sensitivity(raw, root, metadata, access),
        metadata,
    )
}

fn path_argument_sensitivity(
    raw: &str,
    root: PathRoot<'_>,
    metadata: bool,
    access: Access,
) -> Option<Sensitivity> {
    let path = crate::paths::lexically_normalize(root.cwd, Path::new(raw));
    // 词法归一化先消掉 `..`，可能跨过了符号链接；再按物理落点判一次，只会多拦。
    let physical = Path::new(raw)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
        .then(|| resolve_nearest_existing(&root.cwd.join(raw)))
        .flatten();
    [
        PathFacts::gather_in(&path, root, None).sensitivity(access),
        glob_spelling_sensitivity(&path, metadata, access),
        physical.and_then(|physical| path_sensitivity(&physical, access)),
    ]
    .into_iter()
    .fold(None, merge_sensitivity)
}

fn sensitivity_blocks_read(sensitivity: Option<Sensitivity>, metadata: bool) -> bool {
    match sensitivity {
        None => false,
        // 凭据和 agent state 连名字都算敏感，元数据访问也不例外。
        Some(Sensitivity::Secret) => true,
        // `.git` 的元数据（stat、列目录）不是内容读取；内容访问仍是硬边界。
        Some(Sensitivity::Vcs) => !metadata,
    }
}

/// `access_of` 按拼写给出访问口径：读取看它所在命令能否定位，写入不分。
fn evaluation_is_sensitive(
    word: &WordEvaluation,
    root: PathRoot<'_>,
    metadata: bool,
    access_of: impl Fn(&str) -> Access,
) -> bool {
    sensitivity_blocks_read(
        evaluation_sensitivity(word, root, metadata, access_of),
        metadata,
    )
}

fn evaluation_sensitivity(
    word: &WordEvaluation,
    root: PathRoot<'_>,
    metadata: bool,
    access_of: impl Fn(&str) -> Access,
) -> Option<Sensitivity> {
    match word {
        WordEvaluation::Resolved(path) => {
            path_argument_sensitivity(path, root, metadata, access_of(path))
        }
        WordEvaluation::Partial(spelling) if !spelling.contains('\0') => {
            path_argument_sensitivity(spelling, root, metadata, access_of(spelling))
        }
        WordEvaluation::Partial(spelling) => {
            // 未知片段不能假装成文件系统落点，但已知的敏感分量仍然成立。
            let access = match access_of(spelling) {
                Access::Read => Access::ReadUnlocated,
                other => other,
            };
            let path = Path::new(spelling);
            merge_sensitivity(
                path_sensitivity(path, access),
                glob_spelling_sensitivity(path, metadata, access),
            )
        }
        WordEvaluation::Unknown => None,
    }
}

/// 未展开的 glob 分量能否拼出敏感名字。判定不读文件系统：只看拼写，所以与
/// bash 何时展开无关，也不会因为目录里恰好没有该文件而放行。
fn glob_spelling_sensitivity(path: &Path, metadata: bool, access: Access) -> Option<Sensitivity> {
    let components: Vec<_> = path.components().collect();
    let mut found = None;
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            continue;
        };
        let Some(name) = name.to_str() else {
            continue;
        };
        let last = index + 1 == components.len();
        // 能拼出 `.kloop` 的分量与字面 `.kloop` 同一口径：worktree 豁免；读取时父目录下
        // 的 `.kloop` 能证明在项目里才放行。
        if sensitive::glob_component_may_be_kloop(name) {
            let worktree = matches!(components.get(index + 1), Some(Component::Normal(next))
                if fs_fold(&next.to_string_lossy()) == WORKTREE_SEGMENT);
            let parent: PathBuf = components[..index].iter().collect();
            let project = access == Access::Read
                && kloop_dir_is_elsewhere(&parent.join(sensitive::KLOOP_DIR));
            if !worktree && !project {
                return Some(Sensitivity::Secret);
            }
        }
        match sensitive::glob_component_sensitivity(name, last) {
            Some(Sensitivity::Secret) => return Some(Sensitivity::Secret),
            Some(Sensitivity::Vcs) => found = Some(Sensitivity::Vcs),
            None => {}
        }
    }
    found.filter(|_| !metadata)
}

/// The one exemption to `.kloop` being sensitive wherever it lives:
/// `.kloop/worktrees/<name>` holds checkouts the agent is *supposed* to edit
/// wholesale. Only this exact segment pair is structural — a nested `.kloop`
/// inside the worktree, and every other child of `.kloop`, stays sensitive
/// unless the read gate proves the directory is a project's.
const WORKTREE_SEGMENT: &str = "worktrees";

/// The second structural exemption to `.kloop` being sensitive: a spilled tool
/// result (`…/offload/off-0001.txt`) or a background shell's output
/// (`…/offload/bg-3.out`). These are the model's *own* output — it was handed a
/// head/tail preview and this exact path — so re-reading one discloses nothing a
/// tool would not have returned anyway, while refusing turns every oversized
/// result into a dead end. Nothing else in the store qualifies: the provider
/// credential is in `config.toml` and every project's transcript in `sessions/`,
/// and both stay sensitive.
fn is_spill_file_name(name: &str) -> bool {
    let Some((prefix, rest)) = name.split_once('-') else {
        return false;
    };
    let Some((id, extension)) = rest.rsplit_once('.') else {
        return false;
    };
    // 路径结构可以折叠大小写，Base58 身份不能：`L` 合法，`l` 不合法。
    matches!(
        (fs_fold(prefix).as_ref(), fs_fold(extension).as_ref()),
        ("off", "txt") | ("bg", "out")
    ) && crate::resource_id::is_suffix(id)
}

/// Whether one shell token is exactly such a spill path. Token-wise rather than
/// a substring scan of the whole command, so masking one path never unmasks a
/// different `.kloop` mention sitting beside it. A `..` forfeits the exemption,
/// as it does for worktrees.
fn is_spill_path_token(token: &str) -> bool {
    if token.contains("..") {
        return false;
    }
    let Some((parent, name)) = token.rsplit_once('/') else {
        return false;
    };
    fs_fold(parent).ends_with("/offload") && is_spill_file_name(name)
}

/// Neutralize the structurally exempt `.kloop` mentions token by token, leaving
/// every other mention for the needle scan: a spill token, and each
/// `/.kloop/worktrees/`. A nested `.kloop` later in the same token, or another
/// token, is still screened. A `..` in the token forfeits the worktree
/// exemption — `.kloop/worktrees/../sessions` must not walk out through it.
/// Project `.kloop` paths are not text-level facts; the read gate unmasks them
/// word by word once it has located them ([`mask_project_kloop_words`]).
/// Separators are preserved so the rebuilt string keeps the original shape.
fn mask_exempt_kloop_tokens(command: &str) -> String {
    const SEPARATORS: &[char] = &[
        ' ', '\t', '\n', '\r', '\'', '"', '`', '(', ')', ';', '|', '<', '>', '=', ',', '&', '{',
        '}',
    ];
    const MENTION: &str = "/.kloop/";
    let mask = |token: &str| {
        let spill = is_spill_path_token(token);
        let folded = fs_fold(token);
        let token = folded.as_ref();
        if spill {
            return token.replace(MENTION, "/kloop/");
        }
        if token.contains("..") {
            return token.to_string();
        }
        let mut out = String::with_capacity(token.len());
        let mut rest = token;
        while let Some(index) = rest.find(MENTION) {
            let after = &rest[index + MENTION.len()..];
            let entry = after.split('/').next().unwrap_or_default();
            out.push_str(&rest[..index]);
            out.push_str(if fs_fold(entry) == WORKTREE_SEGMENT {
                "/kloop/"
            } else {
                MENTION
            });
            rest = after;
        }
        out.push_str(rest);
        out
    };
    let mut out = String::with_capacity(command.len());
    let mut token = String::new();
    for ch in command.chars() {
        if SEPARATORS.contains(&ch) {
            out.push_str(&mask(&token));
            token.clear();
            out.push(ch);
        } else {
            token.push(ch);
        }
    }
    out.push_str(&mask(&token));
    out
}

fn raw_mentions_sensitive_path(command: &str) -> bool {
    mentions_sensitive_needle(&mask_exempt_kloop_tokens(command))
}

/// 文本层只认目录拼写：`~/name` 与 `/name/`，`.kloop` 也按名字认。文件名
/// （`.env*`、rc 文件）走路径与 argv 判定；把它们塞进子串扫描会让
/// `echo "add .env to .gitignore"` 这类纯文本也变成敏感读取。
fn mentions_sensitive_needle(command: &str) -> bool {
    sensitive::SECRET_DIRS
        .iter()
        .chain([&sensitive::KLOOP_DIR])
        .any(|dir| command.contains(&format!("~/{dir}")) || command.contains(&format!("/{dir}/")))
}

fn powershell_mentions_sensitive_path(command: &str) -> bool {
    let normalized = mask_exempt_kloop_tokens(&command.replace('\\', "/")).to_lowercase();
    let normalized = normalized.as_str();
    sensitive::SECRET_DIRS
        .iter()
        .copied()
        .chain([sensitive::KLOOP_DIR, sensitive::ENV_PREFIX])
        .any(|needle| {
            normalized.match_indices(needle).any(|(index, _)| {
                let before = normalized[..index].chars().next_back();
                let after = normalized[index + needle.len()..].chars().next();
                let boundary = |character: Option<char>| {
                    character.is_none_or(|character| {
                        character == '/'
                            || character.is_whitespace()
                            || matches!(
                                character,
                                '\'' | '"'
                                    | '`'
                                    | '('
                                    | ')'
                                    | '['
                                    | ']'
                                    | '{'
                                    | '}'
                                    | '='
                                    | ':'
                                    | ';'
                                    | ','
                            )
                    })
                };
                boundary(before) && (needle == sensitive::ENV_PREFIX || boundary(after))
            })
        })
}

/// 递归搜索会读出根下所有文件的内容：命令是否真的递归、以及根里有没有凭据名，
/// 两件事都要问清楚。递归开关走命令自己的选项簇解析（`-rn`、`-d recurse`、
/// `-uu`、`-.`），根下名单与敏感判定共用 [`sensitive`]。
fn recursive_search_covers_sensitive_path(argv: &[String], cwd: &Path) -> bool {
    if !argv_roles::search_is_recursive(argv) {
        return false;
    }
    let roots: Option<Vec<PathBuf>> = argv_roles::search_roots(argv).map(|paths| {
        paths
            .iter()
            .map(|path| crate::paths::lexically_normalize(cwd, Path::new(path)))
            .collect()
    });
    match roots {
        // 角色表说没有路径参数：grep/rg 在 cwd 下递归。
        Some(paths) if paths.is_empty() => recursive_root_is_sensitive(cwd),
        // 明确给了路径：只读这些根。给了普通文件就不是目录遍历，不能拿 cwd 顶替。
        Some(paths) => paths
            .iter()
            .filter(|path| path.is_dir())
            .any(|root| recursive_root_is_sensitive(root)),
        // 选项簇解析失败时角色不明：能认出目录参数的按根检查，认不出时按可能读
        // cwd 处理（保守方向）。
        None => {
            let roots: Vec<PathBuf> = argv[1..]
                .iter()
                .filter(|arg| !arg.starts_with('-'))
                .map(|arg| crate::paths::lexically_normalize(cwd, Path::new(arg)))
                .filter(|path| path.is_dir())
                .collect();
            if roots.is_empty() {
                recursive_root_is_sensitive(cwd)
            } else {
                roots.iter().any(|root| recursive_root_is_sensitive(root))
            }
        }
    }
}

fn recursive_root_is_sensitive(root: &Path) -> bool {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if path_sensitivity(&root, Access::Read).is_some() {
        return true;
    }
    // 子项检查只看一层；根在私有状态根之上时（`grep -r … /Users`）按位置补上。
    if private_state_roots()
        .iter()
        .any(|state| starts_with_folded(state, &root))
    {
        return true;
    }
    // `.git` 不在名单里：仓库内 `grep -r` 是日常操作，而 `.git` 的内容访问
    // 已由路径参数判定兜底。`.kloop` 子目录能证明在项目里（用过 worktree 的仓库）
    // 就放行。
    std::fs::read_dir(&root).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return true;
            };
            sensitive::name_is_secret(name)
                || (fs_fold(name) == sensitive::KLOOP_DIR && !kloop_dir_is_elsewhere(&entry.path()))
        })
    })
}

/// argv 与重定向共用求值器；不确定的写效果必须保留给 deny/ask。
fn write_targets(
    facts: &BashFacts,
    root: PathRoot<'_>,
    execution: ExecutionContext<'_>,
) -> Vec<WriteTarget> {
    let home = execution.shell_home();
    let write_target = |target: WordEvaluation, cwd_unknown: bool| match target {
        WordEvaluation::Resolved(path) if path == "/dev/null" => None,
        WordEvaluation::Resolved(path) if !cwd_unknown || Path::new(&path).is_absolute() => Some(
            WriteTarget::Resolved(PathFacts::gather_in(Path::new(&path), root, None)),
        ),
        WordEvaluation::Resolved(path) => Some(WriteTarget::Partial {
            sensitivity: evaluation_sensitivity(
                &WordEvaluation::Partial(path),
                root,
                false,
                |_| Access::Write,
            ),
            value_unknown: false,
        }),
        WordEvaluation::Partial(_) => Some(WriteTarget::Partial {
            sensitivity: evaluation_sensitivity(&target, root, false, |_| Access::Write),
            value_unknown: true,
        }),
        WordEvaluation::Unknown => Some(WriteTarget::Partial {
            sensitivity: None,
            value_unknown: true,
        }),
    };
    let mut writes: Vec<_> = facts
        .redirects
        .iter()
        .filter(|redirect| redirect.direction == Direction::Write)
        .filter_map(|redirect| {
            let home = home.as_deref().filter(|_| !redirect.context.home_unknown);
            let value = redirect.syntax.evaluate(home);
            let value = if redirect_equals_path_is_unresolved(redirect, &value, execution) {
                WordEvaluation::Unknown
            } else {
                value
            };
            write_target(value, /*cwd_unknown*/ redirect.context.cwd_unknown)
        })
        .collect();
    for command in &facts.commands {
        let words =
            command.evaluate_words(home.as_deref().filter(|_| !command.context.home_unknown));
        let argv = placeholder_argv(&words);
        let wrappers = analyze_wrappers(&argv);
        if !wrappers.complete || wrappers.rewrites_wrapper() {
            continue;
        }
        let Some(paths) = argv_roles::path_arguments(wrappers.argv) else {
            continue;
        };
        let prefix_len = argv.len() - wrappers.argv.len();
        for path in paths.into_iter().filter(|path| path.access.writes()) {
            // 改写后的子命令已有自己的词事实，不能再把原始 marker 当真实输出。
            if wrappers.arguments_unknown && wrappers.rewrites_argument(path.value) {
                continue;
            }
            let index = prefix_len + path.index;
            let value = if equals_path_is_unresolved(
                &command.words[index].syntax,
                &argv[index],
                &command.context,
                execution,
            ) {
                WordEvaluation::Unknown
            } else if path.value.contains('\0') {
                WordEvaluation::Partial(path.value.into())
            } else {
                WordEvaluation::Resolved(path.value.into())
            };
            if let Some(target) = write_target(
                value,
                /*cwd_unknown*/ command.context.cwd_unknown || wrappers.cwd_unknown,
            ) {
                writes.push(target);
            }
        }
    }
    if !facts.reliable {
        // 达到解析界限时不能用空效果列表证明“不写文件”。
        writes.push(WriteTarget::Unknown);
    }
    writes
}

/// 纯流设备：写进去没有持久副作用，不按敏感目标处理。
fn is_stream_device(path: &Path) -> bool {
    matches!(
        path.to_str(),
        Some("/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty")
    )
}

/// `canonical` 是临时根的真实落点，`entries` 记录解析时必须存在的目录项。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ScratchRoot {
    pub(super) canonical: PathBuf,
    pub(super) entries: Vec<PathBuf>,
}

/// 临时目录：`/tmp` 与 `$TMPDIR`，也就是沙箱给的两个临时可写根。`$TMPDIR` 被设成 `/`、家目录或
/// 它的祖先时不算临时目录，免得一个错配的环境变量把整个家目录都当成可随手删的地方。只在 Unix 上认。
fn scratch_roots() -> Vec<ScratchRoot> {
    if !cfg!(unix) {
        return Vec::new();
    }
    let home = std::env::home_dir().and_then(|home| std::fs::canonicalize(home).ok());
    scratch_roots_from(
        &[PathBuf::from("/tmp"), std::env::temp_dir()],
        home.as_deref(),
    )
}

pub(super) fn scratch_roots_from(candidates: &[PathBuf], home: Option<&Path>) -> Vec<ScratchRoot> {
    let mut roots: Vec<ScratchRoot> = Vec::new();
    for candidate in candidates {
        let Ok(canonical) = std::fs::canonicalize(candidate) else {
            continue;
        };
        let too_wide =
            canonical.parent().is_none() || home.is_some_and(|home| home.starts_with(&canonical));
        if too_wide {
            continue;
        }
        let Some(entries) = scratch_path_entries(candidate) else {
            return Vec::new();
        };
        let index = match roots.iter().position(|root| root.canonical == canonical) {
            Some(index) => index,
            None => {
                roots.push(ScratchRoot {
                    entries: vec![canonical.clone()],
                    canonical,
                });
                roots.len() - 1
            }
        };
        for entry in entries {
            if !roots[index].entries.contains(&entry) {
                roots[index].entries.push(entry);
            }
        }
    }
    roots
}

/// 按原路径逐个查找前缀，再查找链接目标的前缀。先物理解析父目录才能定位链接本身，
/// 包括后面还会经过 `..` 或继续走另一个链接的目录项。
fn scratch_path_entries(path: &Path) -> Option<Vec<PathBuf>> {
    let mut entries = Vec::new();
    let mut pending = vec![std::path::absolute(path).ok()?];
    while let Some(path) = pending.pop() {
        for prefix in path
            .ancestors()
            .filter(|prefix| prefix.file_name().is_some())
        {
            let entry = physical_entry(prefix)?;
            if entries.contains(&entry) {
                continue;
            }
            if std::fs::symlink_metadata(&entry).ok()?.is_symlink() {
                pending.push(entry.parent()?.join(std::fs::read_link(&entry).ok()?));
            }
            entries.push(entry);
        }
    }
    Some(entries)
}

fn physical_entry(path: &Path) -> Option<PathBuf> {
    Some(
        std::fs::canonicalize(path.parent()?)
            .ok()?
            .join(path.file_name()?),
    )
}

/// 一个 `rm` 操作数是否只是临时目录里的东西：字面绝对路径（不含未知片段、glob 与花括号），
/// 解析后严格落在某个临时根之内，既不在工作区里，也不是工作区或某个临时根的祖先（工作区在
/// 临时目录里、`$TMPDIR` 嵌在 `/tmp` 下时，递归删上级目录会把它们一起删掉），也不是敏感路径。
/// 解析失败（断链、权限错误、缺失部分里有 `..`）一律不算。
pub(super) fn operand_is_scratch(raw: &str, root: PathRoot<'_>, roots: &[ScratchRoot]) -> bool {
    if raw.contains(['\0', '*', '?', '[', '{']) || !Path::new(raw).is_absolute() {
        return false;
    }
    let facts = PathFacts::gather_in(Path::new(raw), root, None);
    let holds_workspace =
        root.canonical.starts_with(&facts.normalized) || root.cwd.starts_with(&facts.original);
    let entry = physical_entry(Path::new(raw));
    let holds_scratch_root = roots
        .iter()
        .flat_map(|scratch| &scratch.entries)
        .any(|required| {
            required.starts_with(&facts.normalized)
                || required.starts_with(&facts.original)
                || entry
                    .as_ref()
                    .is_some_and(|entry| required.starts_with(entry))
        });
    facts.resolved
        && !facts.inside_cwd
        && !facts.original.starts_with(root.cwd)
        && !holds_workspace
        && !holds_scratch_root
        && facts.sensitivity(Access::Write).is_none()
        && roots
            .iter()
            .any(|scratch| facts.normalized.starts_with(&scratch.canonical))
}

/// Canonical spelling of a working directory, with the lexical fallback every
/// path judgment already used when the directory cannot be resolved.
pub(super) fn canonical_cwd(cwd: &Path) -> PathBuf {
    std::fs::canonicalize(cwd)
        .unwrap_or_else(|_| crate::paths::lexically_normalize(Path::new("/"), cwd))
}

impl PathFacts {
    #[cfg(all(test, unix))]
    pub(super) fn gather(raw: &Path, cwd: &Path) -> Self {
        Self::gather_with_resolved(raw, cwd, None)
    }

    pub(super) fn gather_with_resolved(
        raw: &Path,
        cwd: &Path,
        resolved_path: Option<&Path>,
    ) -> Self {
        let canonical = canonical_cwd(cwd);
        Self::gather_in(
            raw,
            PathRoot {
                cwd,
                canonical: &canonical,
            },
            resolved_path,
        )
    }

    /// The form every caller inside one call uses: the cwd was canonicalised
    /// once by [`CallFacts`], not once per argument.
    pub(super) fn gather_in(raw: &Path, root: PathRoot<'_>, resolved_path: Option<&Path>) -> Self {
        let cwd = root.cwd;
        let original = crate::paths::lexically_normalize(cwd, raw);
        let canonical_cwd = root.canonical;
        let target = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            cwd.join(raw)
        };
        let resolved = resolved_path
            .map(Path::to_path_buf)
            .or_else(|| resolve_nearest_existing(&target));
        let normalized = resolved.clone().unwrap_or_else(|| original.clone());
        let relative = resolved
            .as_ref()
            .and_then(|path| path.strip_prefix(canonical_cwd).ok())
            .map(Path::to_path_buf);
        let original_relative = original.strip_prefix(cwd).ok().map(Path::to_path_buf);
        let deny_alias = resolved
            .is_none()
            .then(|| resolve_nearest_existing_loose(&original))
            .flatten();
        let deny_alias_relative = deny_alias
            .as_ref()
            .and_then(|path| path.strip_prefix(canonical_cwd).ok())
            .map(Path::to_path_buf);
        let inside_cwd = relative.is_some();
        PathFacts {
            normalized,
            relative,
            original,
            original_relative,
            resolved: resolved.is_some(),
            deny_alias,
            deny_alias_relative,
            inside_cwd,
        }
    }

    /// 原拼写与规范目标任一落在名单里即算；`access` 只影响 `.kloop` 下的条目。
    pub(super) fn sensitivity(&self, access: Access) -> Option<Sensitivity> {
        merge_sensitivity(
            path_sensitivity(&self.original, access),
            path_sensitivity(&self.normalized, access),
        )
    }
}

/// Whether a normalized path ends in `offload/<spill file>` — the structural
/// form of [`is_spill_file_name`], for callers that already have components.
fn path_tail_is_spill(normalized: &Path) -> bool {
    let Some(name) = normalized.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !is_spill_file_name(name) {
        return false;
    }
    normalized
        .parent()
        .and_then(Path::file_name)
        .and_then(|parent| parent.to_str())
        .is_some_and(|parent| fs_fold(parent) == "offload")
}

fn merge_sensitivity(a: Option<Sensitivity>, b: Option<Sensitivity>) -> Option<Sensitivity> {
    if a == Some(Sensitivity::Secret) || b == Some(Sensitivity::Secret) {
        Some(Sensitivity::Secret)
    } else {
        a.or(b)
    }
}

/// Paths where a write is privilege escalation, not editing (VCS internals,
/// kloop's own state, key material, shell/git rc files) and their read
/// classification: `Vcs` allows metadata access, `Secret` does not.
/// `Secret` wins over `Vcs`: a path that reaches both a repository and a
/// credential store is a secret path for every access kind. A `.kloop` the read
/// gate can place outside the private state root is a project's and passes
/// whole; a `.kloop` or credential name nested inside it is judged again.
fn path_sensitivity(normalized: &Path, access: Access) -> Option<Sensitivity> {
    // Callers normalize first, but the exemptions below must not depend on that:
    // `.kloop/worktrees/../sessions` is only a worktree path if you stop reading
    // at the second segment. A `..` anywhere forfeits them entirely.
    let traversal = normalized
        .components()
        .any(|comp| matches!(comp, Component::ParentDir));
    let mut found = None;
    let mut prefix = PathBuf::new();
    let mut components = normalized.components().peekable();
    while let Some(comp) = components.next() {
        prefix.push(comp);
        let Component::Normal(name) = comp else {
            continue;
        };
        let Some(name) = name.to_str() else {
            return Some(Sensitivity::Secret); // non-UTF8 path: refuse to vouch
        };
        let folded = fs_fold(name);
        let name = folded.as_ref();
        let is_last = components.peek().is_none();
        if name == sensitive::KLOOP_DIR {
            // Skipping the `.kloop` segment (rather than returning false) keeps
            // the scan running over the rest, so a nested `.kloop` further down
            // still trips.
            let worktree = components.peek().is_some_and(|next| {
                matches!(next, Component::Normal(next)
                    if fs_fold(&next.to_string_lossy()) == WORKTREE_SEGMENT)
            });
            // The spill exemption reads the *tail* rather than the next segment,
            // because the store partitions by project between the two
            // (`.kloop/projects/v1/<id>/offload/off-0001.txt`).
            let exempt = !traversal && (worktree || path_tail_is_spill(normalized));
            let project = access == Access::Read && !traversal && kloop_dir_is_elsewhere(&prefix);
            if exempt || project {
                continue;
            }
            return Some(Sensitivity::Secret);
        }
        if name == sensitive::VCS_DIR {
            found = Some(Sensitivity::Vcs);
            continue;
        }
        if sensitive::dir_name_is_secret(name) {
            return Some(Sensitivity::Secret);
        }
        if is_last && sensitive::file_name_is_secret(name) {
            return Some(Sensitivity::Secret);
        }
    }
    found
}

/// Whether a content read of `path` would hit the sensitive-read hard block.
/// Instruction discovery calls this for project/local files and their imports,
/// so an `@import` cannot pull credential files, key material or VCS internals
/// past the same gate `read_file` enforces. Global instruction files are the
/// user's own configuration and keep their old "import from anywhere" rule.
pub(crate) fn path_is_sensitive_read(path: &Path) -> bool {
    matches!(
        path_sensitivity(path, Access::Read),
        Some(Sensitivity::Secret | Sensitivity::Vcs)
    )
}

/// 这个 `.kloop` 目录能否证明不是私有状态根：真实存在，且与 `~/.kloop` 不是同一个
/// 文件（按 dev+inode 比，firmlink、bind mount 也认得出）。证明不了按状态根处理。
fn kloop_dir_is_elsewhere(dir: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(dir) else {
        return false;
    };
    if !metadata.is_dir() {
        return false;
    }
    let roots = private_state_roots();
    let Some(root) = roots.first() else {
        return false;
    };
    let spelled = roots.iter().any(|root| {
        dir.components().count() == root.components().count() && starts_with_folded(dir, root)
    });
    !spelled && !same_file(dir, &metadata, root)
}

#[cfg(unix)]
fn same_file(_: &Path, metadata: &std::fs::Metadata, other: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(other)
        .is_ok_and(|other| metadata.dev() == other.dev() && metadata.ino() == other.ino())
}

#[cfg(not(unix))]
fn same_file(path: &Path, _: &std::fs::Metadata, other: &Path) -> bool {
    match (std::fs::canonicalize(path), std::fs::canonicalize(other)) {
        (Ok(path), Ok(other)) => path == other,
        _ => false,
    }
}

/// 私有状态根 `~/.kloop` 的字面与规范两种拼写。与 CLI 的 `private_state_root`
/// 同源（进程的 home），不是工具 shell 的 `HOME`。
fn private_state_roots() -> Vec<PathBuf> {
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    let root = home.join(sensitive::KLOOP_DIR);
    let canonical = resolve_nearest_existing(&root).filter(|canonical| *canonical != root);
    std::iter::once(root).chain(canonical).collect()
}

/// 按文件系统的大小写口径逐分量比较前缀。
fn starts_with_folded(path: &Path, base: &Path) -> bool {
    let mut path = path.components();
    base.components().all(|base| {
        path.next().is_some_and(|part| {
            fs_fold(&part.as_os_str().to_string_lossy())
                == fs_fold(&base.as_os_str().to_string_lossy())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_ids_are_checked_before_case_folding() {
        for name in ["off-aL23456789Z.txt", "bg-aL23456789Z.out"] {
            let path = format!("/home/u/.kloop/projects/v1/p1_test/offload/{name}");
            assert_eq!(
                (
                    raw_mentions_sensitive_path(&format!("tail -45 {path}")),
                    path_sensitivity(Path::new(&path), Access::ReadUnlocated),
                    powershell_mentions_sensitive_path(&format!("Get-Content {path}")),
                ),
                (false, None, false),
                "{path}"
            );
        }
    }

    #[test]
    fn spill_token_exemptions_keep_sensitive_neighbors_blocked() {
        let spill = "/home/u/.kloop/projects/v1/p1_test/offload/bg-aL23456789Z.out";
        for path in [
            "/home/u/.kloop/config.toml",
            "/home/u/.kloop/projects/v1/p1_test/sessions/session.jsonl",
            "/home/u/.kloop/projects/v1/p1_test/offload/bg-al23456789Z.out",
            "/home/u/.kloop/projects/v1/p1_test/offload/bg-aL234567890.out",
            "/home/u/.kloop/projects/v1/p1_test/offload/../../../config.toml",
        ] {
            assert_eq!(
                (
                    raw_mentions_sensitive_path(&format!("cat {spill} {path}")),
                    powershell_mentions_sensitive_path(&format!("Get-Content {spill}, {path}")),
                ),
                (true, true),
                "{path}"
            );
        }
    }

    #[test]
    fn plan239_partial_commands_keep_sensitive_reads() {
        let call = CallFacts::gather(
            "bash",
            &serde_json::json!({"command": "echo $VALUE; cat .env"}),
            Path::new("/workspace"),
            None,
        );
        assert!(call.sensitive_read);
    }

    #[test]
    fn plan239_partial_commands_keep_hazards() {
        let call = CallFacts::gather(
            "bash",
            &serde_json::json!({"command": "echo $VALUE; rm -rf build"}),
            Path::new("/workspace"),
            None,
        );
        assert_eq!(
            call.hazard("bash").map(|hazard| hazard.tag),
            Some("destructive")
        );
    }

    #[test]
    fn plan239_literal_probe_passes_sensitive_gate() {
        let home = std::env::temp_dir().join("kloop-plan239-facts-home");
        std::fs::create_dir_all(&home).unwrap();
        let policy = crate::sandbox::SandboxPolicy::workspace(&home, &[], false)
            .with_credential_roots(&home);
        let call = CallFacts::gather_with_execution(
            "bash",
            &serde_json::json!({"command": "cat > /tmp/probe.rs <<'EOF'\nlet path = \"~/.ssh/id_rsa\";\nEOF\ncargo run"}),
            Path::new("/workspace"),
            None,
            ExecutionContext::sandboxed(Some(&policy)),
            None,
        );
        assert_eq!(call.sensitive_read, !cfg!(target_os = "macos"));
    }

    /// Plan 266: the facts dispatch parsed once must answer exactly like a
    /// fresh parse, and a command with no credential needle cannot need
    /// protection at all (the fast path).
    #[test]
    fn plan266_shared_facts_answer_like_a_fresh_parse() {
        let home = std::env::temp_dir().join("kloop-plan266-facts-home");
        std::fs::create_dir_all(&home).unwrap();
        let policy = crate::sandbox::SandboxPolicy::workspace(&home, &[], false)
            .with_credential_roots(&home);
        let execution = ExecutionContext::sandboxed(Some(&policy));
        for command in [
            "echo hi",
            "grep -rn KEY .",
            "cat /tmp/x",
            "cat > /tmp/probe.rs <<'EOF'\nlet path = \"~/.ssh/id_rsa\";\nEOF\ncargo run",
            "cat ~/.ssh/id_rsa",
        ] {
            let facts = analyze_bash_facts(command);
            assert_eq!(
                bash_protection_requirement(
                    command,
                    Path::new("/workspace"),
                    execution,
                    Some(&facts)
                ),
                bash_protection_requirement(command, Path::new("/workspace"), execution, None),
                "{command}"
            );
            if !raw_mentions_sensitive_path(command) {
                assert_eq!(
                    bash_protection_requirement(
                        command,
                        Path::new("/workspace"),
                        execution,
                        Some(&facts)
                    ),
                    Ok(false),
                    "{command}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(home);
    }

    /// The string layer is the only screen left for a command too opaque to
    /// parse into argv, so its exemption must not become a traversal hole.
    #[test]
    fn raw_command_exemption_covers_worktrees_but_never_a_traversal() {
        assert!(!raw_mentions_sensitive_path(
            "cat /w/proj/.kloop/worktrees/wt/src/main.rs"
        ));
        assert!(raw_mentions_sensitive_path(
            "cat /w/proj/.kloop/sessions/x.jsonl"
        ));
        assert!(raw_mentions_sensitive_path(
            "cat /w/proj/.kloop/worktrees/../sessions/x.jsonl"
        ));
        // The rest of an exempted command is still screened.
        assert!(raw_mentions_sensitive_path(
            "cp /w/proj/.kloop/worktrees/wt/a ~/.ssh/authorized_keys"
        ));
        assert!(powershell_mentions_sensitive_path(
            "Get-Content /w/proj/.kloop/sessions/x.jsonl"
        ));
        assert!(!powershell_mentions_sensitive_path(
            "Get-Content /w/proj/.kloop/worktrees/wt/src/main.rs"
        ));
    }

    #[test]
    fn sensitive_path_detection_is_component_based() {
        let s = |p: &str| path_sensitivity(Path::new(p), Access::Write).is_some();
        assert!(s("/w/proj/.git/hooks/pre-commit"));
        assert!(s("/w/proj/.git"));
        assert!(s("/w/proj/.kloop/sessions/x.jsonl"));
        assert!(s("/home/u/.bashrc"));
        assert!(s("/w/proj/.env.production"));
        assert!(s("/home/u/.ssh/id_rsa"));

        assert!(!s("/w/proj/src/main.rs"));
        // A managed worktree is a checkout the agent edits wholesale: the one
        // exempt segment pair. Everything else under `.kloop` stays sensitive,
        // including a nested `.kloop` inside the worktree and a traversal that
        // re-enters kloop's own state through the exemption.
        let tree = format!("/w/proj/{}/wt", crate::worktree::WORKTREES_DIR);
        assert!(!s(&format!("{tree}/src/main.rs")));
        assert!(s(&format!("{tree}/.kloop/config.toml")), "nested state");
        assert!(s("/w/proj/.kloop/worktrees/../sessions/x.jsonl"));
        assert!(
            s("/w/proj/.kloop/worktreesx/src/main.rs"),
            "prefix ≠ segment"
        );
        assert!(!s("/w/proj/git/readme.md"), "git dir ≠ .git dir");
        assert!(!s("/w/proj/environment.rs"), ".env prefix is filename-only");
    }

    /// 读取时能证明不是私有状态根的 `.kloop`（项目里的）整个放行；证明不了的、状态根
    /// 本身、落点不可信的拼写都按名字算。写入不分位置，只豁免 worktree。
    #[test]
    fn project_kloop_reads_pass_only_when_placed() {
        let project = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan271-project-").expect("fresh id"));
        std::fs::create_dir_all(project.join(".kloop/rules")).unwrap();
        let home = std::env::home_dir().expect("home");
        let read = |path: &Path| path_sensitivity(path, Access::Read);
        let secret = Some(Sensitivity::Secret);

        assert_eq!(read(&project.join(".kloop/rules/style.md")), None);
        assert_eq!(read(&project.join(".kloop/config.toml")), None);
        assert_eq!(read(&project.join(".kloop")), None);
        // 项目 `.kloop` 里的凭据名、嵌套的 `.kloop` 照旧再判。
        assert_eq!(read(&project.join(".kloop/rules/.env")), secret);
        assert_eq!(
            read(&project.join(".kloop/rules/.kloop/config.toml")),
            secret
        );
        for path in [
            home.join(".kloop/config.toml"),
            home.join(".kloop/skills/x/SKILL.md"),
            home.join(".kloop"),
            // 不存在的目录无从证明。
            PathBuf::from("/w/proj/.kloop/rules/style.md"),
        ] {
            assert_eq!(read(&path), secret, "{}", path.display());
        }
        assert_eq!(
            read(&home.join(".KLOOP/config.toml")).is_some(),
            FS_FOLDS_CASE
        );
        let rules = project.join(".kloop/rules/style.md");
        assert_eq!(path_sensitivity(&rules, Access::ReadUnlocated), secret);
        assert_eq!(path_sensitivity(&rules, Access::Write), secret);
        assert_eq!(
            path_sensitivity(&project.join(".kloop/worktrees/wt/x"), Access::Write),
            None
        );

        let glob = |path: &Path, access| glob_spelling_sensitivity(path, false, access);
        assert_eq!(glob(&project.join(".k*/rules/x"), Access::Read), None);
        assert_eq!(glob(&project.join(".k*/rules/x"), Access::Write), secret);
        assert_eq!(glob(&home.join(".k*/skills"), Access::Read), secret);
        assert_eq!(glob(Path::new("/w/proj/.k*/rules"), Access::Read), secret);
        let _ = std::fs::remove_dir_all(&project);
    }

    /// 别名落回私有状态根时照拦：规范路径与文件身份都指向它。
    #[cfg(unix)]
    #[test]
    fn aliases_of_the_private_state_root_stay_secret() {
        let home = std::env::home_dir().expect("home");
        let root = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan271-alias-").expect("fresh id"));
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&home, root.join("h")).unwrap();
        let facts = PathFacts::gather(&root.join("h/.kloop/config.toml"), &root);
        assert_eq!(facts.sensitivity(Access::Read), Some(Sensitivity::Secret));
        assert!(!kloop_dir_is_elsewhere(&root.join("h/.kloop")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 词法归一化先消掉 `..`，可能跨过符号链接；Bash 拼写再按物理落点判一次。
    #[cfg(unix)]
    #[test]
    fn traversal_through_a_symlink_is_judged_physically() {
        let root = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan271-traversal-").expect("fresh id"));
        std::fs::create_dir_all(root.join("vault/.ssh/keys")).unwrap();
        std::fs::write(root.join("vault/.ssh/id_rsa"), "key").unwrap();
        std::os::unix::fs::symlink(root.join("vault/.ssh/keys"), root.join("kx")).unwrap();
        let raw = root.join("kx/../id_rsa");
        let raw = raw.to_str().unwrap();
        assert!(path_argument_is_sensitive(raw, &root, false, Access::Read));
        // `..` 本身也让拼写失去定位。
        assert_eq!(Placement::Trusted.access(raw), Access::ReadUnlocated);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 递归根下的 `.kloop` 子目录能证明在项目里就放行；根包住私有状态根时照拦。
    #[test]
    fn recursive_roots_place_their_kloop() {
        let root = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan271-recursive-").expect("fresh id"));
        std::fs::create_dir_all(root.join(".kloop/worktrees")).unwrap();
        std::fs::write(root.join(".kloop/config.toml"), "x").unwrap();
        let search = |target: &Path| {
            let argv = [
                "grep".to_string(),
                "-rn".into(),
                "KEY".into(),
                target.display().to_string(),
            ];
            recursive_search_covers_sensitive_path(&argv, &root)
        };
        assert!(!search(&root));
        assert!(!search(&root.join(".kloop")));
        let home = std::env::home_dir().expect("home");
        assert!(search(&home));
        assert!(search(home.parent().expect("home has a parent")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 名单只有一份：同一组名字在文本扫描、路径判定、递归搜索与沙箱凭据根里
    /// 给出相同答案。递归搜索漏掉 `.env*` 就是名单分家的结果。
    #[test]
    fn sensitive_names_agree_across_every_caller() {
        let scopes = [Access::Read, Access::Write];
        for name in sensitive::SECRET_DIRS {
            for scope in scopes {
                assert!(
                    path_sensitivity(&Path::new("/w/proj").join(name).join("x"), scope).is_some(),
                    "{name}"
                );
            }
            assert!(mentions_sensitive_needle(&format!("~/{name}")), "{name}");
            assert!(
                powershell_mentions_sensitive_path(&format!(r"C:\Users\u\{name}")),
                "{name}"
            );
            let root = std::env::temp_dir()
                .join(crate::resource_id::fresh("kloop-plan243-names-").expect("fresh id"));
            std::fs::create_dir_all(root.join(name)).unwrap();
            let argv = [
                "grep".to_string(),
                "-rn".into(),
                "KEY".into(),
                root.display().to_string(),
            ];
            assert!(
                recursive_search_covers_sensitive_path(&argv, &root),
                "{name}"
            );
            let _ = std::fs::remove_dir_all(&root);
        }
        for name in sensitive::SECRET_FILES
            .iter()
            .copied()
            .chain([sensitive::ENV_PREFIX])
        {
            for scope in scopes {
                assert!(
                    path_sensitivity(&Path::new("/w/proj").join(name), scope).is_some(),
                    "{name}"
                );
            }
        }
        let root = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan243-env-").expect("fresh id"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".env"), "KEY=x").unwrap();
        let argv = [
            "grep".to_string(),
            "-rn".into(),
            "KEY".into(),
            root.display().to_string(),
        ];
        assert!(
            recursive_search_covers_sensitive_path(&argv, &root),
            "recursive search must see .env* like the path check does"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// glob 拼写不访问文件系统：能拼出敏感名字才拦，拼不出就照旧放行。
    #[test]
    fn glob_spellings_are_screened_without_touching_the_filesystem() {
        let cwd = Path::new("/w/proj");
        let read = |raw: &str| path_argument_is_sensitive(raw, cwd, false, Access::Read);
        assert!(read(".en?"));
        assert!(read("./.gi?/config"));
        assert!(read("~/.s*/id_rsa"));
        assert!(!read(".c*"));
        assert!(!read("*.env"));
        // 长度与字符类都要与 `.env*` 真正有交集，不能只看字面前缀。
        assert!(!read(".??"));
        assert!(!read(".e[ab]*"));
    }

    /// 指定了普通文件就只读那个文件；不能因为“根里没有目录”退回 cwd。
    #[test]
    fn explicit_file_roots_do_not_fall_back_to_cwd() {
        let root = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan243-file-root-").expect("fresh id"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".env"), "KEY=x").unwrap();
        std::fs::write(root.join("notes.txt"), "KEY").unwrap();
        let file = ["grep", "-rn", "KEY", "notes.txt"].map(str::to_string);
        assert!(
            !recursive_search_covers_sensitive_path(&file, &root),
            "`grep -rn KEY notes.txt` never reads the cwd's .env"
        );
        let no_root = ["grep", "-rn", "KEY"].map(str::to_string);
        assert!(
            recursive_search_covers_sensitive_path(&no_root, &root),
            "no explicit path searches cwd"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 选项读取的文件（`-f patterns.txt`）不是搜索根：没有位置参数时仍搜 cwd。
    #[test]
    fn pattern_files_are_not_search_roots() {
        let root = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan243-pattern-file-").expect("fresh id"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".env"), "KEY=x").unwrap();
        std::fs::write(root.join("patterns.txt"), "KEY").unwrap();
        std::fs::write(root.join("notes.txt"), "KEY").unwrap();
        let pattern_only = ["rg", "-uu", "-f", "patterns.txt"].map(str::to_string);
        assert!(
            recursive_search_covers_sensitive_path(&pattern_only, &root),
            "`rg -uu -f patterns.txt` still searches the cwd"
        );
        let explicit_file = ["rg", "-uu", "-f", "patterns.txt", "notes.txt"].map(str::to_string);
        assert!(
            !recursive_search_covers_sensitive_path(&explicit_file, &root),
            "an explicit file root reads only that file"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 动态词按 shell 规则还原后再查名字：`cat "$PWD/.env"` 仍是读取。
    #[test]
    fn dynamic_words_are_checked_after_unquoting() {
        let call = CallFacts::gather(
            "bash",
            &serde_json::json!({ "command": "cat \"$PWD/.env\"" }),
            Path::new("/workspace"),
            None,
        );
        assert!(call.sensitive_read);
    }

    /// 动态纯文本参数不是读取：echo/printf 的参数角色豁免对 Unknown 词同样成立。
    #[test]
    fn text_arguments_stay_text_when_dynamic() {
        let call = CallFacts::gather(
            "bash",
            &serde_json::json!({ "command": "echo \"$PWD/.env\"" }),
            Path::new("/workspace"),
            None,
        );
        assert!(!call.sensitive_read);
    }

    /// 静态拼不出落点的写目标，至少按名字过一遍敏感名单。
    #[test]
    fn dynamic_write_targets_are_screened_by_name() {
        let hazard = |command: &str| {
            CallFacts::gather(
                "bash",
                &serde_json::json!({ "command": command }),
                Path::new("/workspace"),
                None,
            )
            .hazard("bash")
            .map(|hazard| hazard.tag)
        };
        assert_eq!(
            hazard("echo x > \"$DIR/.bashrc\""),
            Some("sensitive redirect path")
        );
        assert_eq!(hazard("echo x > \"$DIR/out.json\""), None);
    }

    /// `..` 必须穿过符号链接再回退；词法消掉 `logs/la/..` 会把外面的落点
    /// 伪装成 cwd 内。
    #[cfg(unix)]
    #[test]
    fn plan245_symlink_parent_then_dotdot_uses_the_physical_target() {
        let base = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan245-symlink-").expect("fresh id"));
        let repo = base.join("repo");
        let home = base.join("home");
        std::fs::create_dir_all(repo.join("logs")).unwrap();
        std::fs::create_dir_all(home.join("Library")).unwrap();
        std::fs::create_dir_all(home.join("LaunchAgents")).unwrap();
        let repo = std::fs::canonicalize(repo).unwrap();
        let home = std::fs::canonicalize(home).unwrap();
        std::os::unix::fs::symlink(home.join("Library"), repo.join("logs/la")).unwrap();

        let facts = PathFacts::gather(Path::new("logs/la/../LaunchAgents/x.plist"), &repo);
        assert!(facts.resolved);
        assert_eq!(facts.normalized, home.join("LaunchAgents/x.plist"));
        assert!(!facts.inside_cwd);
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// 断链不能退到父目录继续 canonicalize；没有物理落点就不生成可靠的相对目标。
    #[cfg(unix)]
    #[test]
    fn plan245_broken_symlink_has_no_trusted_target() {
        let base = std::env::temp_dir()
            .join(crate::resource_id::fresh("kloop-plan245-broken-").expect("fresh id"));
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("logs")).unwrap();
        let repo = std::fs::canonicalize(repo).unwrap();
        std::os::unix::fs::symlink(base.join("missing"), repo.join("logs/broken")).unwrap();

        for raw in ["logs/broken", "logs/broken/../x"] {
            let facts = PathFacts::gather(Path::new(raw), &repo);
            assert!(!facts.resolved, "{raw}");
            assert!(!facts.inside_cwd, "{raw}");
            assert_eq!(facts.relative, None, "{raw}");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn plan325_cd_relative_recursive_search_is_not_readonly() {
        for (script, readonly) in [
            ("cd sub && grep -r needle .", false),
            ("cd ~ && grep -r password .", false),
            ("cd sub && grep -r needle", false),
            ("cd sub && grep -r needle /abs/path", true),
            ("grep -r needle .", true),
            ("cd sub && cat file.txt", true),
        ] {
            let facts = crate::shell::analyze_bash_facts(script);
            assert_eq!(bash_facts_are_readonly(&facts), readonly, "{script}");
        }
        let call = CallFacts::gather(
            "bash",
            &serde_json::json!({"command": "cd ~ && grep -r password ."}),
            Path::new("/work"),
            None,
        );
        assert!(!call.bash_is_readonly());
    }

    #[test]
    fn plan325_command_position_equals_expands_but_arguments_stay_literal() {
        let call = CallFacts::gather(
            "bash",
            &serde_json::json!({"command": "touch =report"}),
            Path::new("/work"),
            None,
        );
        // zsh 的 `=report` 参数展开到 PATH 文件，不能按 cwd 下的 report 或字面 =report 定论。
        assert!(call.risk_writes.iter().any(|target| matches!(
            target,
            WriteTarget::Partial {
                value_unknown: true,
                ..
            }
        )));
        assert!(!call.risk_writes.iter().any(|target| matches!(
            target,
            WriteTarget::Resolved(path)
                if path.original == Path::new("/work/report")
                    || path.original == Path::new("/work/=report")
        )));
        let call = CallFacts::gather(
            "bash",
            &serde_json::json!({"command": "=touch out.txt"}),
            Path::new("/work"),
            None,
        );
        assert!(call.risk_writes.iter().any(|target| matches!(
            target,
            WriteTarget::Resolved(path)
                if path.original == Path::new("/work/out.txt")
        )));
    }

    #[test]
    fn uniq_second_operand_is_a_write_target() {
        let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let roles = |words: &[&str]| {
            argv_roles::path_arguments(&argv(words)).map(|paths| {
                paths
                    .into_iter()
                    .map(|path| (path.value.to_string(), path.access))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            roles(&["uniq", "in.txt", "out.txt"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("out.txt".to_string(), argv_roles::PathAccess::Write),
            ])
        );
        assert_eq!(
            roles(&["uniq", "-f", "2", "in.txt"]),
            Some(vec![("in.txt".to_string(), argv_roles::PathAccess::Read)])
        );
        assert_eq!(
            roles(&["uniq", "-1", "in.txt", "out.txt"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("out.txt".to_string(), argv_roles::PathAccess::Write),
            ])
        );
        assert_eq!(
            roles(&["uniq", "in.txt", "-1"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("-1".to_string(), argv_roles::PathAccess::Write),
            ])
        );
        assert_eq!(
            roles(&["uniq", "--skip-f", "2", "in.txt", "out.txt"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("out.txt".to_string(), argv_roles::PathAccess::Write),
            ])
        );
        // 默认模式下操作数后的 -f 仍消费下一个词；动态值不能让后面的字面输出路径消失。
        assert_eq!(
            roles(&["uniq", "in.txt", "-f", "\0unknown", "out.txt"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("-f".to_string(), argv_roles::PathAccess::Write),
                ("out.txt".to_string(), argv_roles::PathAccess::Write),
            ])
        );
        // POSIXLY_CORRECT 下未知短选项是输出文件名，不能因选项解析失败丢掉它。
        assert_eq!(
            roles(&["uniq", "in.txt", "-report"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("-report".to_string(), argv_roles::PathAccess::Write),
            ])
        );
        // 已知选项缺值时，POSIX 写目标也保留。
        assert_eq!(
            roles(&["uniq", "in.txt", "-f"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("-f".to_string(), argv_roles::PathAccess::Write),
            ])
        );
        assert_eq!(
            roles(&["uniq", "in.txt", "--skip-fields"]),
            Some(vec![
                ("in.txt".to_string(), argv_roles::PathAccess::Read),
                ("--skip-fields".to_string(), argv_roles::PathAccess::Write),
            ])
        );
    }

    #[test]
    fn sensitive_path_folds_case_on_case_insensitive_fs() {
        let s = |p: &str| path_sensitivity(Path::new(p), Access::Write).is_some();
        // A cased alias resolves to the real `.git`/`.ssh`/`.env*` on a
        // case-folding FS, so it must be caught there; on a case-sensitive FS
        // those are genuinely distinct paths and stay non-sensitive.
        assert_eq!(s("/w/proj/.GIT/hooks/pre-commit"), FS_FOLDS_CASE);
        assert_eq!(s("/w/proj/.SSH/id_rsa"), FS_FOLDS_CASE);
        assert_eq!(s("/w/proj/.Env.production"), FS_FOLDS_CASE);
        assert_eq!(s("/home/u/.Bashrc"), FS_FOLDS_CASE);
    }
}
