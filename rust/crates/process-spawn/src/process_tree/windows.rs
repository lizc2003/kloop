use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::io::FromRawHandle as _;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Foundation::DBG_CONTINUE;
use windows_sys::Win32::Foundation::DBG_EXCEPTION_NOT_HANDLED;
use windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS;
use windows_sys::Win32::Foundation::DuplicateHandle;
use windows_sys::Win32::Foundation::EXCEPTION_BREAKPOINT;
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Foundation::SetHandleInformation;
use windows_sys::Win32::Foundation::WAIT_FAILED;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Globalization::CSTR_EQUAL;
use windows_sys::Win32::Globalization::CSTR_GREATER_THAN;
use windows_sys::Win32::Globalization::CSTR_LESS_THAN;
use windows_sys::Win32::Globalization::CompareStringOrdinal;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
use windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING;
use windows_sys::Win32::System::Diagnostics::Debug::CREATE_PROCESS_DEBUG_EVENT;
use windows_sys::Win32::System::Diagnostics::Debug::ContinueDebugEvent;
use windows_sys::Win32::System::Diagnostics::Debug::DEBUG_EVENT;
use windows_sys::Win32::System::Diagnostics::Debug::DebugSetProcessKillOnExit;
use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_DEBUG_EVENT;
use windows_sys::Win32::System::Diagnostics::Debug::EXIT_PROCESS_DEBUG_EVENT;
use windows_sys::Win32::System::Diagnostics::Debug::LOAD_DLL_DEBUG_EVENT;
use windows_sys::Win32::System::Diagnostics::Debug::WaitForDebugEvent;
use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
use windows_sys::Win32::System::JobObjects::CreateJobObjectW;
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
#[cfg(test)]
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
#[cfg(test)]
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
use windows_sys::Win32::System::JobObjects::JOBOBJECT_BASIC_ACCOUNTING_INFORMATION;
use windows_sys::Win32::System::JobObjects::JOBOBJECT_EXTENDED_LIMIT_INFORMATION;
use windows_sys::Win32::System::JobObjects::JobObjectBasicAccountingInformation;
use windows_sys::Win32::System::JobObjects::JobObjectExtendedLimitInformation;
use windows_sys::Win32::System::JobObjects::QueryInformationJobObject;
use windows_sys::Win32::System::JobObjects::SetInformationJobObject;
use windows_sys::Win32::System::JobObjects::TerminateJobObject;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;
use windows_sys::Win32::System::Threading::CREATE_UNICODE_ENVIRONMENT;
use windows_sys::Win32::System::Threading::CreateProcessW;
use windows_sys::Win32::System::Threading::DEBUG_PROCESS;
use windows_sys::Win32::System::Threading::DeleteProcThreadAttributeList;
use windows_sys::Win32::System::Threading::EXTENDED_STARTUPINFO_PRESENT;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::GetExitCodeProcess;
use windows_sys::Win32::System::Threading::INFINITE;
use windows_sys::Win32::System::Threading::InitializeProcThreadAttributeList;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_HANDLE_LIST;
use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_SET_QUOTA;
use windows_sys::Win32::System::Threading::PROCESS_TERMINATE;
use windows_sys::Win32::System::Threading::ResumeThread;
use windows_sys::Win32::System::Threading::STARTF_USESTDHANDLES;
use windows_sys::Win32::System::Threading::STARTUPINFOEXW;
#[cfg(test)]
use windows_sys::Win32::System::Threading::STARTUPINFOW;
use windows_sys::Win32::System::Threading::TerminateProcess;
use windows_sys::Win32::System::Threading::UpdateProcThreadAttribute;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::ProcessExit;
use super::ProcessPipe;
use super::ProcessSpec;
use super::ProcessStdio;
use super::ProcessWriter;
use super::batch;

#[derive(Debug)]
struct OwnedHandle(HANDLE);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    fn new(handle: HANDLE) -> io::Result<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(Self(handle))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }

    fn duplicate(&self, inheritable: bool) -> io::Result<Self> {
        duplicate_handle(self.0, inheritable)
    }

    fn into_file(self) -> File {
        let handle = self.0;
        std::mem::forget(self);
        unsafe { File::from_raw_handle(handle as _) }
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct Job {
    handle: OwnedHandle,
}

struct JobSet {
    root: Job,
    descendants: Job,
    lifecycle: Mutex<JobLifecycle>,
}

struct JobLifecycle {
    admission_open: bool,
    termination_complete: bool,
}

unsafe impl Send for Job {}
unsafe impl Sync for Job {}
unsafe impl Send for JobSet {}
unsafe impl Sync for JobSet {}

impl JobSet {
    fn lifecycle(&self) -> std::sync::MutexGuard<'_, JobLifecycle> {
        self.lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn admit_descendant(&self, process_id: u32) -> io::Result<bool> {
        let lifecycle = self.lifecycle();
        let process = OwnedHandle::new(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA | PROCESS_TERMINATE,
                0,
                process_id,
            )
        })
        .map_err(|error| {
            io::Error::other(format!(
                "cannot open suspended Windows descendant for Job admission: {error}"
            ))
        })?;
        if !lifecycle.admission_open {
            if unsafe { TerminateProcess(process.raw(), 1) } == 0 {
                return Err(io::Error::other(format!(
                    "cannot terminate Windows descendant after Job admission closed: {}",
                    last_error()
                )));
            }
            return Ok(false);
        }
        let in_job = match process_in_job(process.raw(), &self.root).and_then(|in_root| {
            if in_root {
                Ok(true)
            } else {
                process_in_job(process.raw(), &self.descendants)
            }
        }) {
            Ok(in_job) => in_job,
            Err(error) => {
                return Err(terminate_after_admission_failure(process.raw(), error));
            }
        };
        if !in_job
            && unsafe { AssignProcessToJobObject(self.descendants.handle.raw(), process.raw()) }
                == 0
        {
            let error = io::Error::other(format!(
                "cannot assign suspended Windows descendant to containment Job: {}",
                last_error()
            ));
            return Err(terminate_after_admission_failure(process.raw(), error));
        }
        Ok(true)
    }

    fn terminate(&self) -> io::Result<()> {
        let mut lifecycle = self.lifecycle();
        if lifecycle.termination_complete {
            return Ok(());
        }
        lifecycle.admission_open = false;
        let mut first_error = None;
        for job in [&self.descendants, &self.root] {
            if unsafe { TerminateJobObject(job.handle.raw(), 1) } == 0 && first_error.is_none() {
                first_error = Some(last_error());
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        lifecycle.termination_complete = true;
        Ok(())
    }
}

fn terminate_after_admission_failure(process: HANDLE, error: io::Error) -> io::Error {
    if unsafe { TerminateProcess(process, 1) } == 0 {
        io::Error::other(format!(
            "{error}; additionally failed to terminate the unadmitted descendant: {}",
            last_error()
        ))
    } else {
        error
    }
}

#[derive(Clone)]
pub(super) struct Killer {
    jobs: Arc<JobSet>,
}

pub(super) struct Child {
    process: OwnedHandle,
    killer: Killer,
    debugger: Option<Debugger>,
    stdin: Option<ProcessWriter>,
    stdout: Option<ProcessPipe>,
    stderr: Option<ProcessPipe>,
    waiter: Option<tokio::task::JoinHandle<io::Result<()>>>,
    exit: Option<ProcessExit>,
}

struct ChildStdio {
    stdin: OwnedHandle,
    stdout: OwnedHandle,
    stderr: OwnedHandle,
    parent_stdin: Option<File>,
    parent_stdout: Option<File>,
    parent_stderr: Option<File>,
}

struct Debugger {
    thread: Option<JoinHandle<()>>,
    failure: Arc<Mutex<Option<DebugFailure>>>,
}

#[derive(Clone)]
struct DebugFailure {
    raw_os_error: Option<i32>,
    message: String,
}

struct DebugSpawned {
    process: OwnedHandle,
    jobs: Arc<JobSet>,
    stdin: Option<File>,
    stdout: Option<File>,
    stderr: Option<File>,
}

struct AttributeList {
    storage: Vec<usize>,
    handles: Box<[HANDLE]>,
    ptr: windows_sys::Win32::System::Threading::LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl AttributeList {
    fn for_handles(handles: &[HANDLE]) -> io::Result<Self> {
        let handles = handles.to_vec().into_boxed_slice();
        let mut bytes = 0usize;
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes);
        }
        if bytes == 0 {
            return Err(last_error());
        }
        let words = bytes.div_ceil(size_of::<usize>());
        let mut storage = vec![0usize; words];
        let list = storage.as_mut_ptr() as _;
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
            return Err(last_error());
        }
        let updated = unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                std::mem::size_of_val(handles.as_ref()),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if updated == 0 {
            let error = last_error();
            unsafe {
                DeleteProcThreadAttributeList(list);
            }
            return Err(error);
        }
        Ok(Self {
            storage,
            handles,
            ptr: list,
        })
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.ptr);
        }
        let _ = (&self.storage, &self.handles);
    }
}

pub(super) fn spawn(spec: ProcessSpec) -> io::Result<Child> {
    spawn_impl(spec, SpawnFault::None)
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SpawnFault {
    None,
    BeforeAssign,
    BeforeResume,
    RealAssignFailure,
    DebugDescendantBreakaway,
}

#[cfg(not(test))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SpawnFault {
    None,
}

#[cfg(test)]
pub(super) fn spawn_with_fault(spec: ProcessSpec, fault: SpawnFault) -> io::Result<Child> {
    spawn_impl(spec, fault)
}

fn spawn_impl(spec: ProcessSpec, fault: SpawnFault) -> io::Result<Child> {
    #[cfg(not(test))]
    let _ = fault;
    if spec.windows_debug_descendants {
        return spawn_debugged(spec, fault);
    }
    let root = create_suspended_root(spec, CreationMode::Plain, fault)?;
    let stdin = root
        .stdin
        .map(tokio::fs::File::from_std)
        .map(|pipe| Box::pin(pipe) as ProcessWriter);
    let stdout = root
        .stdout
        .map(tokio::fs::File::from_std)
        .map(|pipe| Box::pin(pipe) as ProcessPipe);
    let stderr = root
        .stderr
        .map(tokio::fs::File::from_std)
        .map(|pipe| Box::pin(pipe) as ProcessPipe);
    Ok(Child {
        process: root.process,
        killer: Killer { jobs: root.jobs },
        debugger: None,
        stdin,
        stdout,
        stderr,
        waiter: None,
        exit: None,
    })
}

fn spawn_debugged(spec: ProcessSpec, fault: SpawnFault) -> io::Result<Child> {
    let cancel = spec.cancel.clone();
    let failure = Arc::new(Mutex::new(None));
    let thread_failure = failure.clone();
    let (startup_tx, startup_rx) = mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("kloop-job-debugger".into())
        .spawn(
            move || match create_suspended_root(spec, CreationMode::DebugDescendants, fault) {
                Ok(root) => {
                    let parent_process = match root.process.duplicate(false) {
                        Ok(process) => process,
                        Err(error) => {
                            terminate_jobs(&root.jobs);
                            let _ = startup_tx.send(Err(error));
                            return;
                        }
                    };
                    let spawned = DebugSpawned {
                        process: parent_process,
                        jobs: root.jobs.clone(),
                        stdin: root.stdin,
                        stdout: root.stdout,
                        stderr: root.stderr,
                    };
                    if startup_tx.send(Ok(spawned)).is_err() {
                        terminate_jobs(&root.jobs);
                        return;
                    }
                    if let Err(error) = debug_descendants(root.pid, &root.jobs, cancel.as_deref()) {
                        record_debug_failure(&thread_failure, &error);
                        terminate_jobs(&root.jobs);
                    }
                }
                Err(error) => {
                    let _ = startup_tx.send(Err(error));
                }
            },
        )
        .map_err(|error| {
            io::Error::other(format!("cannot start Windows descendant debugger: {error}"))
        })?;

    let spawned = match startup_rx.recv() {
        Ok(Ok(spawned)) => spawned,
        Ok(Err(error)) => {
            let _ = thread.join();
            return Err(error);
        }
        Err(error) => {
            let _ = thread.join();
            return Err(io::Error::other(format!(
                "Windows descendant debugger startup channel closed: {error}"
            )));
        }
    };
    let stdin = spawned
        .stdin
        .map(tokio::fs::File::from_std)
        .map(|pipe| Box::pin(pipe) as ProcessWriter);
    let stdout = spawned
        .stdout
        .map(tokio::fs::File::from_std)
        .map(|pipe| Box::pin(pipe) as ProcessPipe);
    let stderr = spawned
        .stderr
        .map(tokio::fs::File::from_std)
        .map(|pipe| Box::pin(pipe) as ProcessPipe);
    Ok(Child {
        process: spawned.process,
        killer: Killer { jobs: spawned.jobs },
        debugger: Some(Debugger {
            thread: Some(thread),
            failure,
        }),
        stdin,
        stdout,
        stderr,
        waiter: None,
        exit: None,
    })
}

/// A root that has been created suspended, put in its Job Object, and resumed.
/// The parent's ends of its stdio are already the only copies left open.
struct SuspendedRoot {
    process: OwnedHandle,
    jobs: Arc<JobSet>,
    pid: u32,
    stdin: Option<File>,
    stdout: Option<File>,
    stderr: Option<File>,
}

/// Which root is being created. The debug path adds `DEBUG_PROCESS` and makes
/// the calling thread the debugger; everything below the flags — validation,
/// Job Object, creation gate, attribute list, the suspended create, the Job
/// assignment and the resume — is the same, so it has one implementation.
#[derive(Clone, Copy)]
enum CreationMode {
    Plain,
    DebugDescendants,
}

fn create_suspended_root(
    spec: ProcessSpec,
    mode: CreationMode,
    fault: SpawnFault,
) -> io::Result<SuspendedRoot> {
    #[cfg(not(test))]
    let _ = fault;
    let ProcessSpec {
        executable,
        args,
        cwd,
        env_add,
        env_remove,
        stdin,
        stdout,
        stderr,
        cancel,
        windows_debug_descendants: _,
    } = spec;
    if !executable.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows process executable must be absolute",
        ));
    }
    let debug = matches!(mode, CreationMode::DebugDescendants);
    let jobs = Arc::new(create_job_set()?);
    #[cfg(test)]
    if debug && fault == SpawnFault::DebugDescendantBreakaway {
        enable_silent_breakaway(&jobs.root)?;
    }
    #[cfg(test)]
    let _full_job_member = if fault == SpawnFault::RealAssignFailure {
        Some(
            fill_job_to_active_process_limit(&jobs.root, &cwd).map_err(|error| {
                io::Error::other(format!(
                    "cannot prepare real Job assignment failure: {error}"
                ))
            })?,
        )
    } else {
        None
    };
    let creation_guard = crate::lock();
    if cancel.as_ref().is_some_and(|cancelled| cancelled()) {
        return Err(creation_cancelled());
    }
    let mut stdio = prepare_stdio(stdin, stdout, stderr)?;
    let attributes =
        AttributeList::for_handles(&[stdio.stdin.raw(), stdio.stdout.raw(), stdio.stderr.raw()])?;
    let (application, mut command_line) = application_and_command_line(&executable, &args)?;
    let executable_wide = wide_nul(application.as_os_str(), "executable")?;
    let cwd_wide = wide_nul(cwd.as_os_str(), "working directory")?;
    let environment = environment_block(
        env_add,
        env_remove,
        batch::is_batch_script(&executable),
        debug,
    )?;

    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdio.stdin.raw();
    startup.StartupInfo.hStdOutput = stdio.stdout.raw();
    startup.StartupInfo.hStdError = stdio.stderr.raw();
    startup.lpAttributeList = attributes.ptr;
    let mut flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
    if debug {
        flags |= DEBUG_PROCESS;
    }
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        CreateProcessW(
            executable_wide.as_ptr(),
            command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            flags,
            environment.as_ptr().cast(),
            cwd_wide.as_ptr(),
            (&startup as *const STARTUPINFOEXW).cast(),
            &mut info,
        )
    } == 0
    {
        return Err(last_error());
    }
    let process = OwnedHandle::new(info.hProcess)?;
    let thread = OwnedHandle::new(info.hThread)?;
    if debug && unsafe { DebugSetProcessKillOnExit(1) } == 0 {
        let error = io::Error::other(format!(
            "cannot make Windows descendant debugger fail closed: {}",
            last_error()
        ));
        unsafe {
            TerminateProcess(process.raw(), 1);
        }
        return Err(error);
    }

    #[cfg(test)]
    if fault == SpawnFault::BeforeAssign {
        kill_unassigned_root(&process, debug);
        return Err(io::Error::other("injected failure before Job assignment"));
    }
    if unsafe { AssignProcessToJobObject(jobs.root.handle.raw(), process.raw()) } == 0 {
        let error = last_error();
        kill_unassigned_root(&process, debug);
        return Err(error);
    }
    #[cfg(test)]
    if fault == SpawnFault::RealAssignFailure {
        terminate_created_root(&jobs, &process, debug);
        return Err(io::Error::other(
            "expected active-process limit to reject Job assignment",
        ));
    }
    #[cfg(test)]
    if fault == SpawnFault::BeforeResume {
        terminate_created_root(&jobs, &process, debug);
        return Err(io::Error::other("injected failure before root resume"));
    }
    if cancel.as_ref().is_some_and(|cancelled| cancelled()) {
        terminate_created_root(&jobs, &process, debug);
        return Err(creation_cancelled());
    }
    if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
        let error = last_error();
        terminate_created_root(&jobs, &process, debug);
        return Err(error);
    }
    if cancel.as_ref().is_some_and(|cancelled| cancelled()) {
        terminate_created_root(&jobs, &process, debug);
        return Err(creation_cancelled());
    }
    drop(thread);
    drop(attributes);
    let root = SuspendedRoot {
        process,
        jobs,
        pid: info.dwProcessId,
        stdin: stdio.parent_stdin.take(),
        stdout: stdio.parent_stdout.take(),
        stderr: stdio.parent_stderr.take(),
    };
    // The parent's copies of the child ends must not outlive creation, or the
    // pipes never reach EOF when the child exits.
    drop(stdio);
    drop(creation_guard);

    Ok(root)
}

/// Kill a root the Job Object does not own yet — the process would otherwise
/// survive the failed creation, since no Job was assigned to reap it. Under
/// `DEBUG_PROCESS` the calling thread is the debugger and has not entered its
/// event loop yet, so waiting could block on an exit debug event only that
/// thread can continue (plan 326 review).
fn kill_unassigned_root(process: &OwnedHandle, debug: bool) {
    unsafe {
        TerminateProcess(process.raw(), 1);
        if !debug {
            WaitForSingleObject(process.raw(), INFINITE);
        }
    }
}

/// Terminate a root that was already assigned to its Job. The debug path must
/// not wait for the process here for the same event-loop reason as
/// [`kill_unassigned_root`]; `TerminateJobObject` is enough to stop a suspended
/// child, and the debug event loop (or thread exit) finishes it.
fn terminate_created_root(jobs: &JobSet, process: &OwnedHandle, debug: bool) {
    if debug {
        terminate_jobs(jobs);
    } else {
        terminate_job_and_wait(&jobs.root, process);
    }
}

fn creation_cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "process creation cancelled")
}

impl Debugger {
    async fn finish(&mut self, deadline: tokio::time::Instant) -> io::Result<()> {
        let cleared = super::wait_until_clear(deadline, || {
            Ok(self
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished()))
        })
        .await?;
        if !cleared {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for Windows descendant debugger",
            ));
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| io::Error::other("Windows descendant debugger panicked"))?;
        }
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match failure {
            Some(failure) => Err(failure.into_error()),
            None => Ok(()),
        }
    }
}

impl DebugFailure {
    fn from_error(error: &io::Error) -> Self {
        Self {
            raw_os_error: error.raw_os_error(),
            message: error.to_string(),
        }
    }

    fn into_error(self) -> io::Error {
        match self.raw_os_error {
            Some(code) => io::Error::other(format!(
                "{} ({})",
                self.message,
                io::Error::from_raw_os_error(code)
            )),
            None => io::Error::other(self.message),
        }
    }
}

fn record_debug_failure(failure: &Mutex<Option<DebugFailure>>, error: &io::Error) {
    let mut failure = failure
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if failure.is_none() {
        *failure = Some(DebugFailure::from_error(error));
    }
}

fn debug_descendants(
    root_pid: u32,
    jobs: &JobSet,
    cancel: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> io::Result<()> {
    let mut processes = HashSet::new();
    let mut pending_initial_breakpoints = HashSet::new();
    let mut cancelling = false;
    loop {
        let mut event: DEBUG_EVENT = unsafe { std::mem::zeroed() };
        if unsafe { WaitForDebugEvent(&mut event, INFINITE) } == 0 {
            return Err(io::Error::other(format!(
                "Windows descendant debugger wait failed: {}",
                last_error()
            )));
        }
        // The root executes user code only after the debugger continues its
        // initial breakpoint. A cancelled/dropped caller must stop the tree
        // instead of forwarding that event (plan 326 review).
        if cancel.is_some_and(|cancelled| cancelled()) {
            if !cancelling {
                cancelling = true;
                terminate_jobs(jobs);
            }
        }

        let mut event_failure = None;
        let mut all_exited = false;
        match event.dwDebugEventCode {
            CREATE_PROCESS_DEBUG_EVENT => {
                let info = unsafe { event.u.CreateProcessInfo };
                close_debug_file(info.hFile);
                processes.insert(event.dwProcessId);
                pending_initial_breakpoints.insert(event.dwProcessId);
                if event.dwProcessId != root_pid {
                    match jobs.admit_descendant(event.dwProcessId) {
                        Ok(true) => {}
                        Ok(false) => {}
                        Err(error) => event_failure = Some(error),
                    }
                    if event_failure.is_some() {
                        unsafe {
                            TerminateProcess(info.hProcess, 1);
                        }
                        terminate_jobs(jobs);
                    }
                }
            }
            LOAD_DLL_DEBUG_EVENT => {
                close_debug_file(unsafe { event.u.LoadDll.hFile });
            }
            EXIT_PROCESS_DEBUG_EVENT => {
                processes.remove(&event.dwProcessId);
                pending_initial_breakpoints.remove(&event.dwProcessId);
                all_exited = processes.is_empty();
            }
            _ => {}
        }

        let status = debugger_continue_status(
            cancelling,
            &mut pending_initial_breakpoints,
            event.dwDebugEventCode,
            event.dwProcessId,
            if event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT {
                let exception = unsafe { event.u.Exception };
                Some((
                    exception.ExceptionRecord.ExceptionCode,
                    exception.dwFirstChance,
                ))
            } else {
                None
            },
        );
        if unsafe { ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status) } == 0 {
            return Err(io::Error::other(format!(
                "Windows descendant debugger continue failed: {}",
                last_error()
            )));
        }
        if let Some(error) = event_failure {
            return Err(error);
        }
        if all_exited {
            return Ok(());
        }
    }
}

/// While cancelling, never forward an exception to a process that should die:
/// an unhandled exception terminates it instead of letting user code run.
fn debugger_continue_status(
    cancelling: bool,
    pending_initial_breakpoints: &mut HashSet<u32>,
    event_code: u32,
    process_id: u32,
    exception: Option<(i32, u32)>,
) -> i32 {
    if cancelling {
        return if event_code == EXCEPTION_DEBUG_EVENT {
            DBG_EXCEPTION_NOT_HANDLED
        } else {
            DBG_CONTINUE
        };
    }
    match (event_code, exception) {
        (EXCEPTION_DEBUG_EVENT, Some((code, first_chance))) => {
            exception_continue_status(pending_initial_breakpoints, process_id, code, first_chance)
        }
        _ => DBG_CONTINUE,
    }
}

fn exception_continue_status(
    pending_initial_breakpoints: &mut HashSet<u32>,
    process_id: u32,
    exception_code: i32,
    first_chance: u32,
) -> i32 {
    if first_chance != 0
        && exception_code == EXCEPTION_BREAKPOINT
        && pending_initial_breakpoints.remove(&process_id)
    {
        DBG_CONTINUE
    } else {
        DBG_EXCEPTION_NOT_HANDLED
    }
}

fn process_in_job(process: HANDLE, job: &Job) -> io::Result<bool> {
    let mut in_job = 0;
    if unsafe { IsProcessInJob(process, job.handle.raw(), &mut in_job) } == 0 {
        return Err(io::Error::other(format!(
            "cannot inspect Windows descendant Job membership: {}",
            last_error()
        )));
    }
    Ok(in_job != 0)
}

fn close_debug_file(handle: HANDLE) {
    if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
        unsafe {
            CloseHandle(handle);
        }
    }
}

fn terminate_job_and_wait(job: &Job, process: &OwnedHandle) {
    unsafe {
        TerminateJobObject(job.handle.raw(), 1);
        WaitForSingleObject(process.raw(), INFINITE);
    }
}

fn terminate_jobs(jobs: &JobSet) {
    let _ = jobs.terminate();
}

fn create_job_set() -> io::Result<JobSet> {
    Ok(JobSet {
        root: create_job()?,
        descendants: create_job()?,
        lifecycle: Mutex::new(JobLifecycle {
            admission_open: true,
            termination_complete: false,
        }),
    })
}

fn create_job() -> io::Result<Job> {
    let handle = OwnedHandle::new(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            handle.raw(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok(Job { handle })
}

#[cfg(test)]
fn enable_silent_breakaway(job: &Job) -> io::Result<()> {
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    if unsafe {
        SetInformationJobObject(
            job.handle.raw(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok(())
}

#[cfg(test)]
fn fill_job_to_active_process_limit(
    job: &Job,
    cwd: &std::path::Path,
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    if unsafe {
        SetInformationJobObject(
            job.handle.raw(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(last_error());
    }

    let (process, thread) = create_suspended_test_process(cwd)?;
    if unsafe { AssignProcessToJobObject(job.handle.raw(), process.raw()) } == 0 {
        let error = last_error();
        unsafe {
            TerminateProcess(process.raw(), 1);
            WaitForSingleObject(process.raw(), INFINITE);
        }
        return Err(error);
    }
    Ok((process, thread))
}

#[cfg(test)]
fn create_suspended_test_process(cwd: &std::path::Path) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let executable =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32")
            .join("cmd.exe");
    let executable_wide = wide_nul(executable.as_os_str(), "test executable")?;
    let cwd_wide = wide_nul(cwd.as_os_str(), "test working directory")?;
    let mut command_line = command_line(
        executable.as_os_str(),
        &["/D".into(), "/C".into(), "exit 0".into()],
    )?;
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        CreateProcessW(
            executable_wide.as_ptr(),
            command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_SUSPENDED,
            ptr::null(),
            cwd_wide.as_ptr(),
            &startup,
            &mut info,
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok((
        OwnedHandle::new(info.hProcess)?,
        OwnedHandle::new(info.hThread)?,
    ))
}

/// The application to create and its command line. `CreateProcessW` runs a
/// batch file through `cmd.exe`; naming the interpreter explicitly (with the
/// escaping from [`batch`]) is the documented form and keeps cmd's parsing
/// away from our own argv quoting. cmd does not understand verbatim paths, so
/// the script goes through the same `\\?\` conversion the standard library
/// applies.
fn application_and_command_line(
    executable: &Path,
    args: &[OsString],
) -> io::Result<(PathBuf, Vec<u16>)> {
    if batch::is_batch_script(executable) {
        let script = batch::to_user_script_path(
            &batch::wide_units(executable.as_os_str()),
            batch::win32_normalize,
        );
        let args = batch::wide_args(args);
        Ok((
            batch::command_prompt()?,
            batch::command_line(&script, &args)?,
        ))
    } else {
        Ok((
            executable.to_path_buf(),
            command_line(executable.as_os_str(), args)?,
        ))
    }
}

fn prepare_stdio(
    stdin: ProcessStdio,
    stdout: ProcessStdio,
    stderr: ProcessStdio,
) -> io::Result<ChildStdio> {
    let (stdin, parent_stdin) = prepare_input(stdin)?;
    let (stdout, parent_stdout) = prepare_output(stdout)?;
    let (stderr, parent_stderr) = prepare_output(stderr)?;
    Ok(ChildStdio {
        stdin,
        stdout,
        stderr,
        parent_stdin,
        parent_stdout,
        parent_stderr,
    })
}

/// The child's stdin handle and, for a pipe, the parent's write end. Mirrors
/// [`prepare_output`]: the child end is inheritable, the parent end is not.
fn prepare_input(stdio: ProcessStdio) -> io::Result<(OwnedHandle, Option<File>)> {
    match stdio {
        ProcessStdio::Null => Ok((open_null(GENERIC_READ)?, None)),
        ProcessStdio::Pipe => {
            let security = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: ptr::null_mut(),
                bInheritHandle: 1,
            };
            let mut read: HANDLE = ptr::null_mut();
            let mut write: HANDLE = ptr::null_mut();
            if unsafe { CreatePipe(&mut read, &mut write, &security, 0) } == 0 {
                return Err(last_error());
            }
            let read = OwnedHandle::new(read)?;
            let write = OwnedHandle::new(write)?;
            if unsafe { SetHandleInformation(write.raw(), HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(last_error());
            }
            Ok((read, Some(write.into_file())))
        }
        ProcessStdio::File(file) => {
            let source = file.as_raw_handle() as HANDLE;
            let inherited = duplicate_handle(source, true)?;
            Ok((inherited, None))
        }
    }
}

fn prepare_output(stdio: ProcessStdio) -> io::Result<(OwnedHandle, Option<File>)> {
    match stdio {
        ProcessStdio::Null => Ok((open_null(GENERIC_WRITE)?, None)),
        ProcessStdio::Pipe => {
            let security = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: ptr::null_mut(),
                bInheritHandle: 1,
            };
            let mut read: HANDLE = ptr::null_mut();
            let mut write: HANDLE = ptr::null_mut();
            if unsafe { CreatePipe(&mut read, &mut write, &security, 0) } == 0 {
                return Err(last_error());
            }
            let read = OwnedHandle::new(read)?;
            let write = OwnedHandle::new(write)?;
            if unsafe { SetHandleInformation(read.raw(), HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(last_error());
            }
            Ok((write, Some(read.into_file())))
        }
        ProcessStdio::File(file) => {
            let source = file.as_raw_handle() as HANDLE;
            let inherited = duplicate_handle(source, true)?;
            Ok((inherited, None))
        }
    }
}

fn open_null(access: u32) -> io::Result<OwnedHandle> {
    let name: Vec<u16> = OsStr::new("NUL").encode_wide().chain(Some(0)).collect();
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 1,
    };
    OwnedHandle::new(unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &security,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    })
}

fn duplicate_handle(source: HANDLE, inheritable: bool) -> io::Result<OwnedHandle> {
    let process = unsafe { GetCurrentProcess() };
    let mut duplicate: HANDLE = ptr::null_mut();
    if unsafe {
        DuplicateHandle(
            process,
            source,
            process,
            &mut duplicate,
            0,
            i32::from(inheritable),
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return Err(last_error());
    }
    OwnedHandle::new(duplicate)
}

fn wide_nul(value: &OsStr, label: &str) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} contains NUL"),
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn command_line(executable: &OsStr, args: &[OsString]) -> io::Result<Vec<u16>> {
    let mut line = Vec::new();
    append_quoted_arg(&mut line, executable, "executable")?;
    for arg in args {
        line.push(b' ' as u16);
        append_quoted_arg(&mut line, arg, "argument")?;
    }
    line.push(0);
    Ok(line)
}

fn append_quoted_arg(out: &mut Vec<u16>, arg: &OsStr, label: &str) -> io::Result<()> {
    let wide: Vec<u16> = arg.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} contains NUL"),
        ));
    }
    let quote = wide.is_empty()
        || wide
            .iter()
            .any(|unit| matches!(*unit, 0x20 | 0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x22));
    if !quote {
        out.extend(wide);
        return Ok(());
    }
    out.push(b'"' as u16);
    let mut backslashes = 0usize;
    for unit in wide {
        if unit == b'\\' as u16 {
            backslashes += 1;
            continue;
        }
        if unit == b'"' as u16 {
            out.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2 + 1));
            out.push(unit);
        } else {
            out.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
            out.push(unit);
        }
        backslashes = 0;
    }
    out.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2));
    out.push(b'"' as u16);
    Ok(())
}

#[derive(Clone, Debug, Eq)]
struct EnvKey {
    utf16: Vec<u16>,
}

impl From<OsString> for EnvKey {
    fn from(value: OsString) -> Self {
        Self {
            utf16: value.encode_wide().collect(),
        }
    }
}

impl From<&OsStr> for EnvKey {
    fn from(value: &OsStr) -> Self {
        Self::from(value.to_os_string())
    }
}

impl Ord for EnvKey {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        let result = unsafe {
            CompareStringOrdinal(
                self.utf16.as_ptr(),
                self.utf16.len() as i32,
                other.utf16.as_ptr(),
                other.utf16.len() as i32,
                1,
            )
        };
        match result {
            CSTR_LESS_THAN => CmpOrdering::Less,
            CSTR_EQUAL => CmpOrdering::Equal,
            CSTR_GREATER_THAN => CmpOrdering::Greater,
            _ => panic!(
                "comparing Windows environment keys failed: {}",
                last_error()
            ),
        }
    }
}

impl PartialOrd for EnvKey {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for EnvKey {
    fn eq(&self, other: &Self) -> bool {
        self.utf16.len() == other.utf16.len() && self.cmp(other) == CmpOrdering::Equal
    }
}

/// `_NO_DEBUG_HEAP` keeps ntdll from turning on the debug heap for processes
/// created under `DEBUG_PROCESS` (Microsoft's own debugger and Visual Studio
/// set it since VS 2015); an explicitly configured value wins.
const NO_DEBUG_HEAP: &str = "_NO_DEBUG_HEAP";

fn environment_block(
    env_add: Vec<(OsString, OsString)>,
    env_remove: Vec<OsString>,
    batch_script: bool,
    debug_descendants: bool,
) -> io::Result<Vec<u16>> {
    let mut environment: BTreeMap<EnvKey, OsString> = BTreeMap::new();
    for (name, value) in std::env::vars_os() {
        environment.insert(EnvKey::from(name), value);
    }
    for (name, value) in env_add {
        environment.insert(EnvKey::from(name), value);
    }
    for name in env_remove {
        environment.remove(&EnvKey::from(name));
    }
    if debug_descendants {
        let key = EnvKey::from(OsString::from(NO_DEBUG_HEAP));
        if !environment.contains_key(&key) {
            environment.insert(key, OsString::from("1"));
        }
    }
    if batch_script {
        // A batch script launched by cmd.exe would otherwise resolve the bare
        // commands it runs against the child's cwd before PATH. MCP's child
        // cwd is the opened project, so an untrusted repository could shadow
        // the interpreter that a trusted `npx.cmd` invokes. This is applied
        // last so a configured env entry cannot turn the lookup back on.
        environment.insert(
            EnvKey::from(OsString::from("NoDefaultCurrentDirectoryInExePath")),
            OsString::from("1"),
        );
    }
    let mut block = Vec::new();
    for (name, value) in environment {
        let name = name.utf16;
        let value: Vec<u16> = value.encode_wide().collect();
        let invalid_equals = name
            .iter()
            .enumerate()
            .any(|(index, unit)| *unit == b'=' as u16 && index != 0);
        if name.contains(&0) || value.contains(&0) || invalid_equals {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "environment contains an invalid name or NUL",
            ));
        }
        block.extend(name);
        block.push(b'=' as u16);
        block.extend(value);
        block.push(0);
    }
    block.push(0);
    if block.len() == 1 {
        block.push(0);
    }
    Ok(block)
}

impl Child {
    #[cfg(test)]
    pub(super) fn waiter_id(&self) -> Option<tokio::task::Id> {
        self.waiter.as_ref().map(tokio::task::JoinHandle::id)
    }

    pub(super) fn take_stdin(&mut self) -> Option<ProcessWriter> {
        self.stdin.take()
    }

    pub(super) fn take_stdout(&mut self) -> Option<ProcessPipe> {
        self.stdout.take()
    }

    pub(super) fn take_stderr(&mut self) -> Option<ProcessPipe> {
        self.stderr.take()
    }

    pub(super) fn killer(&self) -> Killer {
        self.killer.clone()
    }

    pub(super) async fn wait(&mut self) -> io::Result<ProcessExit> {
        if let Some(exit) = self.exit {
            return Ok(exit);
        }
        if self.waiter.is_none() {
            let wait_handle = self.process.duplicate(false)?;
            self.waiter = Some(tokio::task::spawn_blocking(move || {
                wait_process(&wait_handle)
            }));
        }
        let result = self.waiter.as_mut().expect("waiter was initialized").await;
        self.waiter = None;
        result.map_err(|error| io::Error::other(format!("process waiter failed: {error}")))??;
        let mut code = 0u32;
        if unsafe { GetExitCodeProcess(self.process.raw(), &mut code) } == 0 {
            return Err(last_error());
        }
        let exit = ProcessExit {
            code: Some(code as i32),
            success: code == 0,
        };
        self.exit = Some(exit);
        Ok(exit)
    }

    pub(super) async fn cleanup_after_exit(&mut self, timeout: Duration) -> io::Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut first_error = self.killer.terminate().err();
        if let Err(error) = wait_tree_empty(&self.killer, deadline).await
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        if let Err(error) = self.finish_debugger(deadline).await
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub(super) async fn terminate_and_wait(
        &mut self,
        timeout: Duration,
    ) -> io::Result<ProcessExit> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut first_error = self.killer.terminate().err();
        let exit = match tokio::time::timeout_at(deadline, self.wait()).await {
            Ok(Ok(exit)) => Some(exit),
            Ok(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                None
            }
            Err(_) => {
                if first_error.is_none() {
                    first_error = Some(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out reaping process root",
                    ));
                }
                None
            }
        };
        if let Err(error) = wait_tree_empty(&self.killer, deadline).await
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        if let Err(error) = self.finish_debugger(deadline).await
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        match (first_error, exit) {
            (Some(error), _) => Err(error),
            (None, Some(exit)) => Ok(exit),
            (None, None) => Err(io::Error::other(
                "process root did not produce an exit status",
            )),
        }
    }

    async fn finish_debugger(&mut self, deadline: tokio::time::Instant) -> io::Result<()> {
        match self.debugger.as_mut() {
            Some(debugger) => debugger.finish(deadline).await,
            None => Ok(()),
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.killer.terminate();
    }
}

impl Killer {
    pub(super) fn terminate(&self) -> io::Result<()> {
        self.jobs.terminate()
    }

    pub(super) fn is_alive(&self) -> io::Result<bool> {
        Ok(job_is_alive(&self.jobs.root)? || job_is_alive(&self.jobs.descendants)?)
    }
}

fn job_is_alive(job: &Job) -> io::Result<bool> {
    let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        QueryInformationJobObject(
            job.handle.raw(),
            JobObjectBasicAccountingInformation,
            (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok(accounting.ActiveProcesses != 0)
}

fn wait_process(handle: &OwnedHandle) -> io::Result<()> {
    match unsafe { WaitForSingleObject(handle.raw(), INFINITE) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_FAILED => Err(last_error()),
        other => Err(io::Error::other(format!(
            "unexpected process wait result {other}"
        ))),
    }
}

async fn wait_tree_empty(killer: &Killer, deadline: tokio::time::Instant) -> io::Result<()> {
    if !super::wait_until_clear(deadline, || killer.is_alive()).await? {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Windows Job Object did not become empty",
        ));
    }
    Ok(())
}

fn last_error() -> io::Error {
    io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(value: &str) -> String {
        let mut encoded = Vec::new();
        append_quoted_arg(&mut encoded, OsStr::new(value), "test").unwrap();
        String::from_utf16(&encoded).unwrap()
    }

    #[test]
    fn windows_argv_quoting_handles_spaces_quotes_and_trailing_slashes() {
        assert_eq!(quote("plain"), "plain");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("a\\\"b"), "\"a\\\\\\\"b\"");
        assert_eq!(quote("a b\\"), "\"a b\\\\\"");
    }

    #[test]
    fn initial_breakpoint_is_consumed_once_per_process() {
        let mut pending = HashSet::from([7, 9]);
        assert_eq!(
            exception_continue_status(&mut pending, 7, 1, 1),
            DBG_EXCEPTION_NOT_HANDLED
        );
        assert!(pending.contains(&7));
        assert_eq!(
            exception_continue_status(&mut pending, 7, EXCEPTION_BREAKPOINT, 0),
            DBG_EXCEPTION_NOT_HANDLED
        );
        assert!(pending.contains(&7));
        assert_eq!(
            exception_continue_status(&mut pending, 7, EXCEPTION_BREAKPOINT, 1),
            DBG_CONTINUE
        );
        assert!(!pending.contains(&7));
        assert_eq!(
            exception_continue_status(&mut pending, 7, EXCEPTION_BREAKPOINT, 1),
            DBG_EXCEPTION_NOT_HANDLED
        );
        assert_eq!(
            exception_continue_status(&mut pending, 9, EXCEPTION_BREAKPOINT, 1),
            DBG_CONTINUE
        );
    }

    #[test]
    fn cancellation_never_continues_an_exception() {
        let mut pending = HashSet::from([3]);
        assert_eq!(
            debugger_continue_status(
                true,
                &mut pending,
                EXCEPTION_DEBUG_EVENT,
                3,
                Some((EXCEPTION_BREAKPOINT, 1))
            ),
            DBG_EXCEPTION_NOT_HANDLED
        );
        assert!(pending.contains(&3));
        assert_eq!(
            debugger_continue_status(true, &mut pending, CREATE_PROCESS_DEBUG_EVENT, 3, None),
            DBG_CONTINUE
        );
    }

    #[test]
    fn job_admission_and_termination_are_linearized_in_both_orders() {
        let cwd = std::env::current_dir().unwrap();

        let jobs = create_job_set().unwrap();
        let (process, _thread) = create_suspended_test_process(&cwd).unwrap();
        let process_id =
            unsafe { windows_sys::Win32::System::Threading::GetProcessId(process.raw()) };
        assert_ne!(process_id, 0);
        assert!(jobs.admit_descendant(process_id).unwrap());
        jobs.terminate().unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(process.raw(), 2_000) },
            WAIT_OBJECT_0
        );
        assert!(!job_is_alive(&jobs.descendants).unwrap());

        let jobs = create_job_set().unwrap();
        let (process, _thread) = create_suspended_test_process(&cwd).unwrap();
        let process_id =
            unsafe { windows_sys::Win32::System::Threading::GetProcessId(process.raw()) };
        assert_ne!(process_id, 0);
        jobs.terminate().unwrap();
        assert!(!jobs.admit_descendant(process_id).unwrap());
        assert_eq!(
            unsafe { WaitForSingleObject(process.raw(), 2_000) },
            WAIT_OBJECT_0
        );
    }

    #[tokio::test]
    async fn debugger_finish_never_joins_past_its_deadline() {
        let (release_tx, release_rx) = mpsc::channel();
        let mut debugger = Debugger {
            thread: Some(std::thread::spawn(move || {
                release_rx.recv().unwrap();
            })),
            failure: Arc::new(Mutex::new(None)),
        };
        let started = tokio::time::Instant::now();
        let error = debugger
            .finish(started + Duration::from_millis(20))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(
            debugger.thread.is_some(),
            "timed-out finish must retain the join handle"
        );
        release_tx.send(()).unwrap();
        debugger
            .finish(tokio::time::Instant::now() + Duration::from_secs(1))
            .await
            .unwrap();
        assert!(debugger.thread.is_none());
    }

    #[test]
    fn relative_executable_is_rejected_before_process_creation() {
        let spec = ProcessSpec::new("cmd.exe", std::env::current_dir().unwrap());
        let error = spawn(spec).err().expect("relative executable must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("absolute"));
    }

    #[test]
    fn cancellation_after_creation_gate_does_not_wait_for_debug_events() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let executable =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
                .join("System32")
                .join("cmd.exe");
        let mut spec = ProcessSpec::new(executable, std::env::current_dir().unwrap());
        for arg in ["/D", "/S", "/C", "exit 0"] {
            spec.arg(arg);
        }
        spec.require_windows_descendant_debugging();
        // First check (after the creation gate) passes; the second (before
        // resume) cancels while the process is still suspended under
        // DEBUG_PROCESS, where a waiting termination would deadlock.
        spec.cancel_if(move || counter.fetch_add(1, Ordering::SeqCst) >= 1);
        let error = spawn(spec).err().expect("cancelled creation must fail");
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(calls.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn environment_keys_use_windows_case_folding_without_lossy_conversion() {
        use std::os::windows::ffi::OsStringExt as _;

        let mixed = EnvKey::from(OsString::from("AnThRoPiC_ApI_KeY"));
        let lower = EnvKey::from(OsString::from("anthropic_api_key"));
        assert_eq!(mixed, lower);

        let surrogate = EnvKey::from(OsString::from_wide(&[0xd800]));
        let replacement = EnvKey::from(OsString::from_wide(&[0xfffd]));
        assert_ne!(surrogate, replacement);
    }

    #[test]
    fn batch_children_disable_the_cwd_command_search() {
        use std::os::windows::ffi::OsStringExt as _;

        const NAME: &str = "NoDefaultCurrentDirectoryInExePath";

        fn entries(block: Vec<u16>) -> Vec<(String, String)> {
            let mut entries = Vec::new();
            let mut current = Vec::new();
            for unit in block {
                if unit != 0 {
                    current.push(unit);
                    continue;
                }
                if current.is_empty() {
                    break;
                }
                let entry = OsString::from_wide(&current).to_string_lossy().into_owned();
                let (name, value) = entry.split_once('=').unwrap();
                entries.push((name.to_owned(), value.to_owned()));
                current.clear();
            }
            entries
        }

        let plain = entries(
            environment_block(
                Vec::new(),
                vec![OsString::from(NAME)],
                /*batch_script*/ false,
                /*debug_descendants*/ false,
            )
            .unwrap(),
        );
        assert!(
            plain
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case(NAME))
        );

        let batch = entries(
            environment_block(
                vec![(OsString::from(NAME), OsString::from("0"))],
                vec![OsString::from(NAME)],
                /*batch_script*/ true,
                /*debug_descendants*/ false,
            )
            .unwrap(),
        );
        assert_eq!(
            batch
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(NAME))
                .map(|(_, value)| value.as_str()),
            Some("1")
        );
    }

    #[test]
    fn debug_descendants_disable_the_debug_heap_unless_configured() {
        use std::os::windows::ffi::OsStringExt as _;

        fn entries(block: Vec<u16>) -> Vec<(String, String)> {
            let mut entries = Vec::new();
            let mut current = Vec::new();
            for unit in block {
                if unit != 0 {
                    current.push(unit);
                    continue;
                }
                if current.is_empty() {
                    break;
                }
                let entry = OsString::from_wide(&current).to_string_lossy().into_owned();
                let (name, value) = entry.split_once('=').unwrap();
                entries.push((name.to_owned(), value.to_owned()));
                current.clear();
            }
            entries
        }

        let debug = entries(
            environment_block(
                Vec::new(),
                vec![OsString::from(NO_DEBUG_HEAP)],
                /*batch_script*/ false,
                /*debug_descendants*/ true,
            )
            .unwrap(),
        );
        assert_eq!(
            debug
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(NO_DEBUG_HEAP))
                .map(|(_, value)| value.as_str()),
            Some("1")
        );
        let explicit = entries(
            environment_block(
                vec![(OsString::from(NO_DEBUG_HEAP), OsString::from("0"))],
                Vec::new(),
                /*batch_script*/ false,
                /*debug_descendants*/ true,
            )
            .unwrap(),
        );
        assert_eq!(
            explicit
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(NO_DEBUG_HEAP))
                .map(|(_, value)| value.as_str()),
            Some("0")
        );
        let plain = entries(
            environment_block(
                Vec::new(),
                vec![OsString::from(NO_DEBUG_HEAP)],
                /*batch_script*/ false,
                /*debug_descendants*/ false,
            )
            .unwrap(),
        );
        assert!(
            plain
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case(NO_DEBUG_HEAP))
        );
    }
}
