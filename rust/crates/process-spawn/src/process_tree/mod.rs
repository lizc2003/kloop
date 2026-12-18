use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;

mod batch;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

pub type ProcessPipe = Pin<Box<dyn AsyncRead + Send>>;
pub type ProcessWriter = Pin<Box<dyn AsyncWrite + Send>>;

/// How often a tree that was told to die is re-checked. The wait is bounded by
/// the caller's deadline, never by this cadence.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Poll `still_running` until it clears or `deadline` passes. `Ok(false)` means
/// the deadline expired with the tree still alive; each platform names its own
/// timeout error.
pub(super) async fn wait_until_clear(
    deadline: tokio::time::Instant,
    mut still_running: impl FnMut() -> io::Result<bool>,
) -> io::Result<bool> {
    while still_running()? {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        tokio::time::sleep_until(deadline.min(now + POLL_INTERVAL)).await;
    }
    Ok(true)
}

pub enum ProcessStdio {
    Null,
    Pipe,
    File(File),
}

pub struct ProcessSpec {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env_add: Vec<(OsString, OsString)>,
    pub env_remove: Vec<OsString>,
    pub stdin: ProcessStdio,
    pub stdout: ProcessStdio,
    pub stderr: ProcessStdio,
    cancel: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    #[cfg(windows)]
    windows_debug_descendants: bool,
}

impl ProcessSpec {
    pub fn new(executable: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env_add: Vec::new(),
            env_remove: Vec::new(),
            stdin: ProcessStdio::Null,
            stdout: ProcessStdio::Pipe,
            stderr: ProcessStdio::Pipe,
            cancel: None,
            #[cfg(windows)]
            windows_debug_descendants: false,
        }
    }

    pub fn arg(&mut self, arg: impl Into<OsString>) {
        self.args.push(arg.into());
    }

    pub fn env(&mut self, name: impl Into<OsString>, value: impl Into<OsString>) {
        self.env_add.push((name.into(), value.into()));
    }

    pub fn env_remove(&mut self, name: impl Into<OsString>) {
        self.env_remove.push(name.into());
    }

    /// Veto process creation: checked after the process-creation gate is
    /// acquired and again before the root is resumed, so a caller cancelled
    /// while a blocking spawn queued for the gate cannot start a child
    /// afterwards (plan 326 review).
    pub fn cancel_if(&mut self, check: impl Fn() -> bool + Send + Sync + 'static) {
        self.cancel = Some(Arc::new(check));
    }

    #[cfg(windows)]
    pub fn require_windows_descendant_debugging(&mut self) {
        self.windows_debug_descendants = true;
    }

    #[cfg(windows)]
    pub fn windows_debug_descendants(&self) -> bool {
        self.windows_debug_descendants
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ProcessExit {
    code: Option<i32>,
    success: bool,
}

impl ProcessExit {
    pub fn code(self) -> Option<i32> {
        self.code
    }

    pub fn success(self) -> bool {
        self.success
    }
}

pub struct ProcessTreeChild {
    inner: platform::Child,
}

#[derive(Clone)]
pub struct ProcessTreeKiller {
    inner: platform::Killer,
}

pub fn spawn(spec: ProcessSpec) -> io::Result<ProcessTreeChild> {
    platform::spawn(spec).map(|inner| ProcessTreeChild { inner })
}

impl ProcessTreeChild {
    pub fn take_stdin(&mut self) -> Option<ProcessWriter> {
        self.inner.take_stdin()
    }

    pub fn take_stdout(&mut self) -> Option<ProcessPipe> {
        self.inner.take_stdout()
    }

    pub fn take_stderr(&mut self) -> Option<ProcessPipe> {
        self.inner.take_stderr()
    }

    pub fn killer(&self) -> ProcessTreeKiller {
        ProcessTreeKiller {
            inner: self.inner.killer(),
        }
    }

    pub async fn wait(&mut self) -> io::Result<ProcessExit> {
        self.inner.wait().await
    }

    pub async fn cleanup_after_exit(&mut self, timeout: Duration) -> io::Result<()> {
        self.inner.cleanup_after_exit(timeout).await
    }

    pub async fn terminate_and_wait(&mut self, timeout: Duration) -> io::Result<ProcessExit> {
        self.inner.terminate_and_wait(timeout).await
    }
}

impl ProcessTreeKiller {
    pub fn terminate(&self) -> io::Result<()> {
        self.inner.terminate()
    }

    #[cfg(test)]
    pub fn is_alive(&self) -> io::Result<bool> {
        self.inner.is_alive()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_creation_returns_interrupted_without_spawning() {
        let mut spec = ProcessSpec::new(
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
        );
        spec.cancel_if(|| true);
        let error = spawn(spec).err().expect("cancelled creation must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
    }

    #[tokio::test]
    async fn root_exit_is_reaped_and_tree_becomes_empty() {
        let mut spec = ProcessSpec::new("/bin/sh", std::env::current_dir().unwrap());
        spec.arg("-c");
        spec.arg("exit 7");
        let mut child = spawn(spec).unwrap();
        let killer = child.killer();
        let exit = child.wait().await.unwrap();
        assert_eq!(exit.code(), Some(7));
        assert!(!exit.success());
        child
            .cleanup_after_exit(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!killer.is_alive().unwrap());
    }

    #[tokio::test]
    async fn repeated_terminate_is_idempotent() {
        let mut spec = ProcessSpec::new("/bin/sh", std::env::current_dir().unwrap());
        spec.arg("-c");
        spec.arg("sleep 30");
        let mut child = spawn(spec).unwrap();
        let killer = child.killer();
        killer.terminate().unwrap();
        killer.terminate().unwrap();
        child
            .terminate_and_wait(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!killer.is_alive().unwrap());
    }

    /// A piped stdin is writable from the parent and reaches the child.
    #[tokio::test]
    async fn piped_stdin_round_trips() {
        use tokio::io::AsyncBufReadExt as _;
        use tokio::io::AsyncWriteExt as _;

        let mut spec = ProcessSpec::new("/bin/sh", std::env::current_dir().unwrap());
        spec.arg("-c");
        spec.arg("read line; printf 'got:%s\\n' \"$line\"");
        spec.stdin = ProcessStdio::Pipe;
        spec.stdout = ProcessStdio::Pipe;
        let mut child = spawn(spec).unwrap();
        let mut stdin = child.take_stdin().expect("piped stdin");
        let stdout = child.take_stdout().expect("piped stdout");
        stdin.write_all(b"hello\n").await.unwrap();
        stdin.flush().await.unwrap();
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("child must answer")
            .unwrap()
            .unwrap();
        assert_eq!(line, "got:hello");
        drop(stdin);
        assert!(child.wait().await.unwrap().success());
        child
            .cleanup_after_exit(Duration::from_secs(2))
            .await
            .unwrap();
    }

    /// The tree outlives the root: a launcher that exits while its child keeps
    /// running is still fully terminated.
    #[tokio::test]
    async fn terminating_the_tree_reaches_a_grandchild_after_the_root_exits() {
        let mut spec = ProcessSpec::new("/bin/sh", std::env::current_dir().unwrap());
        spec.arg("-c");
        spec.arg("sleep 30 & exit 0");
        let mut child = spawn(spec).unwrap();
        let killer = child.killer();
        child.wait().await.unwrap();
        assert!(
            killer.is_alive().unwrap(),
            "the background child outlives sh"
        );
        child
            .cleanup_after_exit(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!killer.is_alive().unwrap());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use tokio::io::AsyncReadExt as _;

    const HELPER_ENV: &str = "KLOOP_PROCESS_TREE_WINDOWS_HELPER";
    const HELPER_MARKER_ENV: &str = "KLOOP_PROCESS_TREE_WINDOWS_MARKER";
    const HELPER_ENV_ROUNDTRIP_MARKER: &str = "KLOOP_PROCESS_TREE_WINDOWS_ENV_ROUNDTRIP_MARKER";
    const HELPER_HANDLE_MODE: &str = "KLOOP_PROCESS_TREE_WINDOWS_HANDLE_MODE";
    static TEST_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "kloop-process-tree-{tag}-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn cmd_path() -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32")
            .join("cmd.exe")
    }

    fn cmd_spec(command: &str) -> ProcessSpec {
        let mut spec = ProcessSpec::new(cmd_path(), std::env::current_dir().unwrap());
        spec.arg("/D");
        spec.arg("/S");
        spec.arg("/C");
        spec.arg(command);
        spec
    }

    fn roundtrip_env_name() -> OsString {
        use std::os::windows::ffi::OsStringExt as _;

        OsString::from_wide(&[
            b'K' as u16,
            b'L' as u16,
            b'O' as u16,
            b'O' as u16,
            b'P' as u16,
            b'_' as u16,
            0xd800,
        ])
    }

    fn roundtrip_env_value() -> OsString {
        use std::os::windows::ffi::OsStringExt as _;

        OsString::from_wide(&[0xe000, 0xd83d, 0xde80])
    }

    fn handle_count() -> u32 {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        use windows_sys::Win32::System::Threading::GetProcessHandleCount;

        let mut count = 0;
        let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        assert_ne!(ok, 0);
        count
    }

    #[derive(Clone, Copy, Debug)]
    struct HandleSample {
        before_spawn: u32,
        spawn_peak: u32,
        post_drop: u32,
    }

    fn median(values: impl IntoIterator<Item = u32>) -> u32 {
        let mut values = values.into_iter().collect::<Vec<_>>();
        values.sort_unstable();
        values[values.len() / 2]
    }

    fn assert_handle_samples_do_not_grow(mode: &str, samples: &[HandleSample], allowance: u32) {
        let midpoint = samples.len() / 2;
        assert!(midpoint > 0 && samples.len().is_multiple_of(2));
        let (early, late) = samples.split_at(midpoint);
        let early_before = median(early.iter().map(|sample| sample.before_spawn));
        let late_before = median(late.iter().map(|sample| sample.before_spawn));
        let early_peak = median(early.iter().map(|sample| sample.spawn_peak));
        let late_peak = median(late.iter().map(|sample| sample.spawn_peak));
        let early_post_drop = median(early.iter().map(|sample| sample.post_drop));
        let late_post_drop = median(late.iter().map(|sample| sample.post_drop));
        assert!(
            late_before <= early_before.saturating_add(allowance),
            "{mode} pre-spawn handles grew from median {early_before} to {late_before}: {samples:?}"
        );
        assert!(
            late_peak <= early_peak.saturating_add(allowance),
            "{mode} spawn-peak handles grew from median {early_peak} to {late_peak}: {samples:?}"
        );
        assert!(
            late_post_drop <= early_post_drop.saturating_add(allowance),
            "{mode} post-drop handles grew from median {early_post_drop} to {late_post_drop}: {samples:?}"
        );
    }

    async fn collect_handle_sample(debug_descendants: bool) -> HandleSample {
        let before_spawn = handle_count();
        let mut spec = cmd_spec("exit 0");
        if debug_descendants {
            spec.require_windows_descendant_debugging();
        }
        let mut child = spawn(spec).unwrap();
        let spawn_peak = handle_count();
        assert!(child.wait().await.unwrap().success());
        child
            .cleanup_after_exit(Duration::from_secs(2))
            .await
            .unwrap();
        drop(child);
        HandleSample {
            before_spawn,
            spawn_peak,
            post_drop: handle_count(),
        }
    }

    async fn assert_isolated_handle_growth(mode: &str) {
        let (debug_descendants, allowance) = match mode {
            "normal" => (false, 4),
            "debug" => (true, 6),
            other => panic!("unknown handle-growth mode {other}"),
        };
        let _warmup = collect_handle_sample(debug_descendants).await;
        let mut samples = Vec::with_capacity(24);
        for _ in 0..24 {
            samples.push(collect_handle_sample(debug_descendants).await);
        }
        assert_handle_samples_do_not_grow(mode, &samples, allowance);
    }

    fn run_handle_growth_helper(mode: &str) {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "process_tree::windows_tests::windows_handle_growth_helper",
                "--nocapture",
            ])
            .env(HELPER_HANDLE_MODE, mode)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode} handle-growth helper failed with {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn process_has_exited(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
        use windows_sys::Win32::System::Threading::OpenProcess;
        use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return true;
        }
        let exited = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
        unsafe {
            CloseHandle(handle);
        }
        exited
    }

    async fn wait_for_process_exit(pid: u32) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !process_has_exited(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("process {pid} survived containment cleanup"));
    }

    #[test]
    fn windows_descendant_helper() {
        if std::env::var_os(HELPER_ENV).is_none() {
            return;
        }
        let marker = PathBuf::from(std::env::var_os(HELPER_MARKER_ENV).unwrap());
        let child = Command::new(cmd_path())
            .args(["/D", "/C", "ping 127.0.0.1 -n 30 > NUL"])
            .spawn()
            .unwrap();
        std::fs::write(marker, child.id().to_string()).unwrap();
        drop(child);
    }

    #[test]
    fn windows_environment_helper() {
        let Some(marker) = std::env::var_os(HELPER_ENV_ROUNDTRIP_MARKER) else {
            return;
        };
        assert_eq!(
            std::env::var_os(roundtrip_env_name()),
            Some(roundtrip_env_value())
        );
        std::fs::write(marker, b"ok").unwrap();
    }

    #[tokio::test]
    async fn windows_handle_growth_helper() {
        let Some(mode) = std::env::var_os(HELPER_HANDLE_MODE) else {
            return;
        };
        assert_isolated_handle_growth(&mode.to_string_lossy()).await;
    }

    #[tokio::test]
    async fn environment_keys_and_values_round_trip_without_loss() {
        let dir = TestDir::new("environment");
        let marker = dir.0.join("roundtrip.txt");
        let mut spec = ProcessSpec::new(std::env::current_exe().unwrap(), &dir.0);
        spec.arg("--exact");
        spec.arg("process_tree::windows_tests::windows_environment_helper");
        spec.arg("--nocapture");
        spec.env(HELPER_ENV_ROUNDTRIP_MARKER, marker.as_os_str());
        spec.env(roundtrip_env_name(), roundtrip_env_value());
        let mut child = spawn(spec).unwrap();
        let exit = child.wait().await.unwrap();
        child
            .cleanup_after_exit(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(exit.success());
        assert_eq!(std::fs::read(marker).unwrap(), b"ok");
    }

    #[test]
    fn suspended_spawn_faults_never_run_user_code() {
        let dir = TestDir::new("suspended");
        for (index, fault) in [
            super::windows::SpawnFault::BeforeAssign,
            super::windows::SpawnFault::BeforeResume,
        ]
        .into_iter()
        .enumerate()
        {
            let marker = dir.0.join(format!("fault-{index}.txt"));
            let command = format!("echo ran>\"{}\"", marker.display());
            let error = super::windows::spawn_with_fault(cmd_spec(&command), fault)
                .err()
                .expect("fault must fail")
                .to_string();
            assert!(error.contains("injected failure"), "{error}");
            assert!(!marker.exists(), "suspended user code wrote {marker:?}");
        }
    }

    #[test]
    fn real_job_assignment_failure_reaps_suspended_root_without_running_it() {
        let dir = TestDir::new("assign-failure");
        let marker = dir.0.join("assign-failure.txt");
        let command = format!("echo ran>\"{}\"", marker.display());
        let error = super::windows::spawn_with_fault(
            cmd_spec(&command),
            super::windows::SpawnFault::RealAssignFailure,
        )
        .err()
        .expect("active-process limit must reject the second Job member");
        assert!(
            error.raw_os_error().is_some(),
            "failure must come from AssignProcessToJobObject: {error}"
        );
        assert!(!marker.exists(), "suspended user code wrote {marker:?}");
    }

    #[tokio::test]
    async fn leader_exit_cleans_descendant_and_releases_inherited_pipes() {
        let dir = TestDir::new("descendant");
        let marker = dir.0.join("descendant.pid");
        let mut spec = ProcessSpec::new(std::env::current_exe().unwrap(), &dir.0);
        spec.arg("--exact");
        spec.arg("process_tree::windows_tests::windows_descendant_helper");
        spec.arg("--nocapture");
        spec.env(HELPER_ENV, "1");
        spec.env(HELPER_MARKER_ENV, marker.as_os_str());
        let mut child = spawn(spec).unwrap();
        let killer = child.killer();
        let mut stdout = child.take_stdout().unwrap();
        let mut stderr = child.take_stderr().unwrap();
        let stdout_reader = tokio::spawn(async move {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).await.map(|_| bytes)
        });
        let stderr_reader = tokio::spawn(async move {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).await.map(|_| bytes)
        });

        let exit = child.wait().await.unwrap();
        assert!(exit.success());
        assert!(marker.is_file());
        assert!(
            killer.is_alive().unwrap(),
            "descendant should still be a Job member"
        );
        child
            .cleanup_after_exit(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!killer.is_alive().unwrap());
        tokio::time::timeout(Duration::from_secs(2), stdout_reader)
            .await
            .expect("stdout reader reached EOF")
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), stderr_reader)
            .await
            .expect("stderr reader reached EOF")
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn debug_gate_recaptures_a_silent_breakaway_descendant() {
        let dir = TestDir::new("debug-breakaway");
        let marker = dir.0.join("descendant.pid");
        let mut spec = ProcessSpec::new(std::env::current_exe().unwrap(), &dir.0);
        spec.arg("--exact");
        spec.arg("process_tree::windows_tests::windows_descendant_helper");
        spec.arg("--nocapture");
        spec.env(HELPER_ENV, "1");
        spec.env(HELPER_MARKER_ENV, marker.as_os_str());
        spec.require_windows_descendant_debugging();
        let mut child = super::windows::spawn_with_fault(
            spec,
            super::windows::SpawnFault::DebugDescendantBreakaway,
        )
        .unwrap();
        let killer = child.killer();

        assert!(child.wait().await.unwrap().success());
        let pid: u32 = std::fs::read_to_string(&marker)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !process_has_exited(pid),
            "breakaway helper exited too early"
        );
        assert!(
            killer.is_alive().unwrap(),
            "debug gate must place the breakaway process in a containment Job"
        );
        child
            .cleanup_after_exit(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!killer.is_alive().unwrap());
        wait_for_process_exit(pid).await;
    }

    #[tokio::test]
    async fn repeated_terminate_reaps_the_job() {
        let mut child = spawn(cmd_spec("ping 127.0.0.1 -n 30 > NUL")).unwrap();
        let killer = child.killer();
        killer.terminate().unwrap();
        killer.terminate().unwrap();
        child
            .terminate_and_wait(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!killer.is_alive().unwrap());
    }

    #[tokio::test]
    async fn dropping_wait_future_and_child_terminates_the_job() {
        let mut child = spawn(cmd_spec("ping 127.0.0.1 -n 30 > NUL")).unwrap();
        let killer = child.killer();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), child.wait())
                .await
                .is_err(),
            "root unexpectedly exited before the wait future was dropped"
        );
        drop(child);
        tokio::time::timeout(Duration::from_secs(2), async {
            while killer.is_alive().unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Child::drop terminated every Job member");
    }

    #[tokio::test]
    async fn cancelled_waits_reuse_one_process_waiter() {
        let mut child = spawn(cmd_spec("ping 127.0.0.1 -n 30 > NUL")).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), child.wait())
                .await
                .is_err(),
            "root unexpectedly exited before wait cancellation"
        );
        let waiter_id = child
            .inner
            .waiter_id()
            .expect("cancelled wait keeps its blocking process waiter");
        for _ in 0..16 {
            assert!(
                tokio::time::timeout(Duration::from_millis(20), child.wait())
                    .await
                    .is_err(),
                "root unexpectedly exited before repeated wait cancellation"
            );
            assert_eq!(
                child.inner.waiter_id(),
                Some(waiter_id),
                "wait cancellation must reuse one duplicated process handle"
            );
        }
        child
            .terminate_and_wait(Duration::from_secs(2))
            .await
            .unwrap();
    }

    #[test]
    fn process_job_thread_and_pipe_handles_do_not_grow_linearly() {
        run_handle_growth_helper("normal");
    }

    #[test]
    fn debugged_process_job_thread_and_pipe_handles_do_not_grow_linearly() {
        run_handle_growth_helper("debug");
    }
}
