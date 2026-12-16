//! Where session transcripts and offloaded tool output live on disk.
//!
//! Sessions are global and partitioned by [`ProjectId`] rather than stored
//! below the working directory: one repository has one history no matter which
//! subdirectory or linked worktree started it, and every project on the machine
//! can be enumerated from a single root. The cwd-relative layout it replaces
//! made "show me all my sessions" unanswerable — a session was only findable
//! from the exact directory that created it.
//!
//! The partition directory is shared with the durable project permission store
//! (`permissions.json`), so both are created with owner-only permissions; the
//! policy store rejects a partition any group or other can reach.

use std::io;
use std::path::Path;
use std::path::PathBuf;

use crate::project::ProjectId;
use crate::project::WorkspaceIdentity;

const PROJECTS: &str = "projects";
/// Layout version of one project's private state directory, shared with the
/// permission policy store.
const LAYOUT_VERSION: &str = "v1";
const SESSIONS: &str = "sessions";
const OFFLOAD: &str = "offload";
const MEMORY: &str = "memory";
/// The partition's label file. The CLI's project store writes it too — adding
/// the record of a trust grant — so its shape lives here, in
/// [`project_label_bytes`], rather than being spelled twice.
pub const PROJECT_LABEL: &str = "project.json";
pub const PROJECT_LABEL_LOCK: &str = "project.lock";

/// One project's session storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDirs {
    /// Rollout transcripts, `{session-id}.jsonl`.
    pub sessions: PathBuf,
    /// Oversized tool results (`off-*.txt`) and background shell output
    /// (`bg-*.out`).
    pub offload: PathBuf,
}

/// A project partition discovered on disk, for cross-project listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectBucket {
    pub project_id: String,
    /// The path this partition was named after, recovered from `project.json`.
    /// `None` when the file is missing or unreadable — the sessions are still
    /// listable, just unlabelled.
    pub anchor: Option<PathBuf>,
    pub dirs: SessionDirs,
}

/// Root of the session store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionStore {
    /// `~/.kloop`, partitioned by project.
    Global(PathBuf),
    /// `<cwd>/.kloop`, unpartitioned. `--mock` only: the scripted demo resolves
    /// neither HOME nor Git, and must never write into a real project's bucket.
    Hermetic(PathBuf),
}

/// A symlink where kloop's private state expects a real directory. On Unix the
/// wording and path rendering match the CLI project store's, so the user reads
/// the same fix whichever store meets the link first; Windows gets the native
/// path and has no project-store fix list to match.
pub(crate) fn linked_private_dir(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, linked_private_dir_fix(path))
}

/// The fix a user sees for a symlinked private directory. Shared with the CLI
/// project store so whichever store meets the link first says the same thing.
pub fn linked_private_dir_fix(path: &Path) -> String {
    format!(
        "replace the symlink {} with a real directory (kloop does not follow links in its private state)",
        crate::paths::shell_path(path)
    )
}

fn ensure_hermetic(root: &Path) -> io::Result<SessionDirs> {
    let dirs = dirs_under(root);
    create_private_dir_all(root)?;
    create_private_dir_all(&dirs.sessions)?;
    create_private_dir_all(&dirs.offload)?;
    Ok(dirs)
}

impl SessionStore {
    /// `root` is the private state directory itself (`~/.kloop`), the same one
    /// that holds `config.toml` and the project permission store.
    pub fn global(root: PathBuf) -> Self {
        Self::Global(root)
    }

    pub fn hermetic(cwd: &Path) -> Self {
        Self::Hermetic(cwd.join(".kloop"))
    }

    pub fn root(&self) -> &Path {
        match self {
            Self::Global(root) | Self::Hermetic(root) => root,
        }
    }

    /// Resolve this working directory's partition without touching the disk.
    /// Resolves an identity of its own; callers that already have one use
    /// [`Self::dirs_with`]. The probe happens only for the global store: a
    /// hermetic store must not start Git at all.
    pub fn dirs(&self, cwd: &Path) -> SessionDirs {
        match self {
            Self::Hermetic(root) => dirs_under(root),
            Self::Global(_) => self.dirs_with(&WorkspaceIdentity::resolve(cwd)),
        }
    }

    /// [`Self::dirs`] for a caller that already resolved the cwd's identity.
    /// The hermetic store never probes Git, so it ignores the identity.
    pub fn dirs_with(&self, identity: &WorkspaceIdentity) -> SessionDirs {
        match self {
            Self::Hermetic(root) => dirs_under(root),
            Self::Global(root) => dirs_under(&partition_dir(root, &identity.session_partition())),
        }
    }

    /// The project's memory directory, the sibling of `sessions` and `offload`.
    /// Created on first write, not here: a project that never saves a memory
    /// gets no directory.
    pub fn memory_dir_with(&self, identity: &WorkspaceIdentity) -> PathBuf {
        match self {
            Self::Hermetic(root) => root.join(MEMORY),
            Self::Global(root) => partition_dir(root, &identity.session_partition()).join(MEMORY),
        }
    }

    /// [`Self::dirs`] plus the directory tree, created owner-only, and the
    /// partition's `project.json` label. Like [`Self::dirs`], only the global
    /// store resolves an identity.
    pub fn ensure(&self, cwd: &Path) -> io::Result<SessionDirs> {
        match self {
            Self::Hermetic(root) => ensure_hermetic(root),
            Self::Global(_) => self.ensure_with(&WorkspaceIdentity::resolve(cwd)),
        }
    }

    /// [`Self::ensure`] for a caller that already resolved the cwd's identity.
    pub fn ensure_with(&self, identity: &WorkspaceIdentity) -> io::Result<SessionDirs> {
        let dirs = match self {
            Self::Hermetic(root) => return ensure_hermetic(root),
            Self::Global(root) => {
                let partition = identity.session_partition();
                let dir = partition_dir(root, &partition);
                create_private_dir_all(&dir)?;
                if std::fs::symlink_metadata(&dir)?.file_type().is_symlink() {
                    return Err(linked_private_dir(&dir));
                }
                write_project_label(&dir, &partition, identity.partition_anchor())?;
                dirs_under(&dir)
            }
        };
        create_private_dir_all(&dirs.sessions)?;
        create_private_dir_all(&dirs.offload)?;
        Ok(dirs)
    }

    /// Every partition that has a sessions directory, for cross-project
    /// listing. Ordering is by partition id — callers that want recency sort
    /// by the transcripts themselves.
    pub fn buckets(&self) -> Vec<ProjectBucket> {
        let root = match self {
            Self::Hermetic(root) => {
                let dirs = dirs_under(root);
                return if dirs.sessions.is_dir() {
                    vec![ProjectBucket {
                        project_id: String::new(),
                        anchor: None,
                        dirs,
                    }]
                } else {
                    Vec::new()
                };
            }
            Self::Global(root) => root.join(PROJECTS).join(LAYOUT_VERSION),
        };
        let Ok(entries) = std::fs::read_dir(&root) else {
            return Vec::new();
        };
        let mut buckets: Vec<ProjectBucket> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let dir = entry.path();
                let dirs = dirs_under(&dir);
                if !dirs.sessions.is_dir() {
                    return None;
                }
                Some(ProjectBucket {
                    project_id: entry.file_name().to_string_lossy().into_owned(),
                    anchor: read_project_anchor(&dir),
                    dirs,
                })
            })
            .collect();
        buckets.sort_by(|a, b| a.project_id.cmp(&b.project_id));
        buckets
    }
}

fn partition_dir(root: &Path, project_id: &ProjectId) -> PathBuf {
    root.join(PROJECTS)
        .join(LAYOUT_VERSION)
        .join(project_id.as_str())
}

fn dirs_under(partition: &Path) -> SessionDirs {
    SessionDirs {
        sessions: partition.join(SESSIONS),
        offload: partition.join(OFFLOAD),
    }
}

/// `create_dir_all` that restricts only the levels it creates. An existing
/// directory keeps its permissions: the hermetic root is a real project's
/// `.kloop/`, which also holds rules and skills the user manages.
pub(crate) fn create_private_dir_all(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        create_private_dir_all(parent)?;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// The bytes of one partition's label: the single definition of that file's
/// shape, shared with the CLI store that adds the trust grant to it.
///
/// `granted_at` is absent when nobody was asked — a project this machine's
/// owner only ever ran `--headless` in is labelled, not granted.
pub fn project_label_bytes(
    project_id: &ProjectId,
    anchor: &Path,
    granted_at: Option<&str>,
) -> io::Result<Vec<u8>> {
    let mut label = serde_json::json!({
        "version": 1,
        "project_id": project_id.as_str(),
        "anchor": anchor.to_string_lossy(),
    });
    if let Some(granted_at) = granted_at {
        label["granted_at"] = serde_json::Value::String(granted_at.to_string());
    }
    // Pretty, like the rule table beside it: this is the one file in the
    // partition a human is meant to open.
    let mut encoded = serde_json::to_string_pretty(&label).map_err(io::Error::other)?;
    encoded.push('\n');
    Ok(encoded.into_bytes())
}

/// Whether a label on disk is still the one this writer owns: the identity and
/// the anchor it names, and nothing more. `granted_at` is not this writer's to
/// judge, which is what lets the CLI's grant ride in the same file.
fn label_names(value: &serde_json::Value, project_id: &ProjectId, anchor: &Path) -> bool {
    let project = value.get("project_id").and_then(serde_json::Value::as_str);
    let named = value.get("anchor").and_then(serde_json::Value::as_str);
    project == Some(project_id.as_str()) && named == Some(anchor.to_string_lossy().as_ref())
}

/// Label the partition with the path it was named after, so a cross-project
/// listing can print real directories instead of digests.
///
/// Written once: a label that already names this project *and* this anchor is
/// left byte for byte as it is, which is what lets the CLI record a trust grant
/// in the same file without this write erasing it. Anything else — absent,
/// unreadable, another project, another anchor — is replaced, so a damaged
/// label repairs itself instead of staying wrong forever. The anchor is in that
/// list because it is the field a listing actually reads: a wrong one written
/// once and never corrected would be the expensive kind.
///
/// A repair keeps whatever `granted_at` it found. That field records something
/// this writer never observed — a human answering yes — and dropping it while
/// fixing an unrelated field would be a loss nobody asked for.
fn write_project_label(dir: &Path, project_id: &ProjectId, anchor: &Path) -> io::Result<()> {
    let _lock = crate::state_lock::StateLock::acquire(&dir.join(PROJECT_LABEL_LOCK))?;
    let path = dir.join(PROJECT_LABEL);
    let existing = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    if let Some(value) = existing.as_ref()
        && label_names(value, project_id, anchor)
    {
        return Ok(());
    }
    let granted_at = existing
        .as_ref()
        .and_then(|value| value.get("granted_at"))
        .and_then(serde_json::Value::as_str);
    let bytes = project_label_bytes(project_id, anchor, granted_at)?;
    crate::resource_id::replace_atomically(dir, ".project-", &path, &bytes, false)
}

fn read_project_anchor(dir: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(dir.join(PROJECT_LABEL)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    value
        .get("anchor")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    fn init_repository(tag: &str) -> tempfile::TempDir {
        let root = temp_dir(tag);
        let status = crate::git::hermetic_command(root.path())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success(), "git init failed");
        root
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// The whole point of the layout: one repository has one history, whichever
    /// subdirectory the session was started from.
    #[test]
    fn one_repository_is_one_partition_whatever_the_cwd() {
        let repo = init_repository("partition");
        let nested = repo.path().join("crates/deep");
        std::fs::create_dir_all(&nested).unwrap();
        let other = init_repository("partition-other");
        let store_root = temp_dir("partition-root");
        let store = SessionStore::global(store_root.path().to_path_buf());

        assert_eq!(store.dirs(repo.path()), store.dirs(&nested));
        assert_ne!(store.dirs(repo.path()), store.dirs(other.path()));
    }

    #[test]
    fn global_layout_puts_sessions_beside_the_project_policy() {
        let repo = init_repository("layout");
        let root = temp_dir("layout-root");
        let store = SessionStore::global(root.path().to_path_buf());
        let dirs = store.ensure(repo.path()).unwrap();

        let partition = dirs.sessions.parent().unwrap();
        assert_eq!(partition.parent().unwrap(), root.path().join("projects/v1"));
        assert_eq!(dirs.offload, partition.join("offload"));
        let identity = WorkspaceIdentity::resolve(repo.path());
        let memory = store.memory_dir_with(&identity);
        assert_eq!(memory, partition.join("memory"));
        assert!(
            !memory.exists(),
            "the memory directory is created on first write"
        );
        assert!(
            partition
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("p1_")
        );
    }

    /// `--mock` resolves neither HOME nor Git, and must never write into a real
    /// project's bucket.
    #[test]
    fn hermetic_store_stays_cwd_local_and_unpartitioned() {
        let cwd = temp_dir("hermetic");
        let store = SessionStore::hermetic(cwd.path());
        let before = crate::git::test_git_command_count();
        let dirs = store.ensure(cwd.path()).unwrap();
        let elsewhere = store.dirs(Path::new("/somewhere/else"));

        assert_eq!(dirs.sessions, cwd.path().join(".kloop/sessions"));
        assert_eq!(dirs.offload, cwd.path().join(".kloop/offload"));
        // A different cwd argument cannot move a hermetic store.
        assert_eq!(elsewhere, dirs);
        // `--mock` promises not to touch Git, so neither entry may probe.
        assert_eq!(crate::git::test_git_command_count(), before);
    }

    /// The partition is shared with the durable permission store, which refuses
    /// to open one that group or other can reach. Creating it with the default
    /// mode would silently break project approvals. The label is a file inside
    /// it, and the CLI's project store opens *that* through a reader with the
    /// same rule before writing a grant into it — so a world-readable label
    /// would make the grant fail, not just look untidy.
    #[cfg(unix)]
    #[test]
    fn created_state_is_owner_only() {
        let repo = init_repository("mode");
        let root = temp_dir("mode-root");
        let dirs = SessionStore::global(root.path().to_path_buf())
            .ensure(repo.path())
            .unwrap();

        for path in [
            root.path().join("projects"),
            root.path().join("projects/v1"),
            dirs.sessions.parent().unwrap().to_path_buf(),
            dirs.sessions.clone(),
            dirs.offload.clone(),
        ] {
            assert_eq!(mode(&path), 0o700, "{}", path.display());
        }
        let label = dirs.sessions.parent().unwrap().join(PROJECT_LABEL);
        assert_eq!(mode(&label), 0o600, "{}", label.display());
    }

    /// The hermetic root is a real project's `.kloop/`, which also holds rules
    /// and skills the user manages: an existing directory keeps its mode.
    #[cfg(unix)]
    #[test]
    fn existing_directories_keep_their_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let cwd = temp_dir("keep-mode");
        let existing = cwd.path().join(".kloop");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).unwrap();

        SessionStore::hermetic(cwd.path())
            .ensure(cwd.path())
            .unwrap();

        assert_eq!(mode(&existing), 0o755);
    }

    #[test]
    fn buckets_label_every_partition_with_its_anchor() {
        let repo = init_repository("buckets");
        let plain = temp_dir("buckets-plain");
        let root = temp_dir("buckets-root");
        let store = SessionStore::global(root.path().to_path_buf());
        let repo_dirs = store.ensure(repo.path()).unwrap();
        let plain_dirs = store.ensure(plain.path()).unwrap();

        let buckets = store.buckets();
        assert_eq!(buckets.len(), 2);
        let anchors: Vec<PathBuf> = buckets.iter().filter_map(|b| b.anchor.clone()).collect();
        // A repository is anchored on its Git common directory, a bare
        // directory on itself.
        assert!(anchors.contains(&std::fs::canonicalize(repo.path().join(".git")).unwrap()));
        assert!(anchors.contains(&std::fs::canonicalize(plain.path()).unwrap()));
        let dirs: Vec<SessionDirs> = buckets.into_iter().map(|b| b.dirs).collect();
        assert!(dirs.contains(&repo_dirs));
        assert!(dirs.contains(&plain_dirs));
    }

    /// The merge's load-bearing property: the CLI writes a trust grant into
    /// this same file, and an ordinary start must not erase it. A label that
    /// already names this project is left byte for byte alone.
    #[test]
    fn a_label_that_already_names_the_project_is_left_alone() {
        let repo = init_repository("label-kept");
        let root = temp_dir("label-kept-root");
        let store = SessionStore::global(root.path().to_path_buf());
        let dirs = store.ensure(repo.path()).unwrap();
        let partition = dirs.sessions.parent().unwrap().to_path_buf();
        let identity = WorkspaceIdentity::resolve(repo.path());
        let granted = project_label_bytes(
            &identity.session_partition(),
            identity.partition_anchor(),
            Some("2026-09-22T07:46:15Z"),
        )
        .unwrap();
        std::fs::write(partition.join(PROJECT_LABEL), &granted).unwrap();

        store.ensure(repo.path()).unwrap();

        assert_eq!(
            std::fs::read(partition.join(PROJECT_LABEL)).unwrap(),
            granted
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_private_dir_message_uses_a_shell_safe_path() {
        let path = Path::new("/tmp/a b");
        // A container or CI may set HOME to /tmp or /; then shell_path contracts
        // this path instead of quoting it, and the expected message differs.
        if std::env::home_dir().is_some_and(|home| path.starts_with(home)) {
            return;
        }
        assert_eq!(
            linked_private_dir(path).to_string(),
            "replace the symlink '/tmp/a b' with a real directory (kloop does not follow links in its private state)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_project_partition_is_rejected_before_writing_its_label() {
        let source = init_repository("linked-partition");
        let target = init_repository("linked-partition-target");
        let root = temp_dir("linked-partition-root");
        let store = SessionStore::global(root.path().to_path_buf());
        let target_dirs = store.ensure(target.path()).unwrap();
        let target_partition = target_dirs.sessions.parent().unwrap();
        let target_label = target_partition.join(PROJECT_LABEL);
        let original = std::fs::read(&target_label).unwrap();

        let identity = WorkspaceIdentity::resolve(source.path());
        let source_partition = partition_dir(root.path(), &identity.session_partition());
        std::os::unix::fs::symlink(target_partition, &source_partition).unwrap();

        let result = store.ensure_with(&identity);
        assert_eq!(std::fs::read(target_label).unwrap(), original);
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            format!(
                "replace the symlink {} with a real directory (kloop does not follow links in its private state)",
                crate::paths::shell_path(&source_partition)
            )
        );
    }

    /// Self-healing survives that: a label naming another project, one naming
    /// the wrong anchor for this project, or one that is not JSON at all, is
    /// rewritten instead of staying wrong forever. The wrong anchor is the case
    /// worth naming — it is the field a cross-project listing prints.
    #[test]
    fn a_foreign_or_unreadable_label_is_repaired() {
        let repo = init_repository("label-repair");
        let root = temp_dir("label-repair-root");
        let store = SessionStore::global(root.path().to_path_buf());
        let dirs = store.ensure(repo.path()).unwrap();
        let partition = dirs.sessions.parent().unwrap().to_path_buf();
        let identity = WorkspaceIdentity::resolve(repo.path());
        let project_id = identity.session_partition();
        let repaired = |granted_at: Option<&str>| {
            project_label_bytes(&project_id, identity.partition_anchor(), granted_at).unwrap()
        };

        for (damaged, expected) in [
            (String::new(), repaired(None)),
            ("{".to_string(), repaired(None)),
            (
                serde_json::json!({"version": 1, "project_id": "p1_elsewhere", "anchor": "/elsewhere"})
                    .to_string(),
                repaired(None),
            ),
            // A wrong anchor is repaired, and the grant that came with it is
            // not collateral damage: this writer never observed it.
            (
                String::from_utf8(
                    project_label_bytes(
                        &project_id,
                        Path::new("/elsewhere"),
                        Some("2026-09-22T07:46:15Z"),
                    )
                    .unwrap(),
                )
                .unwrap(),
                repaired(Some("2026-09-22T07:46:15Z")),
            ),
            // Even a label naming another project keeps its grant: the file is
            // in *this* partition, and the field is a note, not a decision.
            (
                serde_json::json!({
                    "version": 1,
                    "project_id": "p1_elsewhere",
                    "anchor": "/elsewhere",
                    "granted_at": "2026-09-22T07:46:15Z",
                })
                .to_string(),
                repaired(Some("2026-09-22T07:46:15Z")),
            ),
        ] {
            std::fs::write(partition.join(PROJECT_LABEL), &damaged).unwrap();
            store.ensure(repo.path()).unwrap();
            assert_eq!(
                std::fs::read(partition.join(PROJECT_LABEL)).unwrap(),
                expected,
                "damaged label {damaged:?}"
            );
        }
        assert_eq!(
            read_project_anchor(&partition),
            Some(identity.partition_anchor().to_path_buf())
        );
    }

    #[test]
    fn an_empty_store_lists_nothing() {
        let root = temp_dir("empty-root");
        let store = SessionStore::global(root.path().to_path_buf());
        assert_eq!(store.buckets(), Vec::new());
    }
}
