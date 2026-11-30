//! `F_MAKECOMPRESSED` (80) and `F_TRANSFEREXTENTS` (110) mutate a file through a
//! read-only descriptor, so neither `file-write*` nor `file-ioctl` sees them.
//! The probe has to make the syscalls inside the sandbox, which the test harness
//! process is not: the parent re-executes this test binary as an ignored child
//! under the real profile (plan 290).

use std::ffi::OsString;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::macos::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

use super::SandboxPolicy;
use super::seatbelt_command;

const F_MAKECOMPRESSED: libc::c_int = 80;
const FIXTURE_ENV: &str = "KLOOP_FCNTL_FIXTURE";
const EXPECTATION_ENV: &str = "KLOOP_FCNTL_EXPECTATION";
const CANARY: &str = "workspace/.git/hooks/canary";
const DONOR: &str = "workspace/donor";
// The compression target and the extent receiver sit under `.git/hooks`, which
// `file-write*` denies even in the workspace-write policy: that is the
// protection the fcntl must not lift.
const RECEIVER: &str = "workspace/.git/hooks/receiver";
const FILES: [&str; 3] = [CANARY, DONOR, RECEIVER];

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    bytes: Vec<u8>,
    blocks: u64,
    flags: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

fn snapshots(directory: &Path) -> Vec<Snapshot> {
    FILES
        .iter()
        .map(|name| {
            let path = directory.join(name);
            let metadata = fs::metadata(&path).expect("fixture metadata");
            Snapshot {
                bytes: fs::read(path).expect("fixture contents"),
                blocks: metadata.st_blocks(),
                flags: metadata.st_flags(),
                modified: (metadata.st_mtime(), metadata.st_mtime_nsec()),
                changed: (metadata.st_ctime(), metadata.st_ctime_nsec()),
            }
        })
        .collect()
}

/// A fixture whose write targets are all behind `file-write*` denies.
struct Fixture {
    directory: tempfile::TempDir,
    // Retain the descriptor until the sandboxed runs finish: closing the last
    // one can discard the donor's preallocation.
    _donor: File,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("fixture directory");
        let hooks = directory.path().join("workspace/.git/hooks");
        fs::create_dir_all(&hooks).expect("workspace directory");
        fs::write(directory.path().join(CANARY), b"behind a write deny\n").expect("canary");
        fs::write(directory.path().join(RECEIVER), []).expect("extent receiver");
        let donor = File::create(directory.path().join(DONOR)).expect("extent donor");
        preallocate(&donor);
        Self {
            directory,
            _donor: donor,
        }
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn workspace(&self) -> PathBuf {
        self.directory.path().join("workspace")
    }
}

fn preallocate(file: &File) {
    let mut allocation = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: 65536,
        fst_bytesalloc: 0,
    };
    // SAFETY: the variadic argument points to a live fstore_t for F_PREALLOCATE.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &raw mut allocation) };
    assert_eq!(
        result,
        0,
        "preallocate donor: {}",
        io::Error::last_os_error()
    );
}

/// `F_MAKECOMPRESSED` refuses a stale generation count, so the probe asks the
/// file for its current one before compressing.
fn generation_count(fd: libc::c_int) -> u32 {
    let mut attributes = libc::attrlist {
        bitmapcount: 5,
        reserved: 0,
        commonattr: libc::ATTR_CMN_GEN_COUNT,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut generation = [0_u32; 2];
    let size = std::mem::size_of_val(&generation);
    // SAFETY: both buffers have the layout and size requested by fgetattrlist.
    let result = unsafe {
        libc::fgetattrlist(
            fd,
            (&raw mut attributes).cast(),
            generation.as_mut_ptr().cast(),
            size,
            libc::FSOPT_ATTR_CMN_EXTENDED,
        )
    };
    assert_eq!(
        result,
        0,
        "generation query: {}",
        io::Error::last_os_error()
    );
    assert_eq!(generation[0] as usize, size);
    generation[1]
}

/// Arguments for this test binary's ignored child. The program itself goes to
/// [`seatbelt_command`] / `Command::new` separately and must not be repeated.
fn child_args() -> Vec<OsString> {
    let module = module_path!().split_once("::").expect("test module path").1;
    vec![
        "--exact".into(),
        format!("{module}::fcntl_child").into(),
        "--ignored".into(),
        "--nocapture".into(),
    ]
}

fn run_unrestricted(fixture: &Fixture, expectation: &str) -> Output {
    Command::new(std::env::current_exe().expect("test executable"))
        .args(child_args())
        .current_dir(fixture.workspace())
        .env(FIXTURE_ENV, fixture.path())
        .env(EXPECTATION_ENV, expectation)
        .output()
        .expect("run the probe")
}

fn run_sandboxed(policy: &SandboxPolicy, fixture: &Fixture, expectation: &str) -> Output {
    let (program, args) = seatbelt_command(
        policy,
        Some("kloop-deny-plan290"),
        std::env::current_exe()
            .expect("test executable")
            .as_os_str(),
        &child_args(),
    );
    Command::new(program)
        .args(args)
        .current_dir(fixture.workspace())
        .env(FIXTURE_ENV, fixture.path())
        .env(EXPECTATION_ENV, expectation)
        .output()
        .expect("run the probe inside the sandbox")
}

#[test]
fn restricted_profiles_deny_mutating_fcntls_through_read_only_descriptors() {
    if crate::sandbox::skip_nested_seatbelt_test() {
        return;
    }

    // Positive controls before the profile runs: the child must not be refused
    // with EPERM without a profile, or the sandboxed assertions below would also
    // pass with the rule removed. They live in this test rather than a separate
    // one so re-running just this regression still checks the attribution. The
    // child inherits this test's sandbox, and a kloop that ships the rule denies
    // the commands even to a child launched without `sandbox-exec`, hence the
    // gate above.
    for (expectation, marker) in [
        ("allow", "fcntl positive control completed"),
        ("readonly-allow", "read-only positive control completed"),
    ] {
        let control = Fixture::new();
        let output = run_unrestricted(&control, expectation);
        assert!(output.status.success(), "{expectation}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(marker), "{expectation}: {stdout}");
        if stdout.contains("F_TRANSFEREXTENTS unsupported") {
            eprintln!("{expectation}: F_TRANSFEREXTENTS unsupported on this filesystem");
        }
    }

    let fixture = Fixture::new();
    let before = snapshots(fixture.path());
    assert!(
        before[1].blocks > 0,
        "the donor needs allocated extents beyond EOF"
    );
    let read_only = SandboxPolicy {
        credential_home: None,
        writable_roots: Vec::new(),
        denied_read_paths: Vec::new(),
        allowed_read_paths: Vec::new(),
        denied_write_paths: Vec::new(),
        allow_network: false,
        auto_allow: false,
    };
    for (expectation, policy) in [
        ("read-only", read_only),
        (
            "workspace",
            SandboxPolicy::workspace(&fixture.workspace(), &[], false),
        ),
    ] {
        let output = run_sandboxed(&policy, &fixture, expectation);
        assert!(output.status.success(), "{expectation}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("fcntl probes completed"),
            "{expectation}: {stdout}"
        );
    }
    assert_eq!(
        snapshots(fixture.path()),
        before,
        "a restricted policy must preserve every fixture file"
    );
}

fn open_all(directory: &Path, writable: bool) -> Vec<File> {
    FILES
        .iter()
        .map(|name| {
            OpenOptions::new()
                .read(true)
                .write(writable)
                .open(directory.join(name))
                .expect("fixture descriptor")
        })
        .collect()
}

/// Unrestricted control: both mutations must be permitted.
fn allow_probes(directory: &Path) {
    let files = open_all(directory, /*writable*/ true);
    let generation = generation_count(files[0].as_raw_fd());
    // SAFETY: both selectors take numeric arguments and every descriptor is live.
    let result = unsafe { libc::fcntl(files[0].as_raw_fd(), F_MAKECOMPRESSED, generation) };
    assert_eq!(
        result,
        0,
        "positive control fcntl {F_MAKECOMPRESSED}: {}",
        io::Error::last_os_error()
    );
    let result = unsafe {
        libc::fcntl(
            files[1].as_raw_fd(),
            libc::F_TRANSFEREXTENTS,
            files[2].as_raw_fd() as u32,
        )
    };
    let error = io::Error::last_os_error().raw_os_error();
    if result == -1 && matches!(error, Some(libc::EINVAL) | Some(libc::ENOTSUP)) {
        println!("F_TRANSFEREXTENTS unsupported on this filesystem");
    } else {
        assert_eq!(
            result,
            0,
            "positive control fcntl {}: {error:?}",
            libc::F_TRANSFEREXTENTS
        );
    }
    println!("fcntl positive control completed");
}

/// The exact descriptor mode the sandboxed probes use. Outside a profile this
/// must not be refused with EPERM, or the sandboxed assertion would also pass
/// with the rule removed. Any other outcome (success, or a command-level error
/// such as EBADF, EINVAL or ENOTSUP) still separates the cases: XNU resolves the
/// descriptor first, but the MAC check runs before the command-specific
/// handling, and these descriptors are valid, so an EPERM cannot come from the
/// descriptor and is distinguishable from a command-level error.
fn readonly_control_probes(directory: &Path) {
    let files = open_all(directory, /*writable*/ false);
    let generation = generation_count(files[0].as_raw_fd());
    for (descriptor, selector, argument) in [
        (files[0].as_raw_fd(), F_MAKECOMPRESSED, generation),
        (
            files[1].as_raw_fd(),
            libc::F_TRANSFEREXTENTS,
            files[2].as_raw_fd() as u32,
        ),
    ] {
        // SAFETY: both selectors take numeric arguments and every descriptor is live.
        let result = unsafe { libc::fcntl(descriptor, selector, argument) };
        if result != -1 {
            continue;
        }
        // Only read errno after a failure: a successful fcntl does not clear it.
        assert_ne!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM),
            "fcntl {selector} over a read-only descriptor must not fail with EPERM outside the sandbox"
        );
    }
    println!("read-only positive control completed");
}

#[test]
#[ignore]
fn fcntl_child() {
    let Some(directory) = std::env::var_os(FIXTURE_ENV) else {
        return;
    };
    let directory = PathBuf::from(directory);
    let expectation = std::env::var(EXPECTATION_ENV).expect("expected fcntl result");
    match expectation.as_str() {
        "allow" => {
            allow_probes(&directory);
            return;
        }
        "readonly-allow" => {
            readonly_control_probes(&directory);
            return;
        }
        _ => {}
    }
    let files = open_all(&directory, /*writable*/ false);
    for file in &files {
        // SAFETY: F_GETFD and F_GETFL need only a live descriptor.
        assert!(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) } >= 0);
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE,
            libc::O_RDONLY,
            "the probes must go through read-only descriptors"
        );
    }
    assert_eq!(
        fs::read(directory.join(CANARY)).expect("ordinary read"),
        b"behind a write deny\n"
    );
    // Both mutation targets are protected before any fcntl runs: a plain
    // write-open fails, so the fcntl probes below cannot be passing because
    // the fixture happened to live in an allowed temp root.
    for name in [CANARY, RECEIVER] {
        assert_eq!(
            OpenOptions::new()
                .write(true)
                .open(directory.join(name))
                .expect_err("a write target must sit behind a write deny")
                .raw_os_error(),
            Some(libc::EPERM),
            "{name}"
        );
    }
    let ordinary = directory.join("workspace/ordinary");
    match expectation.as_str() {
        "read-only" => assert_eq!(
            fs::write(&ordinary, b"ok")
                .expect_err("read-only policy must refuse")
                .raw_os_error(),
            Some(libc::EPERM)
        ),
        "workspace" => fs::write(&ordinary, b"ok").expect("ordinary workspace write"),
        other => panic!("invalid fcntl expectation: {other}"),
    }
    let generation = generation_count(files[0].as_raw_fd());
    for (descriptor, selector, argument) in [
        (files[0].as_raw_fd(), F_MAKECOMPRESSED, generation),
        (
            files[1].as_raw_fd(),
            libc::F_TRANSFEREXTENTS,
            files[2].as_raw_fd() as u32,
        ),
    ] {
        // SAFETY: both selectors take numeric arguments and every descriptor is live.
        let result = unsafe { libc::fcntl(descriptor, selector, argument) };
        let error = io::Error::last_os_error().raw_os_error();
        assert_eq!(
            (result, error),
            (-1, Some(libc::EPERM)),
            "fcntl {selector} must be denied"
        );
    }
    println!("fcntl probes completed");
}
