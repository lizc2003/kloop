//! The one way kloop runs Git.
//!
//! Every invocation names its directory with `-C` and drops the repository
//! selection variables Git inherits. kloop can start from inside a Git hook or
//! `git rebase -x`, where `GIT_DIR`/`GIT_WORK_TREE`/`GIT_INDEX_FILE` point at
//! another checkout; without this, worktree lifecycle, the opening snapshot and
//! the scheduler partition would describe that checkout instead of the session
//! cwd — and a shared `GIT_INDEX_FILE` would let a status in one worktree
//! rewrite another repository's index.
//!
//! Global and system config stay in play by default: worktree mutations are
//! the user's Git. Identity probing opts out through [`hermetic_command`].

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

/// Variables that make Git read a different repository than the one `-C`
/// names. They are inherited from hooks and wrappers, never part of what kloop
/// means by "the repository at this directory".
pub const REPOSITORY_SELECTION_ENV_VARS: [&str; 12] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_SYSTEM",
];
#[cfg(unix)]
const NULL_CONFIG: &str = "/dev/null";
#[cfg(windows)]
const NULL_CONFIG: &str = "NUL";
#[cfg(not(any(unix, windows)))]
const NULL_CONFIG: &str = "/dev/null";

/// Git aimed at `dir`, inheriting the user's configuration.
pub fn command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    configure(&mut command, dir);
    command
}

/// Git aimed at `dir`, with the user's global and system configuration
/// suppressed. Identity probing must not be steerable by the machine's config
/// (nor by a `core.worktree` pointing somewhere else).
pub fn hermetic_command(dir: &Path) -> Command {
    let mut command = command(dir);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NULL_CONFIG);
    command
}

/// Where Git LFS keeps the temporary files its required filter creates while
/// `git status` compares content. The read-only sandbox allows writes there;
/// without it an LFS repository either loses its opening snapshot or fails a
/// worktree cleanup (plan 289 review). Resolution mirrors Git: walk up to the
/// nearest `.git` (directory, or a `gitdir:` pointer) and use its `commondir`,
/// where `lfs` lives for linked worktrees.
#[cfg(target_os = "macos")]
fn lfs_scratch_dir(dir: &Path) -> Option<PathBuf> {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        let dot_git = candidate.join(".git");
        let metadata = match std::fs::symlink_metadata(&dot_git) {
            Ok(metadata) => metadata,
            Err(_) => {
                current = candidate.parent();
                continue;
            }
        };
        let git_dir = if metadata.is_dir() {
            dot_git
        } else if metadata.is_file() {
            let contents = read_small_metadata_file(&dot_git)?;
            let target = contents.trim().strip_prefix("gitdir:")?.trim();
            if target.is_empty() {
                return None;
            }
            candidate.join(target)
        } else if metadata.file_type().is_symlink() {
            std::fs::canonicalize(&dot_git).ok()?
        } else {
            return None;
        };
        let git_dir = std::fs::canonicalize(git_dir).ok()?;
        let common = read_small_metadata_file(&git_dir.join("commondir"))
            .map(|contents| {
                let target = contents.trim();
                if target.is_empty() {
                    git_dir.clone()
                } else {
                    git_dir.join(target)
                }
            })
            .and_then(|common| std::fs::canonicalize(common).ok())
            .unwrap_or_else(|| git_dir.clone());
        // A real (common) git dir always has `objects`; requiring it keeps a
        // planted pointer from turning an arbitrary directory into scratch.
        if !common.join("objects").is_dir() {
            return None;
        }
        return Some(common.join("lfs"));
    }
    None
}

/// Small regular files only: a `.git` replaced by a FIFO or a huge file while
/// kloop reads it must not block or pull the whole thing in.
#[cfg(target_os = "macos")]
fn read_small_metadata_file(path: &Path) -> Option<String> {
    const MAX: u64 = 64 * 1024;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Git aimed at `dir` for a read kloop performs on its own — the opening
/// snapshot, worktree probing, branch display. It still inherits the
/// repository's configuration, but nothing in it may start a program while
/// kloop reads: `core.fsmonitor` runs a hook on `status`, and
/// `log.showSignature` runs the signing program on `log`. A read never writes
/// either, so `--no-optional-locks` keeps `status` from rewriting the index
/// (and firing `post-index-change`). Where a read-only OS sandbox is usable the
/// whole call runs inside one, with the same credential/state read denies as
/// the Bash sandbox (plan 289).
pub fn read_command(dir: &Path) -> Command {
    #[cfg(target_os = "macos")]
    let scratch = lfs_scratch_dir(dir);
    #[cfg(not(target_os = "macos"))]
    let scratch: Option<PathBuf> = None;
    let mut command = match crate::sandbox::read_only_git_prefix(scratch.as_deref()) {
        Some((program, args)) => {
            let mut command = Command::new(program);
            command.args(args);
            command
        }
        None => Command::new("git"),
    };
    configure(&mut command, dir);
    command.args([
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "log.showSignature=false",
    ]);
    command
}

pub(crate) fn tokio_command(dir: &Path) -> tokio::process::Command {
    tokio::process::Command::from(command(dir))
}

pub(crate) fn tokio_read_command(dir: &Path) -> tokio::process::Command {
    tokio::process::Command::from(read_command(dir))
}

#[cfg(test)]
pub(crate) fn tokio_hermetic_command(dir: &Path) -> tokio::process::Command {
    tokio::process::Command::from(hermetic_command(dir))
}

/// The current branch at `dir`, or `None` when it is not a repository (or Git
/// is unavailable). Best effort: a display and prompt nicety, not a
/// correctness path.
pub fn branch(dir: &Path) -> Option<String> {
    let mut command = read_command(dir);
    command.args(["rev-parse", "--abbrev-ref", "HEAD"]);
    let output = kloop_process_spawn::output_std(&mut command).ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!branch.is_empty()).then_some(branch)
}

#[cfg(test)]
thread_local! {
    static TEST_GIT_COMMANDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many Git commands the current test thread has built. Lets a test pin
/// "this path never starts Git" without touching the process environment.
#[cfg(test)]
pub(crate) fn test_git_command_count() -> usize {
    TEST_GIT_COMMANDS.with(std::cell::Cell::get)
}

fn configure(command: &mut Command, dir: &Path) {
    #[cfg(test)]
    TEST_GIT_COMMANDS.with(|count| count.set(count.get() + 1));
    command.arg("-C").arg(git_compatible_path(dir));
    command.env("LC_ALL", "C").env("LANG", "C");
    for name in REPOSITORY_SELECTION_ENV_VARS {
        command.env_remove(name);
    }
    #[cfg(test)]
    apply_test_environment(command, dir);
}

#[cfg(windows)]
pub(crate) fn git_compatible_path(path: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::ffi::OsStringExt as _;

    const VERBATIM: &[u16] = &[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const UNC: &[u16] = &[b'U' as u16, b'N' as u16, b'C' as u16, b'\\' as u16];

    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !units.starts_with(VERBATIM) {
        return path.to_path_buf();
    }
    let suffix = &units[VERBATIM.len()..];
    let compatible = if suffix.starts_with(UNC) {
        [b'\\' as u16, b'\\' as u16]
            .into_iter()
            .chain(suffix[UNC.len()..].iter().copied())
            .collect()
    } else {
        suffix.to_vec()
    };
    PathBuf::from(OsString::from_wide(&compatible))
}

#[cfg(not(windows))]
pub(crate) fn git_compatible_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Tests can give a repository its own HOME and config, so a host with
/// `commit.gpgSign` or an external `core.hooksPath` cannot fail a fixture.
#[cfg(test)]
#[derive(Clone)]
struct TestGitEnvironment {
    root: PathBuf,
    home: PathBuf,
    xdg_config_home: PathBuf,
}

#[cfg(test)]
static TEST_GIT_ENVIRONMENTS: std::sync::OnceLock<std::sync::Mutex<Vec<TestGitEnvironment>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) struct TestGitEnvironmentGuard {
    root: PathBuf,
}

#[cfg(test)]
impl Drop for TestGitEnvironmentGuard {
    fn drop(&mut self) {
        let environments = TEST_GIT_ENVIRONMENTS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
        environments
            .lock()
            .unwrap()
            .retain(|environment| environment.root != self.root);
    }
}

#[cfg(test)]
pub(crate) fn isolate_test_git_environment(
    root: &Path,
    home: &Path,
    xdg_config_home: &Path,
) -> TestGitEnvironmentGuard {
    let environments = TEST_GIT_ENVIRONMENTS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    let mut environments = environments.lock().unwrap();
    assert!(
        environments
            .iter()
            .all(|environment| environment.root != root),
        "duplicate test Git environment for {}",
        root.display()
    );
    environments.push(TestGitEnvironment {
        root: root.to_path_buf(),
        home: home.to_path_buf(),
        xdg_config_home: xdg_config_home.to_path_buf(),
    });
    TestGitEnvironmentGuard {
        root: root.to_path_buf(),
    }
}

#[cfg(test)]
fn apply_test_environment(command: &mut Command, dir: &Path) {
    let environments = TEST_GIT_ENVIRONMENTS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    let environment = environments
        .lock()
        .unwrap()
        .iter()
        .filter(|environment| dir.starts_with(&environment.root))
        .max_by_key(|environment| environment.root.components().count())
        .cloned();
    let Some(environment) = environment else {
        return;
    };
    let path = std::env::var_os("PATH");
    command.env_clear();
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command
        .env("HOME", environment.home)
        .env("XDG_CONFIG_HOME", environment.xdg_config_home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NULL_CONFIG)
        .env("GIT_CONFIG_SYSTEM", NULL_CONFIG)
        .env("LC_ALL", "C");
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn command_names_the_directory_and_drops_inherited_repository_selection() {
        let command = command(Path::new("/tmp/example"));
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(arguments[0], OsStr::new("-C"));
        assert_eq!(arguments[1], OsStr::new("/tmp/example"));
        for name in REPOSITORY_SELECTION_ENV_VARS {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == OsStr::new(name) && value.is_none()),
                "{name} was inherited by the Git command"
            );
        }
        let configured = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(name))
                .and_then(|(_, value)| value)
        };
        assert_eq!(configured("LC_ALL"), Some(OsStr::new("C")));
        assert_eq!(configured("GIT_CONFIG_GLOBAL"), None);
    }

    #[test]
    fn hermetic_command_suppresses_global_and_system_config() {
        let command = hermetic_command(Path::new("/tmp/example"));
        let configured = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(name))
                .and_then(|(_, value)| value)
        };
        assert_eq!(configured("GIT_CONFIG_NOSYSTEM"), Some(OsStr::new("1")));
        assert_eq!(
            configured("GIT_CONFIG_GLOBAL"),
            Some(OsStr::new(NULL_CONFIG))
        );
    }

    #[test]
    fn read_command_disables_config_that_starts_programs() {
        let command = read_command(Path::new("/tmp/example"));
        let arguments: Vec<String> = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        for expected in [
            "--no-optional-locks",
            "core.fsmonitor=false",
            "log.showSignature=false",
        ] {
            assert!(
                arguments.iter().any(|argument| argument == expected),
                "{expected} missing: {arguments:?}"
            );
        }
        // A usable read-only sandbox makes `sandbox-exec` the program and keeps
        // `git` as one of its prefix arguments.
        if command.get_program() != OsStr::new("git") {
            assert!(
                arguments.iter().any(|argument| argument == "git"),
                "{arguments:?}"
            );
        }
    }

    /// plan 289 复审：只读 profile 仍要允许 Git LFS 这类必需过滤器创建临时
    /// 文件，否则 `status` 整体失败（启动快照消失、worktree 清理/移除中断）。
    #[test]
    fn read_command_allows_a_required_filter_to_use_lfs_scratch() {
        use std::io::Write as _;

        let base = std::env::temp_dir().join(crate::resource_id::fresh("plan289-lfs-").unwrap());
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let status = hermetic_command(&repo).args(args).status().unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "kloop@example.invalid"]);
        git(&["config", "user.name", "kloop"]);
        std::fs::write(repo.join(".gitattributes"), "*.dat filter=scratch\n").unwrap();
        std::fs::write(repo.join("data.dat"), "one\n").unwrap();
        git(&["add", ".gitattributes", "data.dat"]);
        git(&["commit", "-qm", "base"]);

        let scratch = repo.join(".git/lfs/tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let probe = scratch.join("probe");
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(repo.join(".git/config"))
            .unwrap();
        writeln!(
            config,
            "\n[filter \"scratch\"]\n\tclean = \"sh -c 'printf x >> {}; cat'\"\n\trequired = true\n",
            probe.display()
        )
        .unwrap();
        drop(config);

        std::fs::write(repo.join("data.dat"), "two\n").unwrap();
        let output = read_command(&repo)
            .args(["status", "--short"])
            .output()
            .expect("run git status");
        assert!(
            output.status.success(),
            "status failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            probe.is_file(),
            "the required filter never ran or could not write its scratch file"
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    /// 链接 worktree 的 LFS 临时目录在主仓库的 `.git/lfs`（`commondir` 指向那里）。
    #[cfg(target_os = "macos")]
    #[test]
    fn lfs_scratch_follows_the_common_git_dir() {
        let base = std::env::temp_dir().join(crate::resource_id::fresh("plan289-lfsdir-").unwrap());
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let status = hermetic_command(dir).args(args).status().unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=kloop",
                "-c",
                "user.email=kloop@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
        let canonical = std::fs::canonicalize(repo.join(".git")).unwrap();
        assert_eq!(
            lfs_scratch_dir(&repo).unwrap(),
            canonical.join("lfs"),
            "a plain repository keeps lfs in its own git dir"
        );

        let worktree = base.join("wt");
        git(
            &repo,
            &["worktree", "add", "-q", worktree.to_str().unwrap()],
        );
        assert_eq!(
            lfs_scratch_dir(&worktree).unwrap(),
            canonical.join("lfs"),
            "a linked worktree uses the common dir's lfs"
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    /// plan 289：子模块配置里的 `core.fsmonitor` 在 kloop 自己读仓库时不能执行。
    #[test]
    fn read_command_does_not_run_a_submodule_fsmonitor() {
        use std::io::Write as _;

        let base = std::env::temp_dir().join(crate::resource_id::fresh("plan289-fsmon-").unwrap());
        let origin = base.join("origin");
        let repo = base.join("repo");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let status = hermetic_command(dir).args(args).status().unwrap();
            assert!(status.success(), "git {args:?} in {}", dir.display());
        };
        let commit = |dir: &Path| {
            git(
                dir,
                &[
                    "-c",
                    "user.name=kloop",
                    "-c",
                    "user.email=kloop@example.invalid",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "base",
                ],
            );
        };
        git(&origin, &["init", "-q", "-b", "main"]);
        commit(&origin);
        git(&repo, &["init", "-q", "-b", "main"]);
        commit(&repo);
        git(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                origin.to_str().unwrap(),
                "sub",
            ],
        );
        commit(&repo);

        // The marker lives under `$TMPDIR`, which the read-only sandbox allows
        // as scratch (`a_read_only_profile_can_write_its_temporary_dir` pins
        // that): if the hook ran, the write would land. Its absence is
        // therefore evidence the hook never ran, not that it was denied.
        let marker = base.join("marker");
        let module_config = repo.join(".git/modules/sub/config");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&module_config)
            .expect("submodule config");
        writeln!(file, "\n[core]\n\tfsmonitor = touch {}\n", marker.display()).unwrap();
        drop(file);

        let output = read_command(&repo)
            .args(["status", "--short"])
            .output()
            .expect("run git status");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !marker.exists(),
            "read_command ran the submodule's fsmonitor"
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn branch_reads_the_checkout_it_is_pointed_at() {
        let root = std::env::temp_dir().join(format!(
            "kloop-git-branch-{}-{}",
            std::process::id(),
            crate::resource_id::fresh("t").unwrap()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut init = hermetic_command(&root);
        init.args(["init", "-q", "-b", "trunk"]);
        assert!(init.status().unwrap().success());
        let mut commit = hermetic_command(&root);
        commit.args([
            "-c",
            "user.name=kloop",
            "-c",
            "user.email=kloop@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "base",
        ]);
        assert!(commit.status().unwrap().success());

        assert_eq!(branch(&root).as_deref(), Some("trunk"));
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(branch(&nested).as_deref(), Some("trunk"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
