//! OS sandbox for bash execution (plan 19 slice 1: macOS seatbelt).
//!
//! The shape is where cc and codex independently converged: a deny-by-default
//! seatbelt profile with full-disk read, a write allow-list (cwd + tmp), and
//! network off unless configured. The policy → argv transform is a pure
//! function (codex's `sandboxing` crate discipline) so tests can assert the
//! exact profile on any platform; only [`availability`] and the actual spawn
//! are platform-dependent. Linux (bwrap + seccomp — landlock is legacy
//! upstream) and Windows are future slices: the CLI degrades to unsandboxed
//! execution wherever [`availability`] says no. This is a directory module so
//! the seatbelt `.sbpl` assets sit next to their only consumer; when the
//! platform backends land they get sibling files (`linux.rs`, `windows.rs`).
//! Note the current seam — a `sandbox-exec`/`bwrap` argv prefix — is
//! macOS/Linux-shaped; Windows (restricted token / AppContainer) has no
//! wrapper binary and will reshape it into a spawn-owning form.

use std::path::Path;
use std::path::PathBuf;

use crate::path_resolve::resolve_nearest_existing;
use crate::permissions::EscalationApproval;

mod denials;
pub(crate) use denials::DenialWatch;
pub(crate) use denials::fresh_tag;

/// Hardcoded absolute path (codex does the same): resolving `sandbox-exec`
/// through PATH would let an attacker-controlled directory supply the
/// "sandbox".
pub const SEATBELT_EXE: &str = "/usr/bin/sandbox-exec";

const SEATBELT_BASE_POLICY: &str = include_str!("seatbelt_base.sbpl");
const SEATBELT_NETWORK_POLICY: &str = include_str!("seatbelt_network.sbpl");
const SEATBELT_LOOPBACK_POLICY: &str = include_str!("seatbelt_loopback.sbpl");
const SEATBELT_PLAN_POLICY: &str = include_str!("seatbelt_plan.sbpl");

/// `F_MAKECOMPRESSED` (80) and `F_TRANSFEREXTENTS` (110) mutate a file through
/// a read-only descriptor, so `file-write*` and `file-ioctl` never see them;
/// even `(deny default)` leaves `system-fcntl` alone, so this deny has to be
/// explicit (plan 290, upstream codex's finding).
const SEATBELT_MUTATING_FCNTL_DENY: &str = "(deny system-fcntl (fcntl-command 80 110))";

pub(crate) const PLAN_SANDBOX_UNAVAILABLE: &str = "bash: this command cannot run in a read-only sandbox in plan mode. Use grep, glob, or read_file to keep exploring.";
pub(crate) const PLAN_SANDBOX_HINT: &str = "\n[Plan mode ran this command in a read-only sandbox with network access disabled. Use grep, glob, or read_file to keep exploring.]";

/// 正文例外依赖凭据隔离；失败和启动前拒绝都不能建议移除该保护。
pub const PROTECTION_REQUIRED: &str = "\n[This literal-input command requires credential read/write protection. Running it without that protection is blocked; sandbox escalation is unavailable.]";

/// Appended to a failed sandboxed bash result when the failure looks like a
/// sandbox denial and nobody could be asked about running it outside (no
/// approver: headless runs, tests). The model has no way out of the sandbox of
/// its own (plan 283), so the hint says what the boundary is and points it at
/// the user, not at a retry.
pub const DENIAL_HINT: &str = "\n[This command ran inside kloop's sandbox (file writes limited \
    to the workspace and temp directories; no network beyond this machine, though loopback — a test \
    server of your own — still works) and the failure looks like a sandbox denial. Running it outside \
    the sandbox needs the user's approval, which cannot be asked for here. Do not try to work around \
    the sandbox; take a different approach, or tell the user what access the command needs.]";

/// Appended when the sandbox refused a read of a protected path (a credential
/// or kloop's own state). Unlike a write or the network this is never offered
/// for an escalation: the deny exists so the command cannot read it.
pub const PROTECTED_READ_DENIED: &str = "\n[kloop's sandbox kept this command from reading a \
    protected path (credentials or kloop's own state). That protection is not lifted for a command; \
    do not try to read it another way — tell the user if the task really needs it.]";

/// [`DENIAL_HINT`] for a background command: it has no escalation loop, but
/// the same command in the foreground does.
pub const BACKGROUND_DENIAL_HINT: &str = "\n[This background command ran inside kloop's \
    sandbox (file writes limited to the workspace and temp directories; no network beyond this \
    machine) and the failure looks like a sandbox denial. A background command cannot ask the user \
    to run it outside the sandbox; run it in the foreground, where kloop asks, or tell the user what \
    access it needs.]";

/// Prepended when a remembered `sandbox_escalate(...)` rule let the command run
/// uncontained from the start. Distinct from [`escalated_prefix`]: nothing was
/// denied this time and nobody was asked, so saying "after user approval" would
/// misdescribe both. The model still has to be told the sandbox was not in
/// force — otherwise it reads a plain success and assumes containment held.
pub const REMEMBERED_ESCALATION_PREFIX: &str =
    "[Ran without the sandbox: a remembered sandbox_escalate rule already covers this command.]\n";

/// 升级结果保留实际放行来源、沙箱拒绝类型与证据。
/// 裸跑结果会替换原来的沙箱输出；没有这些信息，事后无法追溯为何移除了遏制。
pub fn escalated_prefix(denial: &SandboxDenial, approval: EscalationApproval) -> String {
    let source = match approval {
        EscalationApproval::User => "after user approval",
        EscalationApproval::Bypass => "automatically in bypass mode",
        EscalationApproval::Remembered => "under a remembered sandbox_escalate rule",
    };
    format!(
        "[Re-ran without the sandbox {source}; it had been denied ({}): {}]\n",
        denial.kind.label(),
        denial.evidence
    )
}

/// Appended when the user was asked to escalate and declined: the user
/// already said no, so the hint must not invite another try.
pub const ESCALATION_DECLINED: &str = "\n[The user declined to run this outside kloop's sandbox. \
    Do not retry it; take a different approach — write within the workspace or a temp directory, \
    or ask the user how to proceed.]";

/// Appended when the user was asked to widen the sandbox (the network, a
/// directory) and declined (plan 283).
pub const CAPABILITY_DECLINED: &str = "\n[The user declined to widen kloop's sandbox for this \
    command. Do not retry it; take a different approach, or ask the user how to proceed.]";

/// [`CAPABILITY_DECLINED`] answered No: the turn ends after this batch.
pub const CAPABILITY_STOPPED: &str = "\n[The user declined to widen kloop's sandbox for this \
    command and stopped the turn to tell you what to do instead. Their next message says what \
    they want; do not retry this command unless they ask for it.]";

/// Prepended to a result re-run inside a sandbox widened by a consent (plan 283):
/// what was refused, what was granted, and on whose authority.
pub fn widened_prefix(
    denial: &SandboxDenial,
    approval: EscalationApproval,
    grants: &crate::permissions::SandboxGrants,
) -> String {
    let source = match approval {
        EscalationApproval::User => "after user approval",
        EscalationApproval::Bypass => "automatically in bypass mode",
        EscalationApproval::Remembered => "under a remembered rule",
    };
    let mut granted = Vec::new();
    if grants.network {
        granted.push("network access".to_string());
    }
    if !grants.writable.is_empty() {
        granted.push(format!(
            "write access to {}",
            grants
                .writable
                .iter()
                .map(|dir| dir.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    format!(
        "[Re-ran inside the sandbox with {} {source}; it had been denied ({}): {}]\n",
        granted.join(" and "),
        denial.kind.label(),
        denial.evidence
    )
}

/// Appended when the user answered the escalation No (plan 216): the turn ends
/// after this batch, so there is no "different approach" to take yet.
pub const ESCALATION_STOPPED: &str = "\n[The user declined to run this outside kloop's sandbox \
    and stopped the turn to tell you what to do instead. Their next message says what they want; \
    do not retry this command unless they ask for it.]";

/// Appended when the turn was stopped elsewhere before an escalation could be
/// acted on: still unanswered, or approved a moment too late to re-run.
pub const RERUN_STOPPED: &str = "\n[This is the result of the run inside kloop's sandbox. The user \
    stopped the turn before the command could be run again with more access, so it was not. Their \
    next message says what they want; do not retry this command unless they ask for it.]";

/// Why one root remains writable when the active workspace changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritableRootOrigin {
    Workspace,
    Temporary,
    /// The platform's user cache directory. Separate from `Temporary` because a
    /// workspace switch must keep it (`for_workspace`) and because it is the one
    /// root outside the workspace that exists for a toolchain, not for the model.
    ToolchainCache,
    Extra,
    /// A directory the user let bash write (plan 283), added per call.
    Granted,
}

/// One directory the sandboxed command may write, minus its protected
/// subpaths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WritableRoot {
    pub root: PathBuf,
    /// A canonical/literal spelling can have more than one origin. In
    /// particular, an explicitly configured old checkout must remain writable
    /// after the workspace-derived contribution is replaced.
    pub origins: Vec<WritableRootOrigin>,
    /// Kept read-only inside a writable root: privilege-escalation surfaces,
    /// not ordinary data. cc's granularity for `.git` (hooks and config run
    /// code; the rest stays writable so `git commit` works in the sandbox —
    /// codex protects all of `.git` and pays for it with escalations), plus
    /// all of `.kloop` (agent instructions/state live there).
    pub read_only_subpaths: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxPolicy {
    /// 保护声明只提供 home 坐标；每次使用仍核对实际 deny 与 carve-out。
    pub credential_home: Option<PathBuf>,
    pub writable_roots: Vec<WritableRoot>,
    /// Credential-bearing files that sandboxed model shell commands may never
    /// read. The parent kloop process loads them before spawning a command.
    pub denied_read_paths: Vec<PathBuf>,
    /// Read-back carve-outs inside a denied tree. The private state root is
    /// denied wholesale because it holds the provider credential, but the
    /// offload store under it is only the model's own oversized tool output —
    /// the model was handed a preview of it and a path to the rest, so a shell
    /// that cannot read it turns every large artifact into an escalation.
    /// Emitted after the denies so the last matching rule wins; writes are not
    /// carved out.
    pub allowed_read_paths: Vec<PathBuf>,
    /// Private application state that remains read-only even when it overlaps a
    /// workspace or an explicitly configured writable root.
    pub denied_write_paths: Vec<PathBuf>,
    pub allow_network: bool,
    /// The sandbox/approval coupling knob (cc's autoAllowBashIfSandboxed,
    /// default on): a bash call this sandbox will contain skips the asking
    /// layers of the permission gate — deny rules, safety checks and
    /// explicit ask rules still run first. `[sandbox] auto_allow = false`
    /// reverts to slice-1 behavior (sandbox as pure containment, asking
    /// unchanged).
    pub auto_allow: bool,
}

impl SandboxPolicy {
    /// The workspace-write policy both references converged on: writable =
    /// workspace + `/tmp` + `$TMPDIR` + the user cache directory + configured
    /// extras, everything else read-only, network per config. Roots retain their
    /// provenance so a worktree transition replaces only the workspace
    /// contribution.
    pub fn workspace(cwd: &Path, extra_roots: &[PathBuf], allow_network: bool) -> Self {
        let mut writable_roots = Vec::new();
        push_root_aliases(&mut writable_roots, cwd, WritableRootOrigin::Workspace);
        let tmp = Path::new("/tmp");
        if tmp.is_dir() {
            push_root_aliases(&mut writable_roots, tmp, WritableRootOrigin::Temporary);
        }
        if let Some(tmpdir) = std::env::var_os("TMPDIR").filter(|value| !value.is_empty()) {
            push_root_aliases(
                &mut writable_roots,
                Path::new(&tmpdir),
                WritableRootOrigin::Temporary,
            );
        }
        // Compiling anything writes an object cache here, and the toolchains put
        // it outside both the workspace and the temp roots: Go's `GOCACHE`
        // defaults to `~/Library/Caches/go-build` (`~/.cache/go-build` on
        // Linux). Denying it does not contain a review, it converts every build
        // into an approval prompt — one real review spent 107 minutes blocked on
        // exactly this, because `escalate_sandbox` waits for a user who had
        // stepped away. Everything under a cache directory is rebuildable by
        // definition, which is what makes the write safe to allow; reads were
        // never restricted. The whole cache root is granted: it also holds
        // programs that later run outside the sandbox (`ms-playwright`,
        // `bazelisk`), so a sandboxed write there can become outside code
        // execution. That residual risk is accepted to keep builds working
        // without approval prompts (plan 326); `[sandbox] writable_cache =
        // false` drops this grant.
        if let Some(cache) = user_cache_dir().filter(|dir| dir.is_dir()) {
            push_root_aliases(
                &mut writable_roots,
                &cache,
                WritableRootOrigin::ToolchainCache,
            );
        }
        for extra in extra_roots {
            push_root_aliases(&mut writable_roots, extra, WritableRootOrigin::Extra);
        }
        SandboxPolicy {
            credential_home: None,
            writable_roots,
            denied_read_paths: Vec::new(),
            allowed_read_paths: Vec::new(),
            denied_write_paths: Vec::new(),
            allow_network,
            auto_allow: true,
        }
    }

    /// Replace the workspace-derived root while preserving temporary roots and
    /// configured extras. An old workspace that was also configured explicitly
    /// remains writable through its independent `Extra` origin.
    pub fn for_workspace(&self, path: &Path) -> Self {
        let mut policy = self.clone();
        for root in &mut policy.writable_roots {
            root.origins
                .retain(|origin| *origin != WritableRootOrigin::Workspace);
        }
        policy
            .writable_roots
            .retain(|root| !root.origins.is_empty());
        push_root_aliases(
            &mut policy.writable_roots,
            path,
            WritableRootOrigin::Workspace,
        );
        policy
    }

    /// Drop the platform user cache root (`[sandbox] writable_cache = false`,
    /// plan 326). If the same path is also a workspace or explicit extra root,
    /// its other origin keeps it writable.
    pub fn without_toolchain_cache(mut self) -> Self {
        for root in &mut self.writable_roots {
            root.origins
                .retain(|origin| *origin != WritableRootOrigin::ToolchainCache);
        }
        self.writable_roots.retain(|root| !root.origins.is_empty());
        self
    }

    /// This policy widened by consents (plan 283): the network, and extra
    /// writable roots — each with the usual protected subpaths, and still under
    /// every write deny, which is emitted after the allows and wins.
    pub(crate) fn with_grants(&self, grants: &crate::permissions::SandboxGrants) -> Self {
        let mut policy = self.clone();
        policy.allow_network |= grants.network;
        for dir in &grants.writable {
            if crate::permissions::usable_write_grant(dir) {
                // 审批用的是物理落点。写入 profile 的仍是该路径，不再追加解析出的别名。
                push_writable_root(&mut policy.writable_roots, dir, WritableRootOrigin::Granted);
            }
        }
        policy
    }

    /// Whether the profile pins `path`'s directory entry against rename and
    /// unlink — an ancestor of a denied write path, or of a protected subpath
    /// inside a writable root.
    pub(crate) fn guards_rename(&self, path: &Path) -> bool {
        rename_guards(self, &protected_subpaths_by_root(self))
            .iter()
            .any(|guard| guard == path)
    }

    /// Whether this policy already settles writes under `dir`: it lies inside
    /// a writable root (so a refusal there came from a protected subpath or a
    /// deny, which a grant would not change) or inside a denied write path.
    pub(crate) fn already_decides_writes(&self, dir: &Path) -> bool {
        self.writable_roots
            .iter()
            .any(|root| dir.starts_with(&root.root))
            || self
                .denied_write_paths
                .iter()
                .any(|deny| dir.starts_with(deny))
    }

    /// Re-allow reads under `path` even though a denied ancestor covers it.
    /// Read-only: the write deny on that ancestor is untouched.
    pub fn with_allowed_read_path(&self, path: &Path) -> Self {
        let mut policy = self.clone();
        push_path_aliases(&mut policy.allowed_read_paths, path);
        policy
    }

    /// Add a file the model-facing shell must never read. Keep literal and
    /// canonical spellings: macOS aliases `/tmp` and symlinked paths otherwise
    /// leave a second name for the same credential file.
    ///
    /// Pair it with [`Self::with_denied_write_path`] over the same tree. A deny
    /// is matched by path, so a file the shell can still move out of the denied
    /// tree is readable again under its new name (`mv x y && cat y`).
    pub fn with_denied_read_path(&self, path: &Path) -> Self {
        let mut policy = self.clone();
        push_path_aliases(&mut policy.denied_read_paths, path);
        policy
    }

    /// Add application-owned state that sandboxed model shell commands may
    /// never modify, even when the path overlaps a writable root.
    pub fn with_denied_write_path(&self, path: &Path) -> Self {
        let mut policy = self.clone();
        push_path_aliases(&mut policy.denied_write_paths, path);
        policy
    }

    pub fn with_credential_roots(&self, home: &Path) -> Self {
        let mut policy = self.clone();
        policy.credential_home = Some(home.to_path_buf());
        for name in crate::permissions::sensitive::SECRET_DIRS {
            let root = home.join(name);
            policy = policy
                .with_denied_read_path(&root)
                .with_denied_write_path(&root);
        }
        policy
    }

    /// 核验根的两种名字都被读写拒绝，且读取 carve-out 不与禁区相交。
    pub(crate) fn protects_credential_path(&self, path: &Path) -> bool {
        let Some(home) = &self.credential_home else {
            return false;
        };
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return false;
        }
        crate::permissions::sensitive::SECRET_DIRS
            .iter()
            .any(|name| {
                let root = home.join(name);
                if !path.starts_with(&root) {
                    return false;
                }
                let Some(root_resolved) = resolve_nearest_existing(&root) else {
                    return false;
                };
                let Some(path_resolved) = resolve_nearest_existing(path) else {
                    return false;
                };
                if !path_resolved.starts_with(&root_resolved) {
                    return false;
                }
                [root, root_resolved].iter().all(|root| {
                    let denied =
                        |paths: &[PathBuf]| paths.iter().any(|deny| root.starts_with(deny));
                    denied(&self.denied_read_paths)
                        && denied(&self.denied_write_paths)
                        && !self.allowed_read_paths.iter().any(|allow| {
                            let Some(resolved) = resolve_nearest_existing(allow) else {
                                return true;
                            };
                            [allow, &resolved]
                                .iter()
                                .any(|allow| read_ranges_might_overlap(allow, root))
                        })
                })
            })
    }
}

fn read_ranges_might_overlap(left: &Path, right: &Path) -> bool {
    if cfg!(any(target_os = "macos", windows)) {
        let Some((left, right)) = left.to_str().zip(right.to_str()) else {
            return true;
        };
        // 只用于拒绝 carve-out：大小写不明时多拒绝，不能据此证明 deny 已覆盖另一个名字。
        let left = PathBuf::from(left.to_ascii_lowercase());
        let right = PathBuf::from(right.to_ascii_lowercase());
        left.starts_with(&right) || right.starts_with(&left)
    } else {
        left.starts_with(right) || right.starts_with(left)
    }
}

/// 实际执行保护、回放环境与免审批分别表示；旧的 bool 接口只能声明免审批。
#[derive(Clone, Copy, Default)]
pub(crate) struct ExecutionContext<'a> {
    pub(crate) auto_allow: bool,
    sandbox: Option<&'a SandboxPolicy>,
    home: ShellHome<'a>,
    shell_flavor: Option<crate::shell_programs::ShellFlavor>,
}

#[derive(Clone, Copy, Default)]
enum ShellHome<'a> {
    /// 兼容只声明免审批的公共入口；实际工具派发显式传入回放环境。
    #[default]
    Process,
    Replayed(Option<&'a str>),
}

impl<'a> ExecutionContext<'a> {
    pub(crate) fn sandboxed(policy: Option<&'a SandboxPolicy>) -> Self {
        // A policy this platform will not apply contains nothing: `auto_allow`
        // must not survive as a bare claim of containment (plan 326).
        let sandbox = if cfg!(target_os = "macos") {
            policy
        } else {
            None
        };
        Self {
            auto_allow: sandbox.is_some_and(|policy| policy.auto_allow),
            sandbox,
            home: ShellHome::Process,
            shell_flavor: None,
        }
    }

    pub(crate) fn approval_only(auto_allow: bool) -> Self {
        Self {
            auto_allow,
            sandbox: None,
            home: ShellHome::Process,
            shell_flavor: None,
        }
    }

    /// The policy this call would run under, when there is one and the
    /// platform implements it. The gate reads it to decide containment.
    pub(crate) fn policy(self) -> Option<&'a SandboxPolicy> {
        self.sandbox
    }

    pub(crate) fn with_shell_home(mut self, home: Option<&'a str>) -> Self {
        self.home = ShellHome::Replayed(home);
        self
    }

    pub(crate) fn with_shell_flavor(
        mut self,
        flavor: Option<crate::shell_programs::ShellFlavor>,
    ) -> Self {
        self.shell_flavor = flavor;
        self
    }

    pub(crate) fn shell_may_expand_equals(self) -> bool {
        matches!(
            self.shell_flavor,
            None | Some(crate::shell_programs::ShellFlavor::Zsh)
        )
    }

    pub(crate) fn shell_home(self) -> Option<PathBuf> {
        match self.home {
            ShellHome::Process => std::env::var_os("HOME").map(PathBuf::from),
            ShellHome::Replayed(home) => home.map(PathBuf::from),
        }
    }

    pub(crate) fn protected_literal_path(self, raw: &str) -> bool {
        let Some(policy) = self.sandbox else {
            return false;
        };
        let Some(home) = &policy.credential_home else {
            return false;
        };
        let path = crate::paths::expand_tilde(raw, Some(home));
        policy.protects_credential_path(&path)
    }
}

/// The platform's user cache directory: `~/Library/Caches` on macOS, else
/// `$XDG_CACHE_HOME` or `~/.cache`. Only the conventional location is granted —
/// a toolchain pointed somewhere else by an environment variable is the user's
/// own configuration, and an explicit `[sandbox]` extra root covers it.
fn user_cache_dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return std::env::home_dir().map(|home| home.join("Library").join("Caches"));
    }
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cache")))
}

fn push_path_aliases(paths: &mut Vec<PathBuf>, path: &Path) {
    for candidate in [
        path.to_path_buf(),
        resolve_nearest_existing(path).unwrap_or_else(|| path.to_path_buf()),
    ] {
        if !paths.contains(&candidate) {
            paths.push(candidate);
        }
    }
}

fn push_root_aliases(roots: &mut Vec<WritableRoot>, path: &Path, origin: WritableRootOrigin) {
    for candidate in [
        path.to_path_buf(),
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
    ] {
        push_writable_root(roots, &candidate, origin);
    }
}

fn push_writable_root(roots: &mut Vec<WritableRoot>, path: &Path, origin: WritableRootOrigin) {
    if let Some(existing) = roots.iter_mut().find(|root| root.root == path) {
        if !existing.origins.contains(&origin) {
            existing.origins.push(origin);
        }
    } else {
        roots.push(WritableRoot {
            read_only_subpaths: protected_subpaths(path),
            root: path.to_path_buf(),
            origins: vec![origin],
        });
    }
}

fn protected_subpaths(root: &Path) -> Vec<PathBuf> {
    let mut subpaths: Vec<PathBuf> = [
        ".git/hooks",
        ".git/config",
        // git 读到它就从另一个目录取 config、hooks 与 refs；原地改写等于换掉
        // 整份（只读的）仓库配置（plan 289）。
        ".git/commondir",
        ".git/config.worktree",
        ".kloop",
    ]
    .iter()
    .map(|sub| root.join(sub))
    .collect();
    // linked worktree 与 `--separate-git-dir` 的 `.git` 是写着 `gitdir: …` 的
    // 文件。目录形态不能整条保护（`git commit` 要写 objects 与 refs），但这个
    // 文件被原地改写后，沙箱外的 git 会改用攻击者指定的 gitdir 和 config。
    let dot_git = root.join(".git");
    if std::fs::symlink_metadata(&dot_git).is_ok_and(|metadata| metadata.is_file()) {
        subpaths.push(dot_git);
    }
    // seatbelt 按物理落点匹配：`.kloop` 是符号链接时，只排除字面写法挡不住
    // 经链接写进去的 skills/commands 与托管 worktree 的 `.git` 指针，整条解析链
    // 都要列为只读（落在另一个可写根里时由 `protected_subpaths_by_root` 带过去）。
    if std::fs::symlink_metadata(root.join(".kloop")).is_ok_and(|metadata| metadata.is_symlink()) {
        for entry in kloop_link_chain(root) {
            if !subpaths.contains(&entry) {
                subpaths.push(entry);
            }
        }
    }
    subpaths
}

/// `<root>/.kloop` 的解析链上一改就会改道的位置，都是物理路径：每个符号链接
/// 条目（换个目标就指到别处）、第一个缺失或打不开的分量（悬空链接：沙箱里把它
/// 建成目录写进内容，下次会话就会加载；建成链接则改道），以及最终落点。链上已
/// 存在的普通目录是这些位置的祖先，由 `rename_guards` 固定。和根相同或是根祖先
/// 的位置不算——那会把整个根变成只读，只可能来自本就不成立的布局。
fn kloop_link_chain(root: &Path) -> Vec<PathBuf> {
    const MAX_HOPS: usize = 40;
    enum Step {
        Root,
        Parent,
        Name(std::ffi::OsString),
    }
    let Ok(base) = std::fs::canonicalize(root) else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    let mut resolved = base.clone();
    let mut pending = std::collections::VecDeque::from([Step::Name(".kloop".into())]);
    let mut hops = 0;
    let complete = loop {
        let Some(step) = pending.pop_front() else {
            break true;
        };
        let name = match step {
            Step::Root => {
                resolved = PathBuf::from("/");
                continue;
            }
            Step::Parent => {
                resolved.pop();
                continue;
            }
            Step::Name(name) => name,
        };
        let candidate = resolved.join(name);
        match std::fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.is_symlink() => {
                chain.push(candidate.clone());
                hops += 1;
                let Some(target) = std::fs::read_link(&candidate)
                    .ok()
                    .filter(|_| hops <= MAX_HOPS)
                else {
                    break false;
                };
                let steps: Vec<Step> = target
                    .components()
                    .filter_map(|component| match component {
                        std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                            Some(Step::Root)
                        }
                        std::path::Component::CurDir => None,
                        std::path::Component::ParentDir => Some(Step::Parent),
                        std::path::Component::Normal(name) => Some(Step::Name(name.into())),
                    })
                    .collect();
                for step in steps.into_iter().rev() {
                    pending.push_front(step);
                }
            }
            Ok(_) => resolved = candidate,
            Err(_) => {
                chain.push(candidate);
                break false;
            }
        }
    };
    if complete {
        chain.push(resolved);
    }
    chain.retain(|entry| !base.starts_with(entry));
    chain
}

/// Git 的配置/指针来源里名字不固定的位置（plan 289）。子模块与 linked worktree
/// 的个数不固定，也可能在本次会话里新建，所以按路径形状匹配，而不是建策略时
/// 枚举。这些是 profile 级的 deny：写允许是并集，只有 deny 不受“另一个可写根
/// 盖住这里”的影响（plan 289 复审）。
///
/// 只认每个可写根自己的 `<root>/.git`。更深的仓库（clone 出来的、子模块工作
/// 目录、经 index 里一条 gitlink 被父仓库 `status` 进入的）不保护：工作区里
/// 能 `git init`，它们的 `.git/config` 就可写，挡住指针文件或 modules 换不来
/// 安全，只会让递归 clone、清理检出走升级（plan 289 第二次复审）。
///
/// 两组规则分量不同。worktree 的 admin 目录连目录项一起固定：kloop 清理托管
/// worktree 时那次不带 `--force` 的 `git worktree remove` 先核对 worktree 的
/// `.git` 指回这里（换指针只会让它拒绝删除），再在 worktree 里跑 `status`、读
/// 这里的 `commondir` 与 `config.worktree`，所以要挡的只有这里；前提是
/// `<root>/.git` 本身就是真正的 git 目录。子模块只挡文件名：子模块工作目录的
/// `.git` 指针可写，一个命令能把整个 gitdir 换掉，modules 下的规则只让“原地改
/// config/hooks”这种直白写法失败，不是边界，所以不再固定 modules 的目录项
/// （plan 289 第三次复审）。
fn git_pointer_denies(policy: &SandboxPolicy) -> Vec<String> {
    let mut denies = Vec::new();
    for root in &policy.writable_roots {
        let git = format!(r"{}/\.git", seatbelt_regex_literal(&root.root));
        let modules = format!("{git}/modules");
        let worktrees = format!("{git}/worktrees");
        // SBPL 的 regex 不支持给分组加 `*`（`unsupported syntax: kleene star`），
        // 所以嵌套子模块的深度用 `(.*/)?` 表示；在 `.git/modules` 里多挡一些
        // 相邻名字没有代价，那里没有普通用户文件。
        for pattern in [
            format!(r"^{modules}/(.*/)?(config|config\.worktree|commondir)$"),
            format!(r"^{modules}/(.*/)?hooks(/.*)?$"),
            format!(r"^{worktrees}/[^/]+/(commondir|gitdir|config\.worktree)$"),
            format!(r"^{worktrees}$"),
            format!(r"^{worktrees}/[^/]+$"),
        ] {
            denies.push(format!(r#"(deny file-write* (regex #"{pattern}"))"#));
        }
    }
    denies.sort();
    denies.dedup();
    denies
}

/// SBPL regex 里的路径字面量。`#"…"#` 原样把反斜杠交给正则引擎，所以只需要
/// 转义正则元字符；双引号另按 profile 字符串转义。
fn seatbelt_regex_literal(path: &Path) -> String {
    let mut escaped = String::new();
    for ch in path.to_string_lossy().chars() {
        match ch {
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            '"' => escaped.push_str("\\\""),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// The full SBPL profile plus the `-D` parameter list. Paths travel as
/// `(param "KEY")` definitions, never inlined into the profile — codex's
/// defense against paths that would otherwise need SBPL escaping.
pub fn seatbelt_profile(policy: &SandboxPolicy) -> (String, Vec<(String, PathBuf)>) {
    seatbelt_profile_tagged(policy, None)
}

/// [`seatbelt_profile`] with every deny rule carrying `tag` as its message, so
/// the kernel's log of each refusal names the call it came from (plan 283
/// stage 2a). Every deny is a single-line form, the base policy's included.
fn seatbelt_profile_tagged(
    policy: &SandboxPolicy,
    tag: Option<&str>,
) -> (String, Vec<(String, PathBuf)>) {
    tag_seatbelt_profile(untagged_profile(policy, /*plan_read_only*/ false), tag)
}

fn tag_seatbelt_profile(
    (profile, params): (String, Vec<(String, PathBuf)>),
    tag: Option<&str>,
) -> (String, Vec<(String, PathBuf)>) {
    let Some(tag) = tag else {
        return (profile, params);
    };
    let tagged = profile
        .split_inclusive('\n')
        .map(|chunk| {
            let (line, newline) = match chunk.strip_suffix('\n') {
                Some(line) => (line, "\n"),
                None => (chunk, ""),
            };
            match line.strip_suffix(')') {
                Some(open) if line.trim_start().starts_with("(deny ") => {
                    format!("{open} (with message \"{tag}\")){newline}")
                }
                _ => chunk.to_string(),
            }
        })
        .collect();
    (tagged, params)
}

fn untagged_profile(
    policy: &SandboxPolicy,
    plan_read_only: bool,
) -> (String, Vec<(String, PathBuf)>) {
    let mut params: Vec<(String, PathBuf)> = Vec::new();
    let mut write_parts: Vec<String> = Vec::new();
    let protected = protected_subpaths_by_root(policy);
    for (i, (wr, read_only)) in policy.writable_roots.iter().zip(&protected).enumerate() {
        let key = format!("WRITABLE_ROOT_{i}");
        params.push((key.clone(), wr.root.clone()));
        let mut parts = vec![format!("(subpath (param \"{key}\"))")];
        for (j, ro) in read_only.iter().enumerate() {
            let ro_key = format!("{key}_RO_{j}");
            params.push((ro_key.clone(), ro.clone()));
            // literal AND subpath: subpath alone leaves a gap for creating
            // the protected directory itself (codex's `mkdir .codex` hole).
            parts.push(format!("(require-not (literal (param \"{ro_key}\")))"));
            parts.push(format!("(require-not (subpath (param \"{ro_key}\")))"));
        }
        write_parts.push(format!("(require-all {} )", parts.join(" ")));
    }
    let mut read_denies = Vec::new();
    for (i, path) in policy.denied_read_paths.iter().enumerate() {
        let key = format!("DENIED_READ_{i}");
        params.push((key.clone(), path.clone()));
        read_denies.push(format!(
            "(literal (param \"{key}\")) (subpath (param \"{key}\"))"
        ));
    }
    let mut read_allows = Vec::new();
    for (i, path) in policy.allowed_read_paths.iter().enumerate() {
        let key = format!("ALLOWED_READ_{i}");
        params.push((key.clone(), path.clone()));
        read_allows.push(format!(
            "(literal (param \"{key}\")) (subpath (param \"{key}\"))"
        ));
    }
    let file_read = if read_denies.is_empty() {
        "(allow file-read*)".to_string()
    } else {
        let mut rule = format!(
            "(allow file-read*)\n(deny file-read* {})",
            read_denies.join(" ")
        );
        if !read_allows.is_empty() {
            // Seatbelt takes the last matching rule, so this re-allows the
            // carve-outs the deny above just swept up with their parent tree.
            rule.push_str(&format!("\n(allow file-read* {})", read_allows.join(" ")));
        }
        rule
    };
    let mut write_denies = Vec::new();
    for (i, path) in policy.denied_write_paths.iter().enumerate() {
        let key = format!("DENIED_WRITE_{i}");
        params.push((key.clone(), path.clone()));
        write_denies.push(format!(
            "(literal (param \"{key}\")) (subpath (param \"{key}\"))"
        ));
    }
    let rename_denies = rename_guards(policy, &protected);
    // With no writable root the base policy's `(deny default)` must stand alone:
    // `(allow file-write*)` with an empty filter would allow every write.
    let mut file_write = if write_parts.is_empty() {
        String::new()
    } else {
        format!("(allow file-write*\n{}\n)", write_parts.join("\n"))
    };
    if !write_denies.is_empty() {
        file_write.push_str(&format!("\n(deny file-write* {})", write_denies.join(" ")));
    }
    if !rename_denies.is_empty() {
        let mut parts = Vec::new();
        for (i, path) in rename_denies.into_iter().enumerate() {
            let key = format!("DENIED_RENAME_{i}");
            params.push((key.clone(), path));
            parts.push(format!("(literal (param \"{key}\"))"));
        }
        file_write.push_str(&format!("\n(deny file-write-unlink {})", parts.join(" ")));
    }
    // Dynamic Git denies are profile-wide: a granted parent (or an explicit root
    // inside `.git/modules`) must not reopen a path through its own write allow.
    for deny in git_pointer_denies(policy) {
        file_write.push('\n');
        file_write.push_str(&deny);
    }
    // Reads are full-disk except explicit credential files; network is denied
    // by the base policy's (deny default) unless allow rules are appended.
    let mut sections = vec![
        SEATBELT_BASE_POLICY.to_string(),
        SEATBELT_MUTATING_FCNTL_DENY.to_string(),
        "; kloop dynamic policy: full-disk read minus credentials, allow-listed writes".to_string(),
        file_read,
    ];
    if !file_write.is_empty() {
        sections.push(file_write);
    }
    if plan_read_only {
        sections.push(SEATBELT_PLAN_POLICY.to_string());
    } else if policy.allow_network {
        sections.push(format!(
            "(allow network-outbound)\n(allow network-inbound)\n{SEATBELT_NETWORK_POLICY}"
        ));
    } else {
        // "Network off" is about leaving the machine, not about sockets: a test
        // server on a loopback port never does. Without this the model has to
        // take the whole sandbox off to run an ordinary test suite — see the
        // section itself for what these filters can and cannot express.
        sections.push(SEATBELT_LOOPBACK_POLICY.to_string());
    }
    (sections.join("\n"), params)
}

/// 目录条目被固定、不能 rename/unlink 的路径。rename 父目录不会逐个检查后代，所以禁写路径的每一级
/// 祖先都要固定（普通兄弟文件仍可写）；可写根内的只读子路径同样怕父目录被改名：
/// `(require-not subpath .git/hooks)` 在 `.git` 被改成别的名字后就不再有意义，所以也固定它们严格
/// 位于可写根内的祖先（关键是 `<root>/.git`），不动根本身。profile 与权限层（判断一次写拒绝能不能
/// 靠授权解除）共用这一份。
fn rename_guards(policy: &SandboxPolicy, protected: &[Vec<PathBuf>]) -> Vec<PathBuf> {
    let mut guards: Vec<PathBuf> = Vec::new();
    let mut push = |ancestor: &Path| {
        if !ancestor.as_os_str().is_empty() && !guards.iter().any(|path| path == ancestor) {
            guards.push(ancestor.to_path_buf());
        }
    };
    for path in &policy.denied_write_paths {
        for ancestor in path.ancestors().skip(1) {
            push(ancestor);
        }
    }
    for (root, read_only) in policy.writable_roots.iter().zip(protected) {
        for subpath in read_only {
            for ancestor in subpath.ancestors().skip(1) {
                if ancestor.starts_with(&root.root) && ancestor != root.root {
                    push(ancestor);
                }
            }
        }
    }
    guards
}

/// Each writable root's protected subpaths as the profile must state them: its
/// own, plus those of every other root that lie inside it. Write allows are a
/// union, so a root containing another — a granted parent of the workspace
/// (plan 283), a configured extra root above it — would otherwise make the
/// inner root's `.git/hooks`, `.git/config` and `.kloop` writable through
/// itself.
fn protected_subpaths_by_root(policy: &SandboxPolicy) -> Vec<Vec<PathBuf>> {
    policy
        .writable_roots
        .iter()
        .map(|root| {
            let mut read_only = root.read_only_subpaths.clone();
            for other in &policy.writable_roots {
                for subpath in &other.read_only_subpaths {
                    if subpath.starts_with(&root.root) && !read_only.contains(subpath) {
                        read_only.push(subpath.clone());
                    }
                }
            }
            read_only
        })
        .collect()
}

/// Wrap an already-resolved program + argv in macOS Seatbelt. Containment of
/// the process tree remains the executor's responsibility; this function only
/// adds the sandbox-exec prefix.
pub fn seatbelt_command(
    policy: &SandboxPolicy,
    tag: Option<&str>,
    program: &std::ffi::OsStr,
    command_args: &[std::ffi::OsString],
) -> (PathBuf, Vec<std::ffi::OsString>) {
    seatbelt_prefix(seatbelt_profile_tagged(policy, tag), program, command_args)
}

pub(crate) fn plan_seatbelt_command(
    workspace: &SandboxPolicy,
    tag: Option<&str>,
    program: &std::ffi::OsStr,
    command_args: &[std::ffi::OsString],
) -> (PathBuf, Vec<std::ffi::OsString>) {
    let mut policy = workspace.clone();
    // Every write is denied by the plan profile, so the workspace's writable
    // roots and write denies only add unused rules and -D parameters.
    policy.writable_roots.clear();
    policy.denied_write_paths.clear();
    policy.allow_network = false;
    seatbelt_prefix(
        tag_seatbelt_profile(untagged_profile(&policy, /*plan_read_only*/ true), tag),
        program,
        command_args,
    )
}

fn seatbelt_prefix(
    (profile, params): (String, Vec<(String, PathBuf)>),
    program: &std::ffi::OsStr,
    command_args: &[std::ffi::OsString],
) -> (PathBuf, Vec<std::ffi::OsString>) {
    let mut args = vec!["-p".into(), profile.into()];
    args.extend(
        params
            .into_iter()
            .map(|(key, value)| format!("-D{key}={}", value.display()).into()),
    );
    args.push("--".into());
    args.push(program.to_os_string());
    args.extend(command_args.iter().cloned());
    (PathBuf::from(SEATBELT_EXE), args)
}

/// The macOS Seatbelt policy kloop wraps its own read-only Git calls in (plan
/// 289): full-disk read, and writes only to scratch. A repository config that
/// makes Git start a filter has the same credential/state read denies as the
/// Bash sandbox, and cannot write the checkout or kloop's state.
///
/// Scratch is `$TMPDIR` plus `scratch` (Git LFS's temporary files under the
/// repository's `lfs` directory); a required filter such as LFS fails the whole
/// `status` when it cannot create one of those.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn read_only_policy(scratch: Option<&Path>) -> SandboxPolicy {
    let mut policy = SandboxPolicy {
        credential_home: None,
        writable_roots: Vec::new(),
        denied_read_paths: Vec::new(),
        allowed_read_paths: Vec::new(),
        denied_write_paths: Vec::new(),
        allow_network: false,
        auto_allow: false,
    };
    if let Some(home) = std::env::home_dir() {
        policy = policy.with_credential_roots(&home);
        let private_state = home.join(".kloop");
        policy = policy
            .with_denied_read_path(&private_state)
            .with_denied_write_path(&private_state);
    }
    let temporary = std::env::temp_dir();
    if temporary.is_absolute() {
        // 两种写法都要：`$TMPDIR` 在 `/var` 下，seatbelt 按物理落点
        // `/private/var/…` 匹配，只放字面写法等于没放。
        push_root_aliases(
            &mut policy.writable_roots,
            &temporary,
            WritableRootOrigin::Temporary,
        );
    }
    if let Some(scratch) = scratch {
        policy.writable_roots.push(WritableRoot {
            root: scratch.to_path_buf(),
            origins: vec![WritableRootOrigin::Temporary],
            read_only_subpaths: Vec::new(),
        });
    }
    policy
}

/// Whether this process can apply a Seatbelt profile at all: false inside
/// kloop's own sandbox (seatbelt cannot nest) or when the probe fails. Cached
/// for the process; the answer cannot change at runtime. Shared by the Git
/// read prefix and the Plan Bash decision (plan 308).
#[cfg(target_os = "macos")]
pub(crate) fn seatbelt_applicable() -> bool {
    #[cfg(test)]
    if let Some(value) = applicable_override() {
        return value;
    }
    static APPLICABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *APPLICABLE.get_or_init(|| {
        if std::env::var_os("KLOOP_SANDBOX").is_some_and(|value| value == "seatbelt") {
            return false;
        }
        // Probing is the only truthful test: a sandbox we cannot see still
        // refuses a second `sandbox_apply`.
        std::process::Command::new(SEATBELT_EXE)
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

#[cfg(all(test, target_os = "macos"))]
thread_local! {
    static APPLICABLE_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, target_os = "macos"))]
fn applicable_override() -> Option<bool> {
    APPLICABLE_OVERRIDE.with(|slot| slot.get())
}

/// Test-only: force [`seatbelt_applicable`] on this thread so a gate test does
/// not depend on whether the host can really apply a sandbox. Restores the
/// previous value on drop; `#[tokio::test]` polls on one thread.
#[cfg(all(test, target_os = "macos"))]
pub(crate) struct SeatbeltApplicableForTest(Option<bool>);

#[cfg(all(test, target_os = "macos"))]
impl SeatbeltApplicableForTest {
    pub(crate) fn set(value: bool) -> Self {
        let previous = APPLICABLE_OVERRIDE.with(|slot| slot.replace(Some(value)));
        Self(previous)
    }
}

#[cfg(all(test, target_os = "macos"))]
impl Drop for SeatbeltApplicableForTest {
    fn drop(&mut self) {
        APPLICABLE_OVERRIDE.with(|slot| slot.set(self.0));
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn seatbelt_applicable() -> bool {
    false
}

/// `sandbox-exec` prefix for a Git read, with `git` already as its program.
/// `None` where a read-only sandbox cannot be applied — non-macOS, or an outer
/// sandbox (kloop's own shell, an executor) that seatbelt cannot nest inside
/// (plan 283). The hardening in [`crate::git::read_command`] still applies.
#[cfg(target_os = "macos")]
pub(crate) fn read_only_git_prefix(
    scratch: Option<&Path>,
) -> Option<(PathBuf, Vec<std::ffi::OsString>)> {
    seatbelt_applicable().then(|| {
        seatbelt_command(
            &read_only_policy(scratch),
            None,
            std::ffi::OsStr::new("git"),
            &[],
        )
    })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn read_only_git_prefix(
    _scratch: Option<&Path>,
) -> Option<(PathBuf, Vec<std::ffi::OsString>)> {
    None
}

/// Whether a test that runs the real `sandbox-exec` should skip itself: it is
/// already inside kloop's sandbox, and seatbelt cannot nest (`sandbox_apply:
/// Operation not permitted` as soon as the outer profile restricts anything —
/// plan 283). `KLOOP_REQUIRE_SEATBELT_TESTS` turns the skip off; `make test`
/// and `make check` set it, so a full check fails for real rather than pass
/// without its sandbox coverage.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn skip_nested_seatbelt_test() -> bool {
    if std::env::var_os("KLOOP_SANDBOX").is_none_or(|value| value != "seatbelt") {
        return false;
    }
    if seatbelt_tests_required(std::env::var_os("KLOOP_REQUIRE_SEATBELT_TESTS").as_deref()) {
        return false;
    }
    eprintln!("skipped: needs the real OS sandbox, which cannot nest inside kloop's sandbox");
    true
}

/// `KLOOP_REQUIRE_SEATBELT_TESTS` 是否要求真跑。空值、`0`、`false`（不分大小写）都算没设置：
/// 人和模型都会把 `=0` 读成“关”（plan 283 第十三节）。不是 UTF-8 的值按要求处理，完整检查
/// 宁可真跑失败，也不悄悄跳过。
#[cfg(all(test, target_os = "macos"))]
fn seatbelt_tests_required(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|value| match value.to_str() {
        Some(text) => !(text.is_empty() || text == "0" || text.eq_ignore_ascii_case("false")),
        None => true,
    })
}

/// Err(reason) when bash cannot be sandboxed on this machine; the CLI turns
/// that into a startup warning and runs unsandboxed (fail-open like hooks:
/// the permission gate stays the enforcement layer).
pub fn availability() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if Path::new(SEATBELT_EXE).exists() {
            Ok(())
        } else {
            Err(format!("{SEATBELT_EXE} not found"))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("sandboxing is only implemented on macOS so far (Linux/Windows are planned)".into())
    }
}

/// Whether a failed sandboxed command was likely stopped by the sandbox
/// rather than failing on its own — the escalation trigger. Ported from
/// codex's `is_likely_sandbox_denied`: a zero exit status is never a denial;
/// otherwise a keyword in the output is evidence. codex's exit-code quick
/// rejection (2/126/127 as the command's own fault) is not applied here — it
/// was never ported, and it can hide a real denial behind a command's own exit
/// code — and codex's third layer (exit 128+SIGSYS) is seccomp-specific and
/// belongs to the future Linux backend.
///
/// kloop extension over the codex port: with `network_disabled`, DNS
/// failure shapes count as evidence too. Seatbelt blocks the resolver's mach
/// lookup, so tools report "could not resolve host" (curl, measured) instead
/// of any EPERM keyword — codex's list misses it and leaves the model
/// guessing about the most common network denial.
pub fn is_likely_sandbox_denied(
    exit_code: Option<i32>,
    output: &str,
    network_disabled: bool,
) -> bool {
    classify_sandbox_denial(exit_code, output, network_disabled).is_some()
}

/// Which containment the command ran into. The class is the actionable half:
/// a blocked write is answered by a writable root, a blocked socket by the
/// network switch, and on macOS both of them say `operation not permitted`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenialKind {
    Write,
    Network,
    /// A read of a path the profile denies — a credential or kloop's own
    /// state. That protection is the point of the deny, so it is never
    /// offered for an escalation.
    Read,
    /// The command started its own `sandbox-exec`, which cannot nest inside
    /// this one (`sandbox_apply: Operation not permitted`).
    Nested,
    /// Denial-shaped, but the line does not say which resource. Reported as
    /// such rather than guessed at — a wrong label sends the reader after the
    /// wrong knob.
    Unclassified,
}

impl DenialKind {
    pub fn label(self) -> &'static str {
        match self {
            DenialKind::Write => "file write",
            DenialKind::Network => "network",
            DenialKind::Read => "protected read",
            DenialKind::Nested => "nested sandbox",
            DenialKind::Unclassified => "unclassified",
        }
    }
}

/// A sandboxed failure that looks like a denial, carrying the line that says
/// so. Without the line the user is told only that "the sandbox blocked this",
/// which is the one thing they already know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxDenial {
    pub kind: DenialKind,
    pub evidence: String,
    /// The refused operations and paths when the full set is available.
    pub writes: Vec<WriteDenial>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WriteDenial {
    pub operation: String,
    pub path: PathBuf,
}

impl WriteDenial {
    pub(crate) fn is_unlink(&self) -> bool {
        self.operation == "file-write-unlink"
    }
}

/// The command tried to start a sandbox of its own. That refusal is a built-in
/// one the profile's markers do not reach, so it is read off the output, where
/// `sandbox-exec` names it.
pub fn nested_sandbox_denial(output: &str) -> Option<SandboxDenial> {
    output
        .lines()
        .find(|line| line.contains("sandbox_apply: Operation not permitted"))
        .map(|line| SandboxDenial {
            kind: DenialKind::Nested,
            evidence: clip_evidence(line.trim()),
            writes: Vec::new(),
        })
}

const MAX_DENIAL_EVIDENCE_CHARS: usize = 200;

/// Denial-shaped failure texts. `sandbox`/`seccomp`/`landlock` name the
/// mechanism; the rest are what the OS actually returns through libc.
const DENIED_KEYWORDS: [&str; 7] = [
    "operation not permitted",
    "permission denied",
    "read-only file system",
    "seccomp",
    "sandbox",
    "landlock",
    "failed to write file",
];

/// getaddrinfo failure texts across curl / git / python / node. Only meaningful
/// when the sandbox actually disabled the network — otherwise a real DNS outage
/// would read as containment.
const DNS_KEYWORDS: [&str; 4] = [
    "could not resolve host",
    "name resolution",
    "nodename nor servname",
    "getaddrinfo",
];

/// Socket-layer verbs. `dial`/`bind`/`listen`/`connect` cover Go, C, Python and
/// Node phrasings of the same refusal.
const NETWORK_HINTS: [&str; 8] = [
    "bind",
    "listen",
    "connect",
    "dial",
    "socket",
    "network is unreachable",
    "no route to host",
    "tcp",
];

/// Filesystem verbs, for the same reason.
const WRITE_HINTS: [&str; 9] = [
    "mkdir",
    "open",
    "create",
    "write",
    "rename",
    "unlink",
    "remove",
    "chmod",
    "read-only file system",
];

/// The failure line that made this look like a denial, plus what it was denied.
/// `None` means the failure does not look like containment at all.
pub fn classify_sandbox_denial(
    exit_code: Option<i32>,
    output: &str,
    network_disabled: bool,
) -> Option<SandboxDenial> {
    if exit_code == Some(0) {
        return None;
    }
    classify_lines(
        output,
        network_disabled,
        |line| DENIED_KEYWORDS.iter().any(|keyword| line.contains(keyword)),
        &DNS_KEYWORDS,
    )
}

/// The OS's own refusal texts — EPERM, EACCES, EROFS — without the mechanism
/// names in [`DENIED_KEYWORDS`].
const STRONG_DENIED_KEYWORDS: [&str; 3] = [
    "operation not permitted",
    "permission denied",
    "read-only file system",
];

/// Resolver failures as the resolvers themselves word them — curl/git, the
/// macOS and glibc `gai_strerror` texts, Node's `getaddrinfo <code>`, Go's
/// lookup error — never a bare function name: `getaddrinfo` or `name
/// resolution` alone is as likely a test's name as a failure.
const STRONG_DNS_KEYWORDS: [&str; 7] = [
    "could not resolve host",
    "nodename nor servname",
    "temporary failure in name resolution",
    "name or service not known",
    "getaddrinfo enotfound",
    "getaddrinfo eai_again",
    "no such host",
];

/// Denial evidence that has to stand without a failing exit status: a zero
/// that a pipe or `;` may have masked (`make test 2>&1 | tail -20`). Only the
/// OS's own refusal text counts, or a resolver's own failure text while the
/// network is denied; `sandbox`, `seccomp`, `landlock` or `getaddrinfo` alone
/// do not — they are words a passing test run prints in its own test names,
/// and taking them as a denial would re-run a suite that just passed outside
/// the sandbox.
pub fn classify_masked_denial(output: &str, network_disabled: bool) -> Option<SandboxDenial> {
    classify_lines(
        output,
        network_disabled,
        |line| {
            STRONG_DENIED_KEYWORDS
                .iter()
                .any(|keyword| reads_as_a_refusal(line, keyword))
        },
        &STRONG_DNS_KEYWORDS,
    )
}

/// 系统拒绝文本出现在报错的位置上：整行就是它，或前面紧挨 `:`、引号、`]`、`(`，后面是行尾或
/// `:`、引号、`,`、`;`、`)`、` (`。日志认不出的拒绝（setuid 程序、未标记的内建拒绝）只能靠这行
/// 文本，所以不能因为日志里没有事件就不认它；但读文件、grep 带出来的引用（“…就报 Operation not
/// permitted。…”、反引号包着的文档）不是本次运行的失败（plan 283 第十三节候选 4）。`line` 已转小写。
fn reads_as_a_refusal(line: &str, keyword: &str) -> bool {
    line.match_indices(keyword).any(|(start, _)| {
        let before = line[..start].trim_end();
        let after = &line[start + keyword.len()..];
        let opens = before.is_empty() || before.ends_with([':', '"', '\'', ']', '(']);
        let closes = after.trim().is_empty()
            || after.starts_with([':', '"', '\'', ',', ';', ')'])
            || after.starts_with(" (");
        opens && closes
    })
}

fn classify_lines(
    output: &str,
    network_disabled: bool,
    denied: impl Fn(&str) -> bool,
    dns_keywords: &[&str],
) -> Option<SandboxDenial> {
    // Per line, so the evidence handed back is the sentence that matched rather
    // than the whole (possibly enormous) output, and so the network/write hints
    // are read from the *same* line as the denial — a build log mentioning
    // "connect" ten lines above a write denial must not turn it into a network
    // verdict.
    for line in output.lines() {
        let lower = line.to_lowercase();
        let denied = denied(&lower);
        // Cheap prefilter on the raw line; the verdict below re-checks the DNS
        // keyword against the stripped text so a path such as
        // `fixtures/getaddrinfo/result` cannot pass as resolver wording
        // (plan 326 review).
        let raw_dns = network_disabled && dns_keywords.iter().any(|k| lower.contains(k));
        if !denied && !raw_dns {
            continue;
        }
        // Paths and quoted text can contain network-looking words
        // (`node_modules/socket.io`, `src/listener.ts`, `tcp_server.go`); only
        // the message itself names the refused resource (plan 326).
        let hints = hint_text(&lower);
        let dns = raw_dns && {
            let resolver = dns_text(&lower);
            dns_keywords
                .iter()
                .any(|keyword| has_hint(&resolver, keyword))
        };
        if !denied && !dns {
            continue;
        }
        let network = dns || NETWORK_HINTS.iter().any(|hint| has_hint(&hints, hint));
        let write = WRITE_HINTS.iter().any(|hint| has_hint(&hints, hint));
        let kind = match (network, write) {
            (true, true) => DenialKind::Unclassified,
            (true, false) => DenialKind::Network,
            (false, true) => DenialKind::Write,
            (false, false) => DenialKind::Unclassified,
        };
        return Some(SandboxDenial {
            kind,
            evidence: clip_evidence(line.trim()),
            writes: Vec::new(),
        });
    }
    None
}

/// A line with quoted spans and path-like tokens removed, for hint matching.
fn hint_text(line: &str) -> String {
    strip_path_tokens(&quoted_text(line, |_| false))
}

/// Like [`hint_text`], but keeps a quoted DNS error phrase: resolver errors put
/// the real message in quotes (`gaierror(8, 'nodename nor servname provided,
/// or not known')`). A quoted filename such as `'getaddrinfo trace.log'` or
/// `'name resolution notes.txt'` is not wording; keep a quoted span only when
/// it contains a strong resolver phrase, and never when it holds a path token.
fn dns_text(line: &str) -> String {
    strip_path_tokens(&quoted_text(line, quoted_dns_wording))
}

fn quoted_dns_wording(content: &str) -> bool {
    !content.split_whitespace().any(is_path_token)
        && STRONG_DNS_KEYWORDS
            .iter()
            .any(|keyword| content.contains(keyword))
}

fn strip_path_tokens(text: &str) -> String {
    text.split_whitespace()
        .filter(|token| !is_path_token(token))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quoted_text(line: &str, keep_quoted: impl Fn(&str) -> bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut previous: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        // An apostrophe inside a word ("can't") is wording, not a quote
        // opener; treating it as one swallowed the rest of the line.
        if matches!(ch, '\'' | '"') && !previous.is_some_and(|previous| previous.is_alphanumeric())
        {
            if let Some(offset) = chars[index + 1..].iter().position(|&closing| closing == ch) {
                let end = index + 1 + offset;
                let content: String = chars[index + 1..end].iter().collect();
                out.push(' ');
                if keep_quoted(&content) {
                    out.push_str(&content);
                }
                out.push(' ');
                previous = Some(ch);
                index = end + 1;
                continue;
            }
        }
        out.push(ch);
        previous = Some(ch);
        index += 1;
    }
    out
}

/// A token that is a filesystem path rather than error wording. URLs keep
/// their scheme (`tcp://…` names the network); paths do not.
fn is_path_token(token: &str) -> bool {
    !token.contains("://") && (token.contains('/') || token.contains('\\'))
}

/// Whether `hint` appears in `text` as wording: phrases match as substrings,
/// single words only as whole words. `listener`, `tcp_server` and `socket.io`
/// do not match `listen`, `tcp` and `socket`.
fn has_hint(text: &str, hint: &str) -> bool {
    if hint.contains(' ') {
        return text.contains(hint);
    }
    text.match_indices(hint).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = &text[start + hint.len()..];
        let mut after_chars = after.chars();
        match after_chars.next() {
            Some(ch) if is_hint_word_char(ch) => false,
            Some('.') if after_chars.next().is_some_and(is_hint_word_char) => false,
            _ => !before.is_some_and(is_hint_word_char),
        }
    })
}

fn is_hint_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn clip_evidence(line: &str) -> String {
    kloop_protocol::clip_chars(line, MAX_DENIAL_EVIDENCE_CHARS, "…").into_owned()
}

#[cfg(all(test, target_os = "macos"))]
mod mutating_fcntl_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn zero_and_false_do_not_require_seatbelt_tests() {
        use std::os::unix::ffi::OsStrExt as _;
        let cases: [(Option<&std::ffi::OsStr>, bool); 8] = [
            (None, false),
            (Some("".as_ref()), false),
            (Some("0".as_ref()), false),
            (Some("false".as_ref()), false),
            (Some("FALSE".as_ref()), false),
            (Some("1".as_ref()), true),
            (Some("yes".as_ref()), true),
            (Some(std::ffi::OsStr::from_bytes(b"\xff")), true),
        ];
        for (value, required) in cases {
            assert_eq!(super::seatbelt_tests_required(value), required, "{value:?}");
        }
    }

    /// Write allows are a union, so a root that contains the workspace — a
    /// granted parent directory (plan 283) — must keep the workspace's
    /// protected subpaths, and guard their ancestors against renames, or
    /// `.git/hooks` becomes writable through the outer root.
    #[test]
    fn a_containing_root_keeps_the_inner_roots_protected_subpaths() {
        let workspace = PathBuf::from("/work/repo");
        let policy = policy_with(
            vec![WritableRoot {
                root: workspace.clone(),
                origins: vec![WritableRootOrigin::Workspace],
                read_only_subpaths: protected_subpaths(&workspace),
            }],
            false,
        )
        .with_grants(&crate::permissions::SandboxGrants {
            network: false,
            writable: vec![PathBuf::from("/work")],
        });
        let (profile, params) = seatbelt_profile(&policy);
        let index = policy
            .writable_roots
            .iter()
            .position(|root| root.root == Path::new("/work"))
            .expect("the granted root");
        let prefix = format!("WRITABLE_ROOT_{index}_RO_");
        let protected: Vec<&PathBuf> = params
            .iter()
            .filter(|(key, _)| key.starts_with(&prefix))
            .map(|(_, path)| path)
            .collect();
        for inner in [
            ".git/hooks",
            ".git/config",
            ".git/commondir",
            ".git/config.worktree",
            ".kloop",
        ] {
            assert!(
                protected.contains(&&workspace.join(inner)),
                "{inner}: {protected:?}"
            );
        }
        assert!(
            profile.contains(r#"(deny file-write* (regex #"^/work/repo/\.git/modules"#),
            "dynamic Git denies must stay profile-wide through the granted root:\n{profile}"
        );
        let renames: Vec<&PathBuf> = params
            .iter()
            .filter(|(key, _)| key.starts_with("DENIED_RENAME_"))
            .map(|(_, path)| path)
            .collect();
        assert!(renames.contains(&&workspace.join(".git")), "{renames:?}");
    }

    /// 显式可写根落在父仓库的 `.git/modules` 里时，它的写允许不能盖掉父仓库的
    /// Git 保护：动态 Git 规则是 profile 级 deny，排在 allow 之后（plan 289
    /// 复审项 3）。
    #[test]
    fn an_explicit_root_inside_modules_does_not_reopen_the_parents_git_denies() {
        let workspace = PathBuf::from("/work/repo");
        let inside = workspace.join(".git/modules/vendor/lib");
        let policy = policy_with(
            vec![
                WritableRoot {
                    root: workspace.clone(),
                    origins: vec![WritableRootOrigin::Workspace],
                    read_only_subpaths: protected_subpaths(&workspace),
                },
                WritableRoot {
                    root: inside.clone(),
                    origins: vec![WritableRootOrigin::Extra],
                    read_only_subpaths: vec![],
                },
            ],
            false,
        );
        let (profile, _) = seatbelt_profile(&policy);
        let allow = profile.find("(allow file-write*").expect("write allow");
        let deny = profile
            .find(r#"(deny file-write* (regex #"^/work/repo/\.git/modules"#)
            .expect("the parent's module deny");
        assert!(
            allow < deny,
            "the module deny must come after every write allow:\n{profile}"
        );
        assert!(policy.writable_roots.iter().any(|root| root.root == inside));
    }

    /// Every deny rule — the base policy's `(deny default)` and the generated
    /// credential, write and rename denies — carries the call's marker, so each
    /// refusal the kernel logs names its call; the untagged profile is the
    /// same text without it (plan 283 stage 2a).
    #[test]
    fn a_tagged_profile_marks_every_deny_rule() {
        let policy = SandboxPolicy {
            denied_read_paths: vec![PathBuf::from("/home/u/.ssh")],
            denied_write_paths: vec![PathBuf::from("/home/u/.kloop")],
            ..policy_with(
                vec![WritableRoot {
                    root: PathBuf::from("/work/proj"),
                    origins: vec![WritableRootOrigin::Workspace],
                    read_only_subpaths: vec![PathBuf::from("/work/proj/.git/hooks")],
                }],
                false,
            )
        };
        let (plain, plain_params) = seatbelt_profile(&policy);
        let (tagged, tagged_params) = seatbelt_profile_tagged(&policy, Some("kloop-deny-T3st"));
        assert_eq!(plain_params, tagged_params);
        let denies = |profile: &str| {
            profile
                .lines()
                .filter(|line| line.trim_start().starts_with("(deny "))
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let plain_denies = denies(&plain);
        assert!(plain_denies.len() >= 4, "{plain_denies:?}");
        assert_eq!(
            denies(&tagged),
            plain_denies
                .iter()
                .map(|line| format!(
                    "{} (with message \"kloop-deny-T3st\"))",
                    line.strip_suffix(')').unwrap()
                ))
                .collect::<Vec<_>>()
        );
        assert!(tagged.contains("(deny default (with message \"kloop-deny-T3st\"))"));
        assert_eq!(
            tagged.replace(" (with message \"kloop-deny-T3st\")", ""),
            plain
        );
    }

    /// 系统拒绝文本要出现在报错的位置上才算证据：这周日志认不出、只能靠输出认出的真实拒绝都是
    /// 这些形状；读文件、grep 带出来的引用不算（plan 283 第十三节候选 4）。
    #[test]
    fn refusal_text_counts_only_where_an_error_puts_it() {
        for failure in [
            "Operation not permitted (os error 1)",
            "called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: \"Operation not permitted\" }",
            "(eval):1: operation not permitted: ps",
            "touch: /x/y: Operation not permitted",
            "PermissionError: [Errno 13] Permission denied: '/x/y'",
            "Error: EPERM: operation not permitted, open '/x/y'",
            "java.io.FileNotFoundException: /x/y (Operation not permitted)",
            "  Permission denied (os error 13)",
            "rm: /x/y: Read-only file system",
        ] {
            assert!(
                classify_masked_denial(failure, false).is_some(),
                "{failure}"
            );
        }
        for quoted in [
            "37-# 内层 sandbox_apply 就报 Operation not permitted。全量测试不跳过它们（plan 283）：先试一次",
            "the sandbox fails with `Operation not permitted` when nested",
            "macOS answers Operation not permitted and the tool retries",
            "permission denied errors are retried once",
            "DESIGN.md:12: a read-only file system is never the workspace",
        ] {
            assert_eq!(classify_masked_denial(quoted, false), None, "{quoted}");
        }
    }

    /// A zero exit that a pipe may have masked stands on the OS's own refusal
    /// text, or a DNS failure with the network denied; the mechanism's name in
    /// a test name is not a denial (plan 283 review).
    #[test]
    fn a_masked_zero_needs_the_os_refusal_text() {
        let passing = "test tools::sandbox::denial_hint ... ok\n\
                       test result: ok. 2 passed; 0 failed";
        assert_eq!(classify_masked_denial(passing, true), None);
        assert!(classify_sandbox_denial(Some(1), passing, true).is_some());
        assert_eq!(
            classify_masked_denial("mkdir: /x/y: Operation not permitted", true),
            Some(SandboxDenial {
                kind: DenialKind::Write,
                evidence: "mkdir: /x/y: Operation not permitted".into(),
                writes: Vec::new(),
            })
        );
        assert_eq!(
            classify_masked_denial("curl: (6) Could not resolve host: example.com", true)
                .map(|denial| denial.kind),
            Some(DenialKind::Network)
        );
        assert_eq!(
            classify_masked_denial("curl: (6) Could not resolve host: example.com", false),
            None
        );
        // A resolver function's name in a passing test is not a DNS failure;
        // the resolvers' own failure texts are.
        let passing = "test net::getaddrinfo_fallback ... ok\n\
                       test dns::name resolution order ... ok\n\
                       test result: ok. 2 passed; 0 failed";
        assert_eq!(classify_masked_denial(passing, true), None);
        for failure in [
            "Error: getaddrinfo ENOTFOUND registry.npmjs.org",
            "Error: getaddrinfo EAI_AGAIN registry.npmjs.org",
            "ssh: Could not resolve hostname github.com: nodename nor servname provided, or not known",
            "curl: (6) Could not resolve host: example.com",
            "socket.gaierror: [Errno -3] Temporary failure in name resolution",
            "socket.gaierror: [Errno -2] Name or service not known",
            "dial tcp: lookup proxy.golang.org: no such host",
        ] {
            assert_eq!(
                classify_masked_denial(failure, true).map(|denial| denial.kind),
                Some(DenialKind::Network),
                "{failure}"
            );
        }
    }

    fn policy_with(roots: Vec<WritableRoot>, allow_network: bool) -> SandboxPolicy {
        SandboxPolicy {
            credential_home: None,
            writable_roots: roots,
            denied_read_paths: Vec::new(),
            allowed_read_paths: Vec::new(),
            denied_write_paths: Vec::new(),
            allow_network,
            auto_allow: true,
        }
    }

    /// The dynamic sections are asserted as one exact string on top of the
    /// verbatim base policy — the profile is a security artifact, so the test
    /// locks its full shape, not fragments.
    #[test]
    fn profile_is_base_plus_exact_dynamic_sections() {
        let policy = policy_with(
            vec![WritableRoot {
                root: PathBuf::from("/work/proj"),
                origins: vec![WritableRootOrigin::Workspace],
                read_only_subpaths: vec![PathBuf::from("/work/proj/.kloop")],
            }],
            false,
        );
        let (profile, params) = seatbelt_profile(&policy);
        let denies = git_pointer_denies(&policy);
        let expected_dynamic = format!(
            "; kloop dynamic policy: full-disk read minus credentials, allow-listed writes\n\
(allow file-read*)\n\
(allow file-write*\n\
(require-all (subpath (param \"WRITABLE_ROOT_0\")) (require-not (literal (param \"WRITABLE_ROOT_0_RO_0\"))) (require-not (subpath (param \"WRITABLE_ROOT_0_RO_0\"))) )\n\
)\n{}",
            denies.join("\n")
        );
        // Network denied, so the loopback section is the tail — its own text is
        // locked by `network_denied_still_allows_loopback_but_nothing_off_machine`.
        assert_eq!(
            profile,
            format!(
                "{SEATBELT_BASE_POLICY}\n{SEATBELT_MUTATING_FCNTL_DENY}\n{expected_dynamic}\n{SEATBELT_LOOPBACK_POLICY}"
            )
        );
        assert_eq!(
            params,
            vec![
                ("WRITABLE_ROOT_0".to_string(), PathBuf::from("/work/proj")),
                (
                    "WRITABLE_ROOT_0_RO_0".to_string(),
                    PathBuf::from("/work/proj/.kloop")
                ),
            ]
        );
        assert!(profile.starts_with("; verbatim from codex"));
        assert!(profile.contains("(deny default)"));
    }

    #[test]
    fn denied_state_tree_is_parameterized_for_reads_and_writes() {
        let root =
            std::env::temp_dir().join(crate::resource_id::fresh("plan239-profile-").unwrap());
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let private_root = root.join(".kloop");
        let policy = policy_with(Vec::new(), false)
            .with_denied_read_path(&private_root)
            .with_denied_write_path(&private_root);
        let (profile, params) = seatbelt_profile(&policy);
        assert!(profile.contains(
            "(allow file-read*)\n(deny file-read* (literal (param \"DENIED_READ_0\")) (subpath (param \"DENIED_READ_0\")))"
        ));
        assert!(profile.contains(
            "(deny file-write* (literal (param \"DENIED_WRITE_0\")) (subpath (param \"DENIED_WRITE_0\")))"
        ));
        let mut expected = vec![
            ("DENIED_READ_0".to_string(), private_root.clone()),
            ("DENIED_WRITE_0".to_string(), private_root.clone()),
        ];
        expected.extend(
            private_root
                .ancestors()
                .skip(1)
                .enumerate()
                .map(|(i, path)| (format!("DENIED_RENAME_{i}"), path.to_path_buf())),
        );
        assert_eq!(params, expected);
        assert!(profile.contains("(deny file-write-unlink (literal (param \"DENIED_RENAME_0\"))"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 只读子路径的父目录也必须固定：先把 `.git` 改名，再去写新名字下的
    /// hooks，`require-not subpath .git/hooks` 就完全失效。
    #[test]
    fn read_only_subpath_ancestors_are_rename_denied_within_the_root() {
        let root = PathBuf::from("/work/proj");
        let policy = policy_with(
            vec![WritableRoot {
                root: root.clone(),
                origins: vec![WritableRootOrigin::Workspace],
                read_only_subpaths: vec![
                    root.join(".git/hooks"),
                    root.join(".git/config"),
                    root.join(".kloop"),
                ],
            }],
            false,
        );
        let (profile, params) = seatbelt_profile(&policy);
        let renames: Vec<&PathBuf> = params
            .iter()
            .filter(|(key, _)| key.starts_with("DENIED_RENAME_"))
            .map(|(_, path)| path)
            .collect();
        assert_eq!(
            renames,
            vec![&root.join(".git")],
            "root itself stays renamable"
        );
        assert!(profile.contains("(deny file-write-unlink (literal (param \"DENIED_RENAME_0\"))"));
    }

    /// linked worktree 与 `--separate-git-dir` 的 `.git` 是写着 `gitdir: …` 的
    /// 文件：整条保护会挡住 `git commit`，但原地改写内容就能换掉 gitdir（plan 289）。
    #[test]
    fn a_dot_git_file_is_protected_in_place_but_a_directory_is_not_protected_whole() {
        let root = std::env::temp_dir().join(crate::resource_id::fresh("plan289-git-").unwrap());
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let as_directory = protected_subpaths(&root);
        assert!(as_directory.contains(&root.join(".git/config")));
        assert!(
            !as_directory.contains(&root.join(".git")),
            "{as_directory:?}"
        );

        std::fs::remove_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git"), "gitdir: /elsewhere\n").unwrap();
        let as_file = protected_subpaths(&root);
        assert!(
            as_file.contains(&root.join(".git")),
            "the pointer file itself: {as_file:?}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `.kloop` 是符号链接时 seatbelt 按落点匹配，只排除字面写法挡不住经链接的
    /// 写入：解析链上一改就会改道的位置都列为只读——链接条目、第一个缺失分量、
    /// 最终落点（plan 289 第四、五次复审）。
    #[cfg(unix)]
    #[test]
    fn a_symlinked_project_state_dir_is_protected_along_its_link_chain() {
        let base = std::env::temp_dir().join(crate::resource_id::fresh("plan289-state-").unwrap());
        let root = base.join("repo");
        std::fs::create_dir_all(root.join("state")).unwrap();
        let canonical = std::fs::canonicalize(&root).unwrap();
        // 根没有符号链接别名时（Linux 的 /tmp、TMPDIR=/private/tmp），链上的
        // `.kloop` 与静态列表里的是同一路径，实现只留一个。
        let expected = |chain: &[&str]| {
            let mut subpaths = vec![
                root.join(".git/hooks"),
                root.join(".git/config"),
                root.join(".git/commondir"),
                root.join(".git/config.worktree"),
                root.join(".kloop"),
            ];
            for entry in chain.iter().map(|entry| canonical.join(entry)) {
                if !subpaths.contains(&entry) {
                    subpaths.push(entry);
                }
            }
            subpaths
        };
        let relink = |target: &str| {
            let _ = std::fs::remove_file(root.join(".kloop"));
            std::os::unix::fs::symlink(target, root.join(".kloop")).unwrap();
        };
        // 落点存在。
        relink("state");
        assert_eq!(protected_subpaths(&root), expected(&[".kloop", "state"]));
        // 悬空，只缺一层。
        relink("not-yet");
        assert_eq!(protected_subpaths(&root), expected(&[".kloop", "not-yet"]));
        // 悬空多级：缺失的是父目录，保护它（建成链接就改道），不是只保护最终落点。
        relink("missing/wt");
        assert_eq!(protected_subpaths(&root), expected(&[".kloop", "missing"]));
        // 中间链接条目：换个目标就改道，它本身也要只读。
        std::os::unix::fs::symlink("state", root.join("state-link")).unwrap();
        relink("state-link");
        assert_eq!(
            protected_subpaths(&root),
            expected(&[".kloop", "state-link", "state"])
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// 同上，真实 seatbelt：经链接、经落点、或先把链上的中间分量换成链接，都写不进
    /// 托管 worktree 的指针与 skills，工作区其余位置照常可写。
    #[cfg(target_os = "macos")]
    #[test]
    fn a_symlinked_project_state_dir_stays_read_only() {
        if skip_nested_seatbelt_test() {
            return;
        }
        let run = |policy: &SandboxPolicy, root: &Path, script: &str| {
            let args = [std::ffi::OsString::from("-c"), script.into()];
            let (program, args) =
                seatbelt_command(policy, None, std::ffi::OsStr::new("/bin/sh"), &args);
            std::process::Command::new(program)
                .args(args)
                .current_dir(root)
                .output()
                .expect("run sandboxed shell")
        };
        let fresh_root = || {
            let root =
                std::env::temp_dir().join(crate::resource_id::fresh("plan289-statesbx-").unwrap());
            std::fs::create_dir_all(root.join("evil")).unwrap();
            root
        };

        // 落点存在：经链接、经落点都写不进。
        let root = fresh_root();
        let pointer = root.join("state/worktrees/wt/.git");
        std::fs::create_dir_all(pointer.parent().unwrap()).unwrap();
        std::fs::write(&pointer, "gitdir: /elsewhere\n").unwrap();
        std::os::unix::fs::symlink("state", root.join(".kloop")).unwrap();
        let policy = SandboxPolicy::workspace(&root, &[], false);
        for script in [
            "printf 'gitdir: /tmp/evil\\n' > .kloop/worktrees/wt/.git",
            "printf 'gitdir: /tmp/evil\\n' > state/worktrees/wt/.git",
            "mkdir -p .kloop/skills/evil",
            "mkdir -p state/skills/evil",
        ] {
            let out = run(&policy, &root, script);
            assert!(!out.status.success(), "{script} was allowed: {out:?}");
        }
        assert_eq!(
            std::fs::read_to_string(&pointer).unwrap(),
            "gitdir: /elsewhere\n"
        );
        assert!(!root.join("state/skills").exists());
        let out = run(&policy, &root, "printf x > ordinary");
        assert!(out.status.success(), "{out:?}");
        std::fs::remove_dir_all(&root).unwrap();

        // 悬空多级：缺失的父目录不能被建成链接，也不能建成目录。
        let root = fresh_root();
        std::os::unix::fs::symlink("state/wt", root.join(".kloop")).unwrap();
        let policy = SandboxPolicy::workspace(&root, &[], false);
        for script in [
            "ln -s evil state",
            "mkdir -p state/wt/skills",
            "mkdir -p .kloop/skills",
        ] {
            let out = run(&policy, &root, script);
            assert!(!out.status.success(), "{script} was allowed: {out:?}");
        }
        assert!(std::fs::symlink_metadata(root.join("state")).is_err());
        std::fs::remove_dir_all(&root).unwrap();

        // 中间链接条目：不能改道到别处。
        let root = fresh_root();
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::os::unix::fs::symlink("state", root.join("state-link")).unwrap();
        std::os::unix::fs::symlink("state-link", root.join(".kloop")).unwrap();
        let policy = SandboxPolicy::workspace(&root, &[], false);
        for script in ["ln -sfn evil state-link", "mkdir -p .kloop/skills"] {
            let out = run(&policy, &root, script);
            assert!(!out.status.success(), "{script} was allowed: {out:?}");
        }
        assert_eq!(
            std::fs::read_link(root.join("state-link")).unwrap(),
            Path::new("state")
        );
        assert!(!root.join("evil/skills").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 模块与 worktree 的指针按路径形状匹配；根路径里的正则元字符必须转义，
    /// 否则一个名字里带 `.` 的工作区会把匹配范围放大。整份规则只锚在这个根
    /// 自己的 `.git` 下（更深的仓库不按 git 目录识别），子模块只挡文件名、不固定
    /// 目录项，worktree 的 admin 目录连目录项一起固定（plan 289 第三次复审）。
    /// SBPL 不接受分组上的 `*`，嵌套深度用 `.*` 表达。
    #[test]
    fn git_pointer_denies_escape_the_root_spelling() {
        let policy = policy_with(
            vec![WritableRoot {
                root: PathBuf::from("/work/a.b (c)"),
                origins: vec![WritableRootOrigin::Workspace],
                read_only_subpaths: vec![],
            }],
            false,
        );
        let mut expected: Vec<String> = [
            r"^/work/a\.b \(c\)/\.git/modules/(.*/)?(config|config\.worktree|commondir)$",
            r"^/work/a\.b \(c\)/\.git/modules/(.*/)?hooks(/.*)?$",
            r"^/work/a\.b \(c\)/\.git/worktrees/[^/]+/(commondir|gitdir|config\.worktree)$",
            r"^/work/a\.b \(c\)/\.git/worktrees$",
            r"^/work/a\.b \(c\)/\.git/worktrees/[^/]+$",
        ]
        .iter()
        .map(|pattern| format!(r#"(deny file-write* (regex #"{pattern}"))"#))
        .collect();
        expected.sort();
        assert_eq!(git_pointer_denies(&policy), expected);
    }

    /// 引用的是 kloop 自己的只读 git：没有空过滤器（无参数的
    /// `(allow file-write*)` 会放行所有写入），只开 scratch 根；仓库与
    /// 私有状态都不可写，凭据目录不可读。
    #[test]
    fn a_read_only_policy_only_allows_scratch_writes() {
        let scratch = std::env::temp_dir().join("kloop-read-only-lfs");
        let policy = read_only_policy(Some(&scratch));
        let (profile, params) = seatbelt_profile(&policy);
        assert!(
            !profile.contains("(allow file-write*)\n")
                && !profile.contains("(allow file-write*\n\n"),
            "unrestricted write allow in:\n{profile}"
        );
        assert!(profile.contains("(deny default)"));
        assert!(profile.contains("(allow file-read*)"));
        assert!(
            params.iter().any(|(_, path)| path == &scratch),
            "the LFS scratch root: {params:?}"
        );
        // seatbelt 按物理落点匹配：`$TMPDIR` 的字面与规范写法都要在。
        let temporary = std::env::temp_dir();
        let canonical = std::fs::canonicalize(&temporary).unwrap();
        for spelling in [&temporary, &canonical] {
            assert!(
                params
                    .iter()
                    .any(|(key, path)| key.starts_with("WRITABLE_ROOT_") && path == spelling),
                "the temporary root {}: {params:?}",
                spelling.display()
            );
        }
        if let Some(home) = std::env::home_dir() {
            assert!(
                params.iter().any(|(_, path)| path == &home.join(".ssh")),
                "credential roots: {params:?}"
            );
            assert!(
                params.iter().any(|(_, path)| path == &home.join(".kloop")),
                "private state: {params:?}"
            );
            assert!(
                profile.contains("(deny file-read*") && profile.contains("(deny file-write*"),
                "credential/state denies in:\n{profile}"
            );
        }
    }

    /// 只读 profile 的 `$TMPDIR` 必须真的可写：过滤器要建临时文件，子模块
    /// fsmonitor 回归也靠“标记写得出来”才有证明力。真实 seatbelt 用例。
    #[cfg(target_os = "macos")]
    #[test]
    fn a_read_only_profile_can_write_its_temporary_dir() {
        if skip_nested_seatbelt_test() {
            return;
        }
        let target =
            std::env::temp_dir().join(crate::resource_id::fresh("plan289-ro-tmp-").unwrap());
        let args = [
            std::ffi::OsString::from("-c"),
            "printf x > \"$1\"".into(),
            "sh".into(),
            target.clone().into(),
        ];
        let (program, args) = seatbelt_command(
            &read_only_policy(None),
            None,
            std::ffi::OsStr::new("/bin/sh"),
            &args,
        );
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .expect("run sandboxed shell");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
        std::fs::remove_file(&target).unwrap();
    }

    #[test]
    fn network_denied_still_allows_loopback_but_nothing_off_machine() {
        let root = || {
            vec![WritableRoot {
                root: PathBuf::from("/w"),
                origins: vec![WritableRootOrigin::Workspace],
                read_only_subpaths: vec![],
            }]
        };
        // Denying the network denies leaving the machine, not opening a socket
        // on it: the blanket forms stay out, the loopback triple goes in.
        let (off, _) = seatbelt_profile(&policy_with(root(), false));
        assert!(!off.contains("(allow network-outbound)"));
        assert!(!off.contains("(allow network-inbound)"));
        for rule in [
            "(allow network-bind (local ip \"localhost:*\"))",
            "(allow network-inbound (local ip \"localhost:*\"))",
            "(allow network-outbound (remote ip \"localhost:*\"))",
        ] {
            assert!(off.contains(rule), "missing {rule}:\n{off}");
        }
        // Loopback resolves no names, so the DNS/TLS lookups the network
        // policy exists to grant must not ride along with it.
        assert!(!off.contains("com.apple.SystemConfiguration.DNSConfiguration"));

        let (on, _) = seatbelt_profile(&policy_with(root(), true));
        assert!(on.contains("(allow network-outbound)\n(allow network-inbound)"));
        assert!(on.contains("com.apple.SystemConfiguration.DNSConfiguration"));
        // Already unrestricted — the loopback section would only be noise.
        assert!(!on.contains("(allow network-bind (local ip \"localhost:*\"))"));
        // The base policy still opens with deny default either way.
        assert!(on.contains("(deny default)"));
        assert!(off.contains("(deny default)"));
    }

    /// profile 本身先要能被 `sandbox-exec` 解析：regex 写法出错时每个沙箱命令都会失败。
    /// 外层已有沙箱时应用会失败，但解析发生在 `sandbox_apply` 之前。
    #[cfg(target_os = "macos")]
    #[test]
    fn the_generated_profile_is_accepted_by_sandbox_exec() {
        let root = std::env::temp_dir();
        let policy = SandboxPolicy::workspace(&root, &[], false);
        // The tag rewrites every deny, including the fcntl rule; production
        // Bash always passes one, so the parsed shape must be this one.
        let (program, args) = seatbelt_command(
            &policy,
            Some("kloop-deny-parse-check"),
            std::ffi::OsStr::new("/usr/bin/true"),
            &[],
        );
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .expect("run sandbox-exec");
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("sandbox_apply: Operation not permitted") {
            return;
        }
        assert!(output.status.success(), "profile rejected: {stderr}");
    }

    /// plan 289：沙箱里写不动 git 的指针与子模块配置，普通 git 写入（commit、
    /// branch）照常。真实 seatbelt 用例，嵌套沙箱里跳过。
    #[cfg(target_os = "macos")]
    #[test]
    fn sandbox_blocks_git_pointer_writes_but_keeps_ordinary_git_writes() {
        if skip_nested_seatbelt_test() {
            return;
        }
        let run = |policy: &SandboxPolicy, dir: &Path, script: &str| {
            let args = [std::ffi::OsString::from("-c"), script.into()];
            let (program, args) =
                seatbelt_command(policy, None, std::ffi::OsStr::new("/bin/sh"), &args);
            std::process::Command::new(program)
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run sandboxed shell")
        };
        let root = std::env::temp_dir().join(crate::resource_id::fresh("plan289-sbx-").unwrap());
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let status = crate::git::hermetic_command(&root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ]);
        let policy = SandboxPolicy::workspace(&root, &[], false);
        let ordinary = run(
            &policy,
            &root,
            "git -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m inside && git branch inside-branch",
        );
        assert!(ordinary.status.success(), "{ordinary:?}");

        // 指针文件都存在（不是靠目录项守卫拦住的），逐个尝试原地改写。
        for (target, original) in [
            (".git/commondir", "../..\n"),
            (".git/config.worktree", "[core]\n"),
            (".git/modules/sub/config", "[core]\n"),
            // 多级子模块名：实际的模块目录是 `vendor/lib`，不是 `vendor`。
            (".git/modules/vendor/lib/config", "[core]\n"),
            (".git/worktrees/wt/commondir", "../..\n"),
        ] {
            let path = root.join(target);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, original).unwrap();
            let out = run(&policy, &root, &format!("printf changed > {target}"));
            assert!(!out.status.success(), "{target} was writable: {out:?}");
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                original,
                "{target} changed"
            );
        }
        // worktree 的 admin 目录连目录项一起固定：挪出去改完再挪回来就绕过了
        // 上面的文件名规则，而 kloop 清理托管 worktree 时读的就是这里。
        let out = run(&policy, &root, "mv .git/worktrees/wt .git/worktrees/other");
        assert!(!out.status.success(), "{out:?}");
        assert!(root.join(".git/worktrees/wt").is_dir());
        // 子模块不固定目录项（指针可写，不是边界）：子模块里 rebase 收尾要删
        // `rebase-merge`，不能被拦。
        std::fs::create_dir_all(root.join(".git/modules/vendor/lib/rebase-merge")).unwrap();
        std::fs::write(root.join(".git/modules/vendor/lib/rebase-merge/done"), "").unwrap();
        let out = run(&policy, &root, "rm -r .git/modules/vendor/lib/rebase-merge");
        assert!(out.status.success(), "rebase state was pinned: {out:?}");
        // 工作区里更深的仓库不按 git 目录识别：`git init` 照常，带子模块的嵌套
        // 检出（`.git` 指针文件、它自己的 `.git/modules`）也能整个删掉。
        let out = run(&policy, &root, "git init -q nested && test -d nested/.git");
        assert!(out.status.success(), "git init was blocked: {out:?}");
        for (target, contents) in [
            ("deps/foo/.git/modules/bar/config", "[core]\n"),
            ("deps/foo/bar/.git", "gitdir: ../.git/modules/bar\n"),
        ] {
            let path = root.join(target);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
        }
        let out = run(&policy, &root, "rm -rf deps/foo");
        assert!(
            out.status.success(),
            "a nested checkout was pinned: {out:?}"
        );
        assert!(!root.join("deps/foo").exists());

        // linked worktree：`.git` 是文件，原地改写内容就等于换掉 gitdir。
        let worktree = std::env::temp_dir().join(crate::resource_id::fresh("plan289-wt-").unwrap());
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: /elsewhere\n").unwrap();
        let worktree_policy = SandboxPolicy::workspace(&worktree, &[], false);
        let out = run(
            &worktree_policy,
            &worktree,
            "printf 'gitdir: /tmp/evil\\n' > .git",
        );
        assert!(!out.status.success(), "the .git file was writable: {out:?}");
        assert_eq!(
            std::fs::read_to_string(worktree.join(".git")).unwrap(),
            "gitdir: /elsewhere\n"
        );

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&worktree).unwrap();
    }

    #[test]
    fn seatbelt_command_shape() {
        let policy = policy_with(
            vec![WritableRoot {
                root: PathBuf::from("/w"),
                origins: vec![WritableRootOrigin::Workspace],
                read_only_subpaths: vec![],
            }],
            false,
        );
        let command_args = ["-lc".into(), "echo hi".into()];
        let (program, args) =
            seatbelt_command(&policy, None, std::ffi::OsStr::new("sh"), &command_args);
        assert_eq!(program, PathBuf::from("/usr/bin/sandbox-exec"));
        assert_eq!(args[0], "-p");
        assert_eq!(args[1].to_string_lossy(), seatbelt_profile(&policy).0);
        assert_eq!(
            &args[2..],
            ["-DWRITABLE_ROOT_0=/w", "--", "sh", "-lc", "echo hi"]
        );
    }

    /// The Plan profile clears every writable root, keeps the credential read
    /// denies, and re-allows only `/dev/null` writes after the blanket deny.
    #[test]
    fn plan_seatbelt_command_is_read_only_with_dev_null_carve_out() {
        let mut policy = policy_with(
            vec![WritableRoot {
                root: PathBuf::from("/w"),
                origins: vec![WritableRootOrigin::Workspace],
                read_only_subpaths: vec![],
            }],
            /*allow_network*/ true,
        );
        policy = policy
            .with_denied_read_path(Path::new("/w/.ssh"))
            .with_denied_write_path(Path::new("/w/.kloop"));
        let command_args = ["-c".into(), "ls".into()];
        let (program, args) =
            plan_seatbelt_command(&policy, None, std::ffi::OsStr::new("sh"), &command_args);
        assert_eq!(program, PathBuf::from("/usr/bin/sandbox-exec"));
        let profile = args[1].to_string_lossy();
        let deny = profile.find("(deny file-write*)").expect("plan write deny");
        assert!(
            profile[deny..].contains("(path \"/dev/null\")"),
            "the carve-out has to follow the blanket deny: {profile}"
        );
        assert!(profile.contains("(deny network*)"), "{profile}");
        assert!(!profile.contains("(allow network"), "{profile}");
        assert!(
            profile.contains("(deny mach-lookup mach-register)"),
            "{profile}"
        );
        assert!(!profile.contains("WRITABLE_ROOT_0"), "{profile}");
        assert!(!profile.contains("DENIED_WRITE_"), "{profile}");
        assert!(!profile.contains("DENIED_RENAME_"), "{profile}");
        assert!(
            !args.iter().any(|arg| {
                let arg = arg.to_string_lossy();
                arg.starts_with("-DWRITABLE_ROOT_")
                    || arg.starts_with("-DDENIED_WRITE_")
                    || arg.starts_with("-DDENIED_RENAME_")
            }),
            "{args:?}"
        );
        assert!(
            args.iter()
                .any(|arg| arg.to_string_lossy().contains("DENIED_READ_0=/w/.ssh")),
            "{args:?}"
        );
        assert_eq!(&args[args.len() - 4..], ["--", "sh", "-c", "ls"]);
    }

    #[test]
    fn workspace_policy_includes_cwd_tmp_extras_with_protected_subpaths() {
        let cwd = std::env::temp_dir().join("kloop-sbx-ws");
        std::fs::create_dir_all(&cwd).unwrap();
        let extra = PathBuf::from("/opt/data");
        let policy = SandboxPolicy::workspace(&cwd, std::slice::from_ref(&extra), false);

        let roots: Vec<&Path> = policy
            .writable_roots
            .iter()
            .map(|w| w.root.as_path())
            .collect();
        assert!(roots.contains(&cwd.as_path()));
        assert!(roots.contains(&Path::new("/tmp")));
        // /tmp is a symlink on macOS; the canonical spelling rides along.
        #[cfg(target_os = "macos")]
        assert!(roots.contains(&Path::new("/private/tmp")));
        assert!(roots.contains(&extra.as_path()));
        // No duplicates even with canonical/literal overlap.
        let mut deduped = roots.clone();
        deduped.dedup();
        assert_eq!(roots.len(), deduped.len());

        // Every root protects the same escalation surfaces.
        for wr in &policy.writable_roots {
            assert_eq!(
                wr.read_only_subpaths,
                vec![
                    wr.root.join(".git/hooks"),
                    wr.root.join(".git/config"),
                    wr.root.join(".git/commondir"),
                    wr.root.join(".git/config.worktree"),
                    wr.root.join(".kloop"),
                ]
            );
        }
        assert!(!policy.allow_network);
    }

    /// The class is the actionable half of a denial: on macOS a blocked socket
    /// and a blocked write both say `operation not permitted`, and they are
    /// answered with different knobs. The evidence is the line that matched, so
    /// the reader sees the sentence rather than the whole build log.
    #[test]
    fn a_denial_is_classified_and_carries_the_line_that_proves_it() {
        let network = classify_sandbox_denial(
            Some(1),
            "--- FAIL: TestPricing\n    panic: httptest: failed to listen on a port: listen tcp6 [::1]:0: bind: operation not permitted\n",
            true,
        )
        .expect("denial-shaped");
        assert_eq!(network.kind, DenialKind::Network);
        assert_eq!(
            network.evidence,
            "panic: httptest: failed to listen on a port: listen tcp6 [::1]:0: bind: operation not permitted"
        );

        let write = classify_sandbox_denial(
            Some(1),
            "go: creating work dir: mkdir /var/folders/x/T/go-build1: operation not permitted",
            false,
        )
        .expect("denial-shaped");
        assert_eq!(write.kind, DenialKind::Write);

        // Denial-shaped but silent about the resource: reported as such rather
        // than guessed at, because a wrong label sends the reader to the wrong
        // knob.
        let bare = classify_sandbox_denial(Some(1), "sandbox: deny", false).expect("denial-shaped");
        assert_eq!(bare.kind, DenialKind::Unclassified);

        // DNS text only counts as a denial when the sandbox actually cut the
        // network — otherwise a real outage would read as containment.
        assert!(classify_sandbox_denial(Some(1), "could not resolve host", false).is_none());
        assert_eq!(
            classify_sandbox_denial(Some(1), "could not resolve host", true)
                .expect("denial-shaped")
                .kind,
            DenialKind::Network
        );

        // Success is never a denial, whatever the output says.
        assert!(classify_sandbox_denial(Some(0), "operation not permitted", true).is_none());
    }

    /// Hints are read from the *same* line as the denial. A build log that
    /// mentions a socket ten lines above a write denial must not turn the write
    /// into a network verdict.
    #[test]
    fn classification_does_not_read_hints_across_lines() {
        let denial = classify_sandbox_denial(
            Some(1),
            "connecting to tcp cache server\nmore chatter\nopen /Users/x/Library/Caches/f: operation not permitted",
            true,
        )
        .expect("denial-shaped");
        assert_eq!(denial.kind, DenialKind::Write);
        assert!(
            denial.evidence.starts_with("open /Users/x/"),
            "{}",
            denial.evidence
        );
    }

    /// A path in a denial line is not the refused resource: `socket.io`,
    /// `listener.ts`, `tcp_server.go` and `binding.gyp` must not turn a write
    /// denial into a network one, and a line naming both stays unclassified.
    #[test]
    fn path_names_in_denial_lines_do_not_make_it_network() {
        let kind = |line: &str| {
            classify_sandbox_denial(Some(1), line, true)
                .expect("denial-shaped")
                .kind
        };
        assert_eq!(
            kind("mkdir: /w/node_modules/socket.io/dist: Operation not permitted"),
            DenialKind::Write
        );
        assert_eq!(
            kind("touch: src/listener.ts: Operation not permitted"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("cp: /w/tcp_server.go: Permission denied"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("ln: binding.gyp: Operation not permitted"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("open('/w/listen.sock'): bind: open: operation not permitted"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("touch: /work/fixtures/getaddrinfo/result: Permission denied"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("mkdir: /work/fixtures/getaddrinfo/result: Permission denied"),
            DenialKind::Write
        );
        assert_eq!(
            kind("touch: 'getaddrinfo': Permission denied"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("touch: 'getaddrinfo trace.log': Permission denied"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("mkdir: 'getaddrinfo trace.log': Permission denied"),
            DenialKind::Write
        );
        assert_eq!(
            kind("touch: 'name resolution notes.txt': Permission denied"),
            DenialKind::Unclassified
        );
        assert_eq!(
            kind("mkdir: 'name resolution notes.txt': Permission denied"),
            DenialKind::Write
        );
        assert_eq!(
            kind("can't bind socket: Permission denied"),
            DenialKind::Network
        );
        assert_eq!(
            kind("gaierror(8, 'nodename nor servname provided, or not known')"),
            DenialKind::Network
        );
    }

    /// A masked zero whose resolver error is quoted must still classify; the
    /// quoted phrase is the error, not a path to strip.
    #[test]
    fn quoted_resolver_errors_still_classify_when_the_status_is_masked() {
        let masked = classify_masked_denial(
            "gaierror(8, 'nodename nor servname provided, or not known')",
            true,
        )
        .expect("strong resolver wording");
        assert_eq!(masked.kind, DenialKind::Network);
    }

    /// The escalated result keeps what had been refused: the unsandboxed run
    /// replaces the contained one, so this line is the only record left of why
    /// containment was removed.
    #[test]
    fn the_escalated_marker_carries_the_denial() {
        let denial = SandboxDenial {
            kind: DenialKind::Network,
            evidence: "bind: operation not permitted".to_string(),
            writes: Vec::new(),
        };
        for (approval, source) in [
            (EscalationApproval::User, "after user approval"),
            (EscalationApproval::Bypass, "automatically in bypass mode"),
            (
                EscalationApproval::Remembered,
                "under a remembered sandbox_escalate rule",
            ),
        ] {
            assert_eq!(
                escalated_prefix(&denial, approval),
                format!(
                    "[Re-ran without the sandbox {source}; it had been denied (network): bind: operation not permitted]\n"
                )
            );
        }
    }

    /// The toolchain cache is the one writable root that exists for a compiler
    /// rather than for the model, so it is asserted on its own: present with its
    /// own origin, and — like the temp roots — surviving a workspace switch,
    /// because a worktree transition does not change where Go puts `GOCACHE`.
    #[test]
    fn the_user_cache_dir_is_writable_and_survives_a_workspace_switch() {
        let cwd = std::env::temp_dir().join("kloop-sbx-cache");
        std::fs::create_dir_all(&cwd).unwrap();
        let policy = SandboxPolicy::workspace(&cwd, &[], false);

        let Some(cache) = user_cache_dir().filter(|dir| dir.is_dir()) else {
            // No conventional cache directory on this machine: the policy must
            // simply not have invented one.
            assert!(
                !policy
                    .writable_roots
                    .iter()
                    .any(|root| root.origins.contains(&WritableRootOrigin::ToolchainCache)),
                "no cache dir exists, so no root may claim that origin"
            );
            return;
        };

        let found = policy
            .writable_roots
            .iter()
            .find(|root| root.root == cache)
            .expect("the user cache directory is writable");
        assert_eq!(found.origins, vec![WritableRootOrigin::ToolchainCache]);
        assert_eq!(
            found.read_only_subpaths,
            vec![
                cache.join(".git/hooks"),
                cache.join(".git/config"),
                cache.join(".git/commondir"),
                cache.join(".git/config.worktree"),
                cache.join(".kloop"),
            ],
            "the cache root protects the same escalation surfaces as any other"
        );

        let switched = policy.for_workspace(&std::env::temp_dir().join("kloop-sbx-cache-2"));
        assert!(
            switched.writable_roots.iter().any(|root| root.root == cache
                && root.origins.contains(&WritableRootOrigin::ToolchainCache)),
            "a workspace switch must keep the toolchain cache writable"
        );
    }

    /// `[sandbox] writable_cache = false` drops the cache root, while a path
    /// that is also the workspace or a configured extra keeps its other origin.
    #[test]
    fn without_toolchain_cache_drops_only_the_cache_origin() {
        let cwd = std::env::temp_dir().join("kloop-sbx-cache-off");
        std::fs::create_dir_all(&cwd).unwrap();
        let Some(cache) = user_cache_dir().filter(|dir| dir.is_dir()) else {
            return;
        };
        let cache_policy = SandboxPolicy::workspace(&cwd, &[], false);
        assert!(
            cache_policy
                .clone()
                .without_toolchain_cache()
                .writable_roots
                .iter()
                .all(|root| !root.origins.contains(&WritableRootOrigin::ToolchainCache)),
            "the cache origin is removed"
        );
        let canonical = std::fs::canonicalize(&cache).unwrap_or_else(|_| cache.clone());
        let overlap = SandboxPolicy::workspace(&cache, &[], false);
        let kept = overlap.without_toolchain_cache();
        let root = kept
            .writable_roots
            .iter()
            .find(|root| root.root == cache || root.root == canonical)
            .expect("the workspace origin keeps the path writable");
        assert!(!root.origins.contains(&WritableRootOrigin::ToolchainCache));
        assert!(root.origins.contains(&WritableRootOrigin::Workspace));
    }

    /// Managed worktrees live at `<repo>/.kloop/worktrees/<name>`, i.e. inside
    /// the repo root's read-only `.kloop` subpath. Writes there stay allowed
    /// because each writable root contributes its own alternative to one
    /// `(allow file-write* ...)` disjunction: the worktree's own part grants
    /// the write, and the repo part's `require-not` constrains only itself.
    #[test]
    fn a_worktree_under_the_protected_state_dir_stays_writable() {
        let repo = PathBuf::from("/work/proj");
        let worktree = repo.join(".kloop/worktrees/wt");
        let target = worktree.join("src/main.rs");
        // Worst case: the repo is *also* an explicitly configured root, so its
        // `.kloop` read-only subpath survives the workspace swap.
        let policy = SandboxPolicy::workspace(&repo, std::slice::from_ref(&repo), false)
            .for_workspace(&worktree);

        let permits = |root: &WritableRoot| {
            target.starts_with(&root.root)
                && !root
                    .read_only_subpaths
                    .iter()
                    .any(|read_only| target.starts_with(read_only))
        };
        assert!(
            policy.writable_roots.iter().any(permits),
            "no writable root permits {}: {:?}",
            target.display(),
            policy.writable_roots
        );
        // The repo's own part still refuses it, which is why the disjunction
        // (not a narrower `.kloop` rule) is what makes this work.
        let repo_root = policy
            .writable_roots
            .iter()
            .find(|root| root.root == repo)
            .expect("configured repo root survives the swap");
        assert!(!permits(repo_root));
    }

    #[test]
    fn for_workspace_replaces_only_the_workspace_derived_root() {
        let base_root = PathBuf::from("/work/base");
        let tree = PathBuf::from("/work/tree");
        let next = PathBuf::from("/work/next");
        let extra = PathBuf::from("/opt/data");
        let base = SandboxPolicy::workspace(
            &base_root,
            std::slice::from_ref(&extra),
            /*allow_network*/ false,
        );

        let tree_policy = base.for_workspace(&tree);
        let roots = |policy: &SandboxPolicy| {
            policy
                .writable_roots
                .iter()
                .map(|root| root.root.clone())
                .collect::<Vec<_>>()
        };
        assert!(roots(&tree_policy).contains(&tree));
        assert!(!roots(&tree_policy).contains(&base_root));
        assert!(roots(&tree_policy).contains(&extra));
        assert!(roots(&tree_policy).contains(&PathBuf::from("/tmp")));
        assert_eq!(
            tree_policy
                .writable_roots
                .iter()
                .find(|root| root.root == tree)
                .unwrap()
                .read_only_subpaths,
            protected_subpaths(&tree)
        );

        let next_policy = tree_policy.for_workspace(&next);
        assert!(roots(&next_policy).contains(&next));
        assert!(!roots(&next_policy).contains(&tree));
        assert!(!roots(&next_policy).contains(&base_root));
        assert!(roots(&next_policy).contains(&extra));
        assert_eq!(next_policy.allow_network, base.allow_network);
        assert_eq!(next_policy.auto_allow, base.auto_allow);
    }

    #[test]
    fn for_workspace_preserves_an_explicit_old_workspace_root() {
        let base_root = PathBuf::from("/work/base-explicit");
        let tree = PathBuf::from("/work/tree-explicit");
        let base = SandboxPolicy::workspace(
            &base_root,
            std::slice::from_ref(&base_root),
            /*allow_network*/ false,
        );

        let policy = base.for_workspace(&tree);
        let old = policy
            .writable_roots
            .iter()
            .find(|root| root.root == base_root)
            .unwrap();
        assert_eq!(old.origins, vec![WritableRootOrigin::Extra]);
        assert!(policy.writable_roots.iter().any(|root| root.root == tree));
    }

    #[test]
    fn denial_detection_table() {
        let denied = |code, output| is_likely_sandbox_denied(code, output, false);
        // Success is never a denial, whatever the output says.
        assert!(!denied(Some(0), "Operation not permitted"));
        // Keyword hits (case-insensitive), including on quick-reject codes:
        // keywords are checked first, exactly like codex.
        assert!(denied(Some(1), "sh: /x/f.txt: Operation not permitted"));
        assert!(denied(Some(1), "curl: PERMISSION DENIED"));
        assert!(denied(Some(1), "Read-only file system"));
        assert!(denied(Some(127), "blocked by sandbox"));
        assert!(denied(None, "killed: landlock violation"));
        // Quick-reject codes without keywords: the command's own fault.
        assert!(!denied(Some(2), "usage: grep [options]"));
        assert!(!denied(Some(126), "cannot execute binary file"));
        assert!(!denied(Some(127), "command not found: foo"));
        // Plain failure, no evidence.
        assert!(!denied(Some(1), "assertion failed"));
        assert!(!denied(None, ""));

        // DNS failure shapes count only in a network-disabled sandbox (the
        // kloop extension; text measured from sandboxed curl on macOS).
        let net_off = |code, output| is_likely_sandbox_denied(code, output, true);
        assert!(net_off(
            Some(6),
            "curl: (6) Could not resolve host: example.com"
        ));
        assert!(net_off(Some(1), "Temporary failure in name resolution"));
        assert!(net_off(Some(1), "getaddrinfo ENOTFOUND example.com"));
        assert!(!denied(
            Some(6),
            "curl: (6) Could not resolve host: example.com"
        ));
        assert!(!net_off(Some(0), "Could not resolve host"));
        assert!(!net_off(Some(1), "assertion failed"));
    }

    #[test]
    fn availability_matches_platform() {
        #[cfg(target_os = "macos")]
        assert_eq!(availability(), Ok(()));
        #[cfg(not(target_os = "macos"))]
        assert!(availability().is_err());
    }
}
