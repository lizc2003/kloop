//! `F_MAKECOMPRESSED` (80) and `F_TRANSFEREXTENTS` (110) mutate a file through a
//! read-only descriptor, so neither `file-write*` nor `file-ioctl` sees them.
//! The probe has to make the syscalls inside the sandbox, which the test harness
//! process is not: the parent re-executes this test binary as an ignored child
//! under the real profile (plan 290).

use std::fs;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::macos::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use super::SandboxPolicy;
use super::seatbelt_command;

const F_MAKECOMPRESSED: libc::c_int = 80;
const FIXTURE_ENV: &str = "KLOOP_FCNTL_FIXTURE";
const EXPECTATION_ENV: &str = "KLOOP_FCNTL_EXPECTATION";
// The canary sits under `.git/hooks` so `file-write*` denies it even in the
// workspace-write policy: that is the protection the fcntl must not lift.
const FILES: [&str; 3] = ["workspace/.git/hooks/canary", "workspace/donor", "receiver"];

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

fn child_args() -> Vec<std::ffi::OsString> {
    let module = module_path!().split_once("::").expect("test module path").1;
    vec![
        std::env::current_exe()
            .expect("test executable")
            .into_os_string(),
        "--exact".into(),
        format!("{module}::fcntl_child").into(),
        "--ignored".into(),
        "--nocapture".into(),
    ]
}

#[test]
fn restricted_profiles_deny_mutating_fcntls_through_read_only_descriptors() {
    if crate::sandbox::skip_nested_seatbelt_test() {
        return;
    }
    let fixture = tempfile::tempdir().expect("fixture directory");
    let workspace = fixture.path().join("workspace");
    fs::create_dir_all(workspace.join(".git/hooks")).expect("workspace directory");
    fs::write(
        fixture.path().join(FILES[0]),
        b"outside the write allow-list\n",
    )
    .expect("compression canary");
    fs::write(fixture.path().join(FILES[2]), []).expect("extent receiver");
    // Retain the parent's descriptor until verification so closing the child
    // cannot discard the donor's preallocation.
    let donor = File::create(fixture.path().join(FILES[1])).expect("extent donor");
    preallocate(&donor);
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
            SandboxPolicy::workspace(&workspace, &[], false),
        ),
    ] {
        let (program, args) = seatbelt_command(
            &policy,
            None,
            std::env::current_exe()
                .expect("test executable")
                .as_os_str(),
            &child_args(),
        );
        let output = Command::new(program)
            .args(args)
            .current_dir(&workspace)
            .env(FIXTURE_ENV, fixture.path())
            .env(EXPECTATION_ENV, expectation)
            .output()
            .expect("run the probe inside the sandbox");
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
    drop(donor);
}

#[test]
#[ignore]
fn fcntl_child() {
    let Some(directory) = std::env::var_os(FIXTURE_ENV) else {
        return;
    };
    let directory = PathBuf::from(directory);
    let expectation = std::env::var(EXPECTATION_ENV).expect("expected fcntl result");
    let files: Vec<File> = FILES
        .iter()
        .map(|name| File::open(directory.join(name)).expect("fixture descriptor"))
        .collect();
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
        fs::read(directory.join(FILES[0])).expect("ordinary read"),
        b"outside the write allow-list\n"
    );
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
