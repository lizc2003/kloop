//! Path-based private storage for platforms that are neither unix nor windows.
//!
//! Without descriptor-relative opens the walk can only re-inspect each path for
//! symlinks. This file exports the `*_at` primitives; the walk and the public
//! wrappers live in the parent module. Locking is `File::lock`, which these
//! platforms report as unsupported when a lock is actually taken.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context as _;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;

use super::read_opened_private_file;
use super::validate_component;
use super::validate_private_file;

pub(super) type Dir = PathBuf;

pub(super) fn open_dir_path(path: &Path, label: &str) -> Result<Option<Dir>> {
    if !inspect_private_dir(path, label)? {
        return Ok(None);
    }
    Ok(Some(path.to_path_buf()))
}

pub(super) fn ensure_dir_path(path: &Path, label: &str) -> Result<Dir> {
    let parent = path
        .parent()
        .with_context(|| format!("directory for {label} has no parent"))?;
    if !inspect_private_dir(parent, label)? {
        bail!("cannot open parent directory for {label}");
    }
    ensure_private_dir(path, label)?;
    Ok(path.to_path_buf())
}

pub(super) fn open_dir_at(parent: &Dir, name: &OsStr, label: &str) -> Result<Option<Dir>> {
    validate_component(name, label)?;
    let path = parent.join(name);
    if !inspect_private_dir(&path, label)? {
        return Ok(None);
    }
    Ok(Some(path))
}

pub(super) fn ensure_dir_at(parent: &Dir, name: &OsStr, label: &str) -> Result<Dir> {
    validate_component(name, label)?;
    let path = parent.join(name);
    ensure_private_dir(&path, label)?;
    Ok(path)
}

/// Neither mode bits nor ACLs are reachable portably, so this platform makes no
/// promise about permissions — only the symlink refusals along the walk.
pub(super) fn validate_private_permissions(
    _metadata: &std::fs::Metadata,
    _label: &str,
) -> Result<()> {
    Ok(())
}

fn inspect_private_dir(path: &Path, label: &str) -> Result<bool> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => bail!("cannot inspect directory for {label}"),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("directory for {label} must be a regular directory, not a symlink");
    }
    Ok(true)
}

fn sync_private_directory(path: &Path, label: &str) -> Result<()> {
    std::fs::File::open(path)
        .with_context(|| format!("cannot open parent directory for {label}"))?
        .sync_all()
        .with_context(|| format!("cannot sync parent directory for {label}"))
}

fn replace_private_path(temp: &Path, path: &Path, label: &str) -> Result<()> {
    std::fs::rename(temp, path).with_context(|| format!("cannot replace {label}"))
}

fn ensure_private_dir(path: &Path, label: &str) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("directory for {label} has no parent"))?;
    if inspect_private_dir(path, label)? {
        return sync_private_directory(parent, label);
    }
    std::fs::create_dir(path).with_context(|| format!("cannot create directory for {label}"))?;
    sync_private_directory(parent, label)
}

fn require_private_dir(path: &Path, label: &str) -> Result<()> {
    if inspect_private_dir(path, label)? {
        Ok(())
    } else {
        bail!("cannot open directory for {label}")
    }
}

fn open_existing_path(path: &Path, label: &str) -> Result<Option<std::fs::File>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("{label} must be a regular file, not a symlink");
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("cannot inspect {label}"),
    }
    match std::fs::File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => bail!("cannot open {label}: {error}"),
    }
}

pub(super) fn read_string_at(dir: &Dir, name: &OsStr, label: &str) -> Result<Option<String>> {
    if !inspect_private_dir(dir, label)? {
        return Ok(None);
    }
    let Some(file) = open_existing_path(&dir.join(name), label)? else {
        return Ok(None);
    };
    read_opened_private_file(file, label).map(Some)
}

pub(super) fn write_atomic_at(dir: &Dir, name: &OsStr, label: &str, bytes: &[u8]) -> Result<()> {
    require_private_dir(dir, label)?;
    validate_component(name, label)?;
    let path = dir.join(name);
    // The existing entry is only validated; the replacement is the temp file's
    // rename, so its contents are never read on this path.
    if let Some(existing) = open_existing_path(&path, label)? {
        validate_private_file(&existing, label)?;
    }
    let stem = name.to_string_lossy();
    for suffix in 0..100_u8 {
        let temp = dir.join(format!(".{stem}.tmp-{}-{suffix}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        match options.open(&temp) {
            Ok(mut file) => {
                let result = (|| -> Result<()> {
                    file.write_all(bytes)
                        .with_context(|| format!("cannot write temporary {label}"))?;
                    file.sync_all()
                        .with_context(|| format!("cannot sync temporary {label}"))?;
                    replace_private_path(&temp, &path, label)?;
                    sync_private_directory(dir, label)?;
                    Ok(())
                })();
                if result.is_err() {
                    let _ = std::fs::remove_file(&temp);
                }
                return result;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => bail!("cannot create temporary {label}"),
        }
    }
    bail!("cannot create temporary {label}")
}

pub(super) fn open_lock_file_at(dir: &Dir, name: &OsStr, label: &str) -> Result<std::fs::File> {
    require_private_dir(dir, label)?;
    validate_component(name, label)?;
    let path = dir.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("{label} must be a regular file, not a symlink");
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => bail!("cannot inspect {label}"),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    let file = options
        .open(path)
        .map_err(|_| anyhow!("cannot open {label}"))?;
    validate_private_file(&file, label)?;
    Ok(file)
}

pub(super) fn inspect_private_file(
    _root: &Path,
    _components: &[&OsStr],
    _name: &OsStr,
) -> super::Inspection {
    super::Inspection::default()
}
