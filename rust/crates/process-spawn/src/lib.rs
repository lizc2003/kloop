//! Process-wide serialization for child creation, plus the owned process tree
//! shared by core's shells and the MCP stdio transport.
//!
//! Windows requires stdio handles named by `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
//! to be inheritable while `CreateProcessW` runs. Every production Windows
//! child-spawn path takes this same gate so an unrelated concurrent child cannot
//! inherit those temporary handles.
//!
//! [`spawn_process_tree`] starts a child in its own process group (Unix) or Job
//! Object (Windows) so terminating it also terminates whatever it launched;
//! [`spawn`] is the gated plain `tokio` spawn for one-shot helpers.

use std::io;

mod process_tree;

pub use process_tree::ProcessExit;
pub use process_tree::ProcessPipe;
pub use process_tree::ProcessSpec;
pub use process_tree::ProcessStdio;
pub use process_tree::ProcessTreeChild;
pub use process_tree::ProcessTreeKiller;
pub use process_tree::ProcessWriter;
pub use process_tree::spawn as spawn_process_tree;

#[cfg(windows)]
use std::sync::Mutex;
#[cfg(windows)]
use std::sync::MutexGuard;

#[cfg(windows)]
static PROCESS_CREATION: Mutex<()> = Mutex::new(());

#[cfg(windows)]
#[must_use = "dropping the guard releases the process-creation gate"]
pub struct ProcessCreationGuard {
    _guard: MutexGuard<'static, ()>,
}

#[cfg(not(windows))]
#[must_use = "dropping the guard releases the process-creation gate"]
pub struct ProcessCreationGuard;

pub fn lock() -> ProcessCreationGuard {
    #[cfg(windows)]
    {
        ProcessCreationGuard {
            _guard: PROCESS_CREATION
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        }
    }
    #[cfg(not(windows))]
    {
        ProcessCreationGuard
    }
}

pub fn spawn(command: &mut tokio::process::Command) -> io::Result<tokio::process::Child> {
    let _guard = lock();
    command.spawn()
}

/// Resolve a configured command for [`ProcessSpec`] against the `PATH` the child
/// will get. On Unix a bare name is looked up in absolute `PATH` entries only;
/// on Windows a bare name is looked up in `PATH` without `CreateProcessW`'s
/// implicit searches and completed through the child's `PATHEXT`. Resolving here
/// keeps `command = ["npx", …]` (which is `npx.cmd` in a Node install) and
/// `command = [".\\tools\\server.exe", …]` working.
///
/// `cwd` is the directory the child will run in. `path_env` is the `PATH` the
/// child will actually get (a configured environment may replace the inherited
/// one, e.g. a virtualenv); `None` means "inherit". `path_ext_env` is the same
/// for `PATHEXT`, which decides the extension order for a bare name on Windows.
pub fn resolve_program(
    program: &str,
    cwd: &std::path::Path,
    path_env: Option<&std::ffi::OsStr>,
    path_ext_env: Option<&std::ffi::OsStr>,
) -> std::path::PathBuf {
    #[cfg(not(windows))]
    {
        let _ = path_ext_env;
        let search = match path_env {
            Some(value) => Some(value.to_os_string()),
            None => std::env::var_os("PATH"),
        };
        let dirs = search
            .map(|dirs| std::env::split_paths(&dirs).collect())
            .unwrap_or_default();
        resolve_unix(program, cwd, dirs)
    }
    #[cfg(windows)]
    {
        let search = match path_env {
            Some(value) => Some(value.to_os_string()),
            None => std::env::var_os("PATH"),
        };
        let dirs = search
            .map(|dirs| std::env::split_paths(&dirs).collect())
            .unwrap_or_default();
        // `PATHEXT` is what the child's `cmd.exe` would honor; a configured
        // environment may replace the inherited one.
        let extensions = match path_ext_env {
            Some(value) => Some(value.to_os_string()),
            None => std::env::var_os("PATHEXT"),
        };
        resolve_relative(program, cwd, dirs, extensions.as_deref())
    }
}

/// The Unix rule: a bare name comes only from an absolute `PATH` entry, so an
/// empty or relative entry cannot resolve against the (untrusted) child cwd.
/// An entry found but not executable is skipped, like `execvp` does.
#[cfg(unix)]
fn resolve_unix(
    program: &str,
    cwd: &std::path::Path,
    dirs: Vec<std::path::PathBuf>,
) -> std::path::PathBuf {
    let path = std::path::Path::new(program);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    if program.contains('/') {
        return cwd.join(path);
    }
    for dir in dirs {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return candidate;
        }
    }
    // Leave an unresolved name for the spawn error.
    path.to_path_buf()
}

#[cfg(unix)]
fn is_executable_file(path: &std::path::Path) -> bool {
    // `execvp` moves on after `EACCES`, so a candidate the current user may not
    // execute must not shadow a later entry. Mode bits alone would accept a
    // file owned by someone else; `access` applies the current user's permission.
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
        && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

/// The Windows resolution rule, kept free of platform APIs so it can be tested
/// on any host. `dirs` are the `PATH` entries in search order; `path_ext` is
/// the child's `PATHEXT`, or `None` to use the platform default.
#[cfg(any(windows, test))]
fn resolve_relative(
    program: &str,
    cwd: &std::path::Path,
    dirs: Vec<std::path::PathBuf>,
    path_ext: Option<&std::ffi::OsStr>,
) -> std::path::PathBuf {
    let path = std::path::Path::new(program);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    // A relative path with separators is relative to the child's working
    // directory, not to whatever directory happens to be current when the
    // launcher runs.
    if program.contains(['/', '\\']) {
        return cwd.join(path);
    }
    // A bare name is looked up in `PATH` only. Searching the child's working
    // directory first would let a repository drop a same-named executable and
    // have a user-level MCP command run it.
    let extensions = program_extensions(path, path_ext);
    for dir in dirs {
        // Windows reads an empty `PATH` entry as the current directory, which
        // is the one place this resolver must not search. Empty entries are
        // easy to produce with a doubled or trailing separator.
        if dir.as_os_str().is_empty() {
            continue;
        }
        // A relative `PATH` entry is relative to the child's cwd, and the
        // spawner refuses to create a process from a relative executable. A
        // drive-relative entry such as `D:bin` stays relative when joined, so
        // it cannot be used; skip it instead of shadowing later entries.
        let dir = if dir.is_absolute() {
            dir
        } else {
            cwd.join(dir)
        };
        if !dir.is_absolute() {
            continue;
        }
        if let Some(found) = find_program_in(&dir, program, extensions.as_deref()) {
            return found;
        }
    }
    // Leave an unresolved name for `CreateProcessW` to report.
    path.to_path_buf()
}

/// Extensions the spawner can execute, in the default `PATHEXT` order:
/// `.exe`/`.com` directly, and `.bat`/`.cmd` through `cmd.exe` (see
/// `process_tree::batch`).
#[cfg(any(windows, test))]
const DEFAULT_EXTENSIONS: [&str; 4] = ["com", "exe", "bat", "cmd"];

/// `None` means the program already names its extension and is used as written.
/// `Some` is the extension list for a bare name, in order; the child's
/// `PATHEXT` is filtered to [`DEFAULT_EXTENSIONS`] because anything else would
/// not start. An empty list means the child's `PATHEXT` allows no runnable
/// form.
#[cfg(any(windows, test))]
fn program_extensions(
    program: &std::path::Path,
    path_ext: Option<&std::ffi::OsStr>,
) -> Option<Vec<&'static str>> {
    if program.extension().is_some() {
        return None;
    }
    let Some(path_ext) = path_ext else {
        return Some(DEFAULT_EXTENSIONS.to_vec());
    };
    let mut extensions = Vec::new();
    for entry in path_ext.to_string_lossy().split(';') {
        let entry = entry.trim().trim_start_matches('.');
        let supported = DEFAULT_EXTENSIONS
            .iter()
            .copied()
            .find(|extension| entry.eq_ignore_ascii_case(extension));
        if let Some(extension) = supported
            && !extensions.contains(&extension)
        {
            extensions.push(extension);
        }
    }
    Some(extensions)
}

#[cfg(any(windows, test))]
fn find_program_in(
    dir: &std::path::Path,
    program: &str,
    extensions: Option<&[&str]>,
) -> Option<std::path::PathBuf> {
    let Some(extensions) = extensions else {
        let direct = dir.join(program);
        return direct.is_file().then_some(direct);
    };
    // An extensionless file is not executable, so it never wins over a
    // candidate with one of `DEFAULT_EXTENSIONS`.
    extensions.iter().find_map(|extension| {
        let candidate = dir.join(format!("{program}.{extension}"));
        candidate.is_file().then_some(candidate)
    })
}

pub async fn output(command: &mut tokio::process::Command) -> io::Result<std::process::Output> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    spawn(command)?.wait_with_output().await
}

pub fn spawn_std(command: &mut std::process::Command) -> io::Result<std::process::Child> {
    let _guard = lock();
    command.spawn()
}

pub fn output_std(command: &mut std::process::Command) -> io::Result<std::process::Output> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    spawn_std(command)?.wait_with_output()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn child_creation_waits_for_the_process_wide_gate() {
        let guard = lock();
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let cmd = PathBuf::from(
                std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
            )
            .join("System32")
            .join("cmd.exe");
            let mut command = std::process::Command::new(cmd);
            command.args(["/D", "/C", "exit 0"]);
            let result = spawn_std(&mut command).and_then(|mut child| child.wait());
            tx.send(result).unwrap();
        });

        assert!(
            matches!(
                rx.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "concurrent process creation bypassed the shared gate"
        );
        drop(guard);
        assert!(
            rx.recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .success()
        );
        worker.join().unwrap();
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::Path;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kloop-resolve-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_relative_path_is_completed_against_the_child_cwd() {
        let cwd = Path::new("/work/dir");
        assert_eq!(
            resolve_relative("./tools/server.exe", cwd, Vec::new(), None),
            cwd.join("./tools/server.exe")
        );
        assert_eq!(
            resolve_relative("tools\\server.exe", cwd, Vec::new(), None),
            cwd.join("tools\\server.exe")
        );
    }

    #[test]
    fn a_bare_name_is_not_resolved_from_the_cwd() {
        let cwd = temp_dir("cwd-not-searched");
        let other = temp_dir("cwd-not-searched-other");
        std::fs::write(cwd.join("server.exe"), b"").unwrap();
        std::fs::write(other.join("server.exe"), b"").unwrap();
        assert_eq!(
            resolve_relative("server.exe", &cwd, vec![other.clone()], None),
            other.join("server.exe")
        );
        // With nothing on `PATH` the repo-local executable stays unused.
        assert_eq!(
            resolve_relative("server.exe", &cwd, Vec::new(), None),
            PathBuf::from("server.exe")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn path_entries_resolve_bare_names_and_add_exe() {
        let cwd = temp_dir("path-search");
        let bin = temp_dir("path-search-bin");
        std::fs::write(bin.join("server.exe"), b"").unwrap();
        assert_eq!(
            resolve_relative("server", &cwd, vec![bin.clone()], None),
            bin.join("server.exe")
        );
        // An extension is never doubled.
        assert_eq!(
            resolve_relative("server.exe", &cwd, vec![bin.clone()], None),
            bin.join("server.exe")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn a_bare_name_prefers_the_default_extension_order_over_an_extensionless_file() {
        let cwd = temp_dir("pathext");
        let bin = temp_dir("pathext-bin");
        std::fs::write(bin.join("npx"), b"").unwrap();
        std::fs::write(bin.join("npx.cmd"), b"").unwrap();
        assert_eq!(
            resolve_relative("npx", &cwd, vec![bin.clone()], None),
            bin.join("npx.cmd")
        );
        std::fs::write(bin.join("npx.exe"), b"").unwrap();
        assert_eq!(
            resolve_relative("npx", &cwd, vec![bin.clone()], None),
            bin.join("npx.exe")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn the_child_pathext_decides_order_and_membership() {
        let cwd = temp_dir("child-pathext");
        let bin = temp_dir("child-pathext-bin");
        std::fs::write(bin.join("npx.exe"), b"").unwrap();
        std::fs::write(bin.join("npx.cmd"), b"").unwrap();
        assert_eq!(
            resolve_relative(
                "npx",
                &cwd,
                vec![bin.clone()],
                Some(OsStr::new(".CMD;.EXE"))
            ),
            bin.join("npx.cmd")
        );
        assert_eq!(
            resolve_relative("npx", &cwd, vec![bin.clone()], Some(OsStr::new(".EXE"))),
            bin.join("npx.exe")
        );
        // A `PATHEXT` that excludes the only available form does not fall
        // back to extensions the child would not run.
        std::fs::remove_file(bin.join("npx.exe")).unwrap();
        assert_eq!(
            resolve_relative("npx", &cwd, vec![bin.clone()], Some(OsStr::new(".EXE"))),
            PathBuf::from("npx")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn a_relative_path_entry_is_resolved_against_the_child_cwd() {
        let cwd = temp_dir("relative-path");
        let bin = cwd.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("server.cmd"), b"").unwrap();
        assert_eq!(
            resolve_relative("server", &cwd, vec![PathBuf::from("bin")], None),
            bin.join("server.cmd")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
    }

    #[test]
    fn an_empty_path_entry_does_not_reopen_the_cwd() {
        let cwd = temp_dir("empty-path");
        let bin = temp_dir("empty-path-bin");
        std::fs::write(cwd.join("server.exe"), b"").unwrap();
        std::fs::write(bin.join("server.exe"), b"").unwrap();
        assert_eq!(
            resolve_relative("server", &cwd, vec![PathBuf::new(), bin.clone()], None),
            bin.join("server.exe")
        );
        assert_eq!(
            resolve_relative("server", &cwd, vec![PathBuf::new()], None),
            PathBuf::from("server")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn an_extensionless_path_file_alone_is_not_a_match() {
        let cwd = temp_dir("extensionless");
        let bin = temp_dir("extensionless-bin");
        std::fs::write(bin.join("server"), b"").unwrap();
        assert_eq!(
            resolve_relative("server", &cwd, vec![bin.clone()], None),
            PathBuf::from("server")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn an_unresolvable_name_is_left_for_the_spawn_error() {
        let cwd = temp_dir("unresolved");
        assert_eq!(
            resolve_relative("missing-server", &cwd, Vec::new(), None),
            PathBuf::from("missing-server")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unix_bare_names_come_from_absolute_path_entries() {
        use std::os::unix::fs::PermissionsExt as _;

        let cwd = temp_dir("unix-resolve");
        let bin = temp_dir("unix-resolve-bin");
        let executable = bin.join("server");
        std::fs::write(&executable, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Relative and empty entries are skipped; the absolute one resolves.
        let path = std::env::join_paths([PathBuf::new(), PathBuf::from("."), bin.clone()]).unwrap();
        assert_eq!(
            resolve_program("server", &cwd, Some(path.as_os_str()), None),
            executable
        );
        // With no absolute entry the bare name stays unresolved.
        let relative = std::env::join_paths([PathBuf::from("bin")]).unwrap();
        assert_eq!(
            resolve_program("server", &cwd, Some(relative.as_os_str()), None),
            PathBuf::from("server")
        );
        // A relative path with a separator stays relative to the child cwd.
        assert_eq!(
            resolve_program("./tools/server", &cwd, Some(path.as_os_str()), None),
            cwd.join("./tools/server")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unix_skips_non_executable_candidates_like_execvp() {
        use std::os::unix::fs::PermissionsExt as _;

        let cwd = temp_dir("unix-exec");
        let first = temp_dir("unix-exec-first");
        let second = temp_dir("unix-exec-second");
        std::fs::write(first.join("server"), b"").unwrap();
        std::fs::write(second.join("server"), b"").unwrap();
        std::fs::set_permissions(
            second.join("server"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let path = std::env::join_paths([&first, &second]).unwrap();
        assert_eq!(
            resolve_program("server", &cwd, Some(path.as_os_str()), None),
            second.join("server")
        );
        std::fs::remove_dir_all(&cwd).unwrap();
        std::fs::remove_dir_all(&first).unwrap();
        std::fs::remove_dir_all(&second).unwrap();
    }
}
