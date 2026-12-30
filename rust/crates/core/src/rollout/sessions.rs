use std::collections::HashSet;
use std::io;
use std::io::Read as _;
use std::io::Seek as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::goal::GoalRecord;
use crate::inbox::STEERING_PREFIX;
use crate::request_reduction::FrozenStub;
use crate::usage::UsageLedger;
use kloop_protocol::{ContentBlock, Injected, Message, ProviderRouteReceipt, Role};

use super::line::{LineMeta, RolloutLine};
use super::validate::{intact_lines, parse_session, seq_of, validate_session_lines};
use super::{
    PairingRepairStats, Rollout, SESSION_FORMAT_VERSION, SessionLease, SessionRuntime,
    SessionSnapshot, SnapshotTerminal,
};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PairingRepair {
    pub(super) stats: PairingRepairStats,
    changed: bool,
}

/// The result of a single, strictly read-only session inspection. The same
/// result is consumed by list/read/seed callers or by an explicit recovery.
pub struct SessionRead {
    snapshot: SessionSnapshot,
    provider_usage: UsageLedger,
    request_stubs: Vec<FrozenStub>,
    goal: Option<GoalRecord>,
    judged_items: usize,
    repair: PairingRepair,
    path: PathBuf,
    raw_len: usize,
    intact_end: usize,
    last_id: Option<String>,
    max_seq: u64,
    /// Held from a read taken under the writer lease, so recovery operates on
    /// exactly the bytes that were validated.
    lease: Option<SessionLease>,
}

impl SessionRead {
    pub fn snapshot(&self) -> &SessionSnapshot {
        &self.snapshot
    }

    pub fn provider_usage(&self) -> &UsageLedger {
        &self.provider_usage
    }

    #[cfg(test)]
    pub fn repair_stats(&self) -> &PairingRepairStats {
        &self.repair.stats
    }

    /// Perform the only on-disk recovery operation — truncate a torn tail and,
    /// when necessary, append one canonical pairing marker — under the lease
    /// the read was taken with. A read taken without the lease ([`inspect_session`])
    /// cannot be recovered: something could have appended in between.
    ///
    /// The lease is why this can fail on a transcript that reads perfectly
    /// well: one writer at a time, so a session another process currently has
    /// open comes back as an error rather than as a second writer. Read-only
    /// callers ([`load_session`], [`load_session_snapshot`], [`inspect_session`])
    /// are the ones that work on a live session.
    pub fn recover_for_writing(mut self) -> io::Result<ResumedSession> {
        let lease = self.lease.take().ok_or_else(|| {
            io::Error::other("session must be read under its writer lease before recovery")
        })?;
        self.recover_locked(lease)
    }

    fn recover_locked(self, lease: SessionLease) -> io::Result<ResumedSession> {
        let Self {
            snapshot,
            provider_usage,
            request_stubs,
            goal,
            judged_items,
            repair,
            path,
            raw_len,
            intact_end,
            last_id,
            max_seq,
            ..
        } = self;
        let next_seq = max_seq.checked_add(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "session sequence exhausted")
        })?;
        if next_seq == u64::MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session sequence exhausted",
            ));
        }
        if intact_end < raw_len {
            // Truncate through the leased transcript, not the path: the name
            // may already belong to a newer session.
            lease.transcript().set_len(intact_end as u64)?;
        }
        let mut rollout = Rollout {
            lease: Some(lease),
            path: path.clone(),
            prefix: session_id_of(&path),
            next_seq,
            last_id,
            subagent_of: None,
            route_timeline: snapshot.provider_routes.clone(),
            // A resumed session's file is on disk and belongs to whoever wrote
            // it; this writer only continues it.
            preexisting: true,
            wrote_content: true,
            poisoned: false,
            #[cfg(test)]
            fail_next_append: false,
            #[cfg(test)]
            cancel_on_tool_results: None,
        };
        if repair.changed {
            rollout.append_repaired(&snapshot, &repair.stats)?;
        }
        Ok(ResumedSession {
            provider_usage,
            request_stubs,
            goal,
            judged_items,
            snapshot,
            repair: repair.stats,
            rollout,
        })
    }
}

/// Test-only count of transcript reads per path: it makes the one-read
/// guarantee of `resume_session` observable without a filesystem shim. Keyed
/// by path so tests running in parallel cannot see each other's reads.
#[cfg(test)]
mod read_probe {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::LazyLock;
    use std::sync::Mutex;

    static READS: LazyLock<Mutex<HashMap<PathBuf, usize>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub(super) fn record(path: &Path) {
        *READS.lock().unwrap().entry(path.to_path_buf()).or_default() += 1;
    }

    /// Reads of `path` since the last call.
    pub(super) fn take(path: &Path) -> usize {
        READS.lock().unwrap().remove(path).unwrap_or(0)
    }
}

pub fn inspect_session(path: &Path) -> io::Result<SessionRead> {
    let raw = std::fs::read(path)?;
    read_session(path, raw)
}

fn read_session(path: &Path, raw: Vec<u8>) -> io::Result<SessionRead> {
    #[cfg(test)]
    read_probe::record(path);
    let parsed = parse_session(&raw)?;
    let (messages, terminals, repair) =
        repair_pairing(parsed.items, parsed.terminals, &parsed.started);
    let snapshot = SessionSnapshot {
        messages,
        runtime: parsed.runtime,
        terminals,
        provider_routes: parsed.route_timeline,
    };
    Ok(SessionRead {
        snapshot,
        provider_usage: parsed.provider_usage,
        request_stubs: parsed.request_stubs,
        goal: parsed.goal,
        // Repair moves indexes, so what was judged can no longer be told apart.
        judged_items: if repair.changed {
            0
        } else {
            parsed.judged_items
        },
        repair,
        path: path.to_path_buf(),
        raw_len: raw.len(),
        intact_end: parsed.intact_end,
        last_id: parsed.last_id,
        max_seq: parsed.max_seq,
        lease: None,
    })
}

/// Inspect a session while holding its writer lease. Recovery must start from
/// this read and not [`inspect_session`]: taking the lease after validating
/// leaves a window in which another writer can append, after which this
/// reader's `max_seq`/`intact_end` would truncate or overwrite its lines.
pub fn inspect_session_for_writing(path: &Path) -> io::Result<SessionRead> {
    let mut lease = SessionLease::open_existing(path).map_err(|error| {
        io::Error::other(format!(
            "session is already active or cannot be locked: {error}"
        ))
    })?;
    // Read from the leased transcript handle itself. Re-opening the path here
    // would leave a window in which the file could be unlinked and its id
    // reused, making this reader validate one inode and later truncate or
    // extend another.
    let mut raw = Vec::new();
    lease.transcript_mut().seek(io::SeekFrom::Start(0))?;
    lease.transcript_mut().read_to_end(&mut raw)?;
    let mut read = read_session(path, raw)?;
    read.lease = Some(lease);
    Ok(read)
}

/// Read-only replay: a malformed tail is ignored, and orphaned tool pairing is
/// repaired only in the returned history.
pub fn load_session(path: &Path) -> io::Result<Vec<Message>> {
    Ok(inspect_session(path)?.snapshot.messages)
}

/// Read the persisted session for a history client. Runtime and terminal
/// records are display/recovery metadata only.
pub fn load_session_snapshot(path: &Path) -> io::Result<SessionSnapshot> {
    Ok(inspect_session(path)?.snapshot)
}

pub struct ResumedSession {
    /// The one copy of the replayed history: messages and terminals are moved
    /// into it, not cloned beside it.
    pub snapshot: SessionSnapshot,
    pub provider_usage: UsageLedger,
    /// Stubs recorded since the last compaction (plan 200).
    pub(crate) request_stubs: Vec<FrozenStub>,
    pub(crate) goal: Option<GoalRecord>,
    /// How many of the messages the goal's last judgement had read.
    pub(crate) judged_items: usize,
    pub repair: PairingRepairStats,
    pub rollout: Rollout,
}

impl ResumedSession {
    pub fn messages(&self) -> &[Message] {
        &self.snapshot.messages
    }
}

/// Open a session for continuation. Unlike the read-only load functions this
/// explicitly truncates torn tail bytes and persists canonical pairing repair —
/// and it takes the session's writer lease before reading, so a session another
/// process currently has open cannot be resumed here.
pub fn resume_session(path: &Path) -> io::Result<ResumedSession> {
    inspect_session_for_writing(path)?.recover_for_writing()
}

/// Test-only direct fork used to build fixtures: production callers go
/// through [`stage_fork_for_writing`] so the fork stays invisible until it is
/// recovered and published under its lease. It copies lines `#1..=#{cut}` of
/// `src` into a brand-new session file whose first line's `parent` points
/// across files at `{src stem}#{cut}`.
#[cfg(test)]
pub(crate) fn fork_session(
    src: &Path,
    cut: Option<u64>,
    sessions_dir: &Path,
) -> io::Result<PathBuf> {
    let raw = std::fs::read(src)?;
    let (lines, _) = intact_lines(&raw)?;
    let cut = checked_fork_cut(&lines, cut)?;
    let claim = claim_new_session(sessions_dir)?;
    let written =
        fork_lines(lines, cut, src, claim.path()).and_then(|out| std::fs::write(claim.path(), out));
    if let Err(error) = written {
        // The claimed file is this call's own and holds nothing usable.
        let _ = std::fs::remove_file(claim.path());
        return Err(error);
    }
    Ok(claim.path)
}

/// A fork whose transcript stays outside the session namespace until its
/// caller is ready to register the new writer.
pub struct StagedFork {
    destination: PathBuf,
    temporary: Option<tempfile::TempPath>,
    /// A handle to the staged inode, held so failure cleanup clears *this*
    /// file even if the temp path was replaced by another one.
    cleanup: std::fs::File,
}

impl StagedFork {
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub fn publish(mut self) -> io::Result<()> {
        let mut temporary = self
            .temporary
            .take()
            .expect("StagedFork keeps its temp path until publish or drop");
        if !path_is_same_file(&self.cleanup, temporary.as_ref()) {
            // The temp path no longer names the staged inode: renaming it
            // would publish a different file while the writer keeps writing
            // this one. Keep the replacement untouched and fail.
            temporary.disable_cleanup(true);
            let _ = self.cleanup.set_len(0);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "staged fork temp path was replaced before publication",
            ));
        }
        temporary
            .persist_noclobber(&self.destination)
            .map_err(|error| {
                // A read-only directory can reject both the rename and the
                // TempPath cleanup. Clear the staged transcript through the
                // handle kept from staging, never by re-opening the temp path,
                // and do not unlink a temp path that may now name another file.
                let tempfile::PathPersistError {
                    error: io_error,
                    mut path,
                } = error;
                path.disable_cleanup(true);
                let _ = self.cleanup.set_len(0);
                io_error
            })
    }
}

impl Drop for StagedFork {
    fn drop(&mut self) {
        if let Some(temporary) = self.temporary.as_mut()
            && !path_is_same_file(&self.cleanup, temporary.as_ref())
        {
            // Never delete whatever now occupies the temp path.
            temporary.disable_cleanup(true);
        }
    }
}

/// Whether `path` still names the same regular file `handle` is open on. A
/// symlink at the path never matches, even if it points at the staged inode.
fn path_is_same_file(handle: &std::fs::File, path: &Path) -> bool {
    let Ok(path_metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !path_metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(handle_metadata) = handle.metadata() else {
            return false;
        };
        handle_metadata.dev() == path_metadata.dev() && handle_metadata.ino() == path_metadata.ino()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let Ok(handle_id) = windows_file_id(handle) else {
            return false;
        };
        let Ok(path_file) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        else {
            return false;
        };
        windows_file_id(&path_file).is_ok_and(|path_id| path_id == handle_id)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (handle, path_metadata);
        true
    }
}

#[cfg(windows)]
fn windows_file_id(file: &std::fs::File) -> io::Result<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ID_INFO;
    use windows_sys::Win32::Storage::FileSystem::FileIdInfo;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandleEx;

    let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

/// Validate the source before rewriting envelopes, then stage the copy under
/// the new writer's lease. Its recovery and any build-time appends use the
/// staged handle even though the rollout names the eventual destination.
///
/// `source_is_live` says the caller's own writer already holds the source's
/// lease and gates its turns. Otherwise read from the leased source handle.
pub fn stage_fork_for_writing(
    src: &Path,
    cut: Option<u64>,
    sessions_dir: &Path,
    source_is_live: bool,
) -> io::Result<(StagedFork, SessionRead)> {
    let raw = if source_is_live {
        std::fs::read(src)?
    } else {
        let mut lease = SessionLease::open_existing(src).map_err(|error| {
            io::Error::other(format!(
                "source session is already active or cannot be locked: {error}"
            ))
        })?;
        let mut raw = Vec::new();
        lease.transcript_mut().read_to_end(&mut raw)?;
        raw
    };
    let (lines, _) = intact_lines(&raw)?;
    validate_session_lines(&lines)?;
    let cut = checked_fork_cut(&lines, cut)?;
    drop(raw);

    // Both names live on the same filesystem. A process exit during a copy
    // can leave a .tmp, which session discovery and resume cannot open.
    let prefix = format!("{}-fork-", current_timestamp_id());
    let staged = tempfile::Builder::new()
        .prefix(&prefix)
        .suffix(".tmp")
        .rand_bytes(12)
        .tempfile_in(sessions_dir)?;
    let destination = session_path(sessions_dir, &session_id_of(staged.path()));
    let (file, temporary) = staged.into_parts();
    let cleanup = file.try_clone()?;
    let mut lease = SessionLease::for_staged_fork(file, &destination)?;
    let out = fork_lines(lines, cut, src, &destination)?;
    lease.transcript_mut().write_all(out.as_bytes())?;
    let mut read = read_session(&destination, out.into_bytes())?;
    read.lease = Some(lease);
    Ok((
        StagedFork {
            destination,
            temporary: Some(temporary),
            cleanup,
        },
        read,
    ))
}

/// A cut must end a complete exchange; `None` forks at the end.
fn checked_fork_cut(lines: &[RolloutLine], cut: Option<u64>) -> io::Result<u64> {
    let illegal = |msg: String| io::Error::new(io::ErrorKind::InvalidInput, msg);
    let legal = legal_cut_seqs(lines);
    let Some(&last) = legal.last() else {
        return Err(illegal("session has no lines to fork".into()));
    };
    let cut = cut.unwrap_or(last);
    if !legal.contains(&cut) {
        let mut near = legal;
        near.sort_by_key(|s| s.abs_diff(cut));
        near.truncate(8);
        near.sort_unstable();
        let near: Vec<String> = near.iter().map(|s| format!("#{s}")).collect();
        return Err(illegal(format!(
            "cannot fork at #{cut}: the kept prefix must end a complete exchange \
             (the next line must start a user turn); legal points near it: {} (end = #{last})",
            near.join(", ")
        )));
    }
    Ok(cut)
}

/// The kept prefix, re-enveloped under the fork's own stem.
fn fork_lines(lines: Vec<RolloutLine>, cut: u64, src: &Path, path: &Path) -> io::Result<String> {
    let prefix = session_id_of(path);
    let mut parent = Some(format!("{}#{cut}", session_id_of(src)));
    let mut out = String::new();
    for (n, line) in lines
        .into_iter()
        .take_while(|line| seq_of(line.meta()) <= cut)
        .enumerate()
    {
        let mut remeta = |meta: LineMeta| {
            let new_id = format!("{prefix}#{}", n as u64 + 1);
            LineMeta {
                id: new_id.clone(),
                parent: parent.replace(new_id),
                // A fork's lineage is its cross-file `parent`; it is an
                // independent branch, never a sub-agent, so drop any
                // subagent_of the copied source line may have carried.
                subagent_of: None,
                // The copied prefix is renumbered, so the version rides
                // whichever line became this file's first one.
                format_version: (n == 0).then_some(SESSION_FORMAT_VERSION),
                ts: meta.ts,
            }
        };
        let line = match line {
            RolloutLine::Session { meta, runtime } => RolloutLine::Session {
                meta: remeta(meta),
                runtime,
            },
            RolloutLine::ProviderRouteInitial { meta, receipt } => {
                RolloutLine::ProviderRouteInitial {
                    meta: remeta(meta),
                    receipt,
                }
            }
            RolloutLine::ProviderRouteChanged { meta, receipt } => {
                RolloutLine::ProviderRouteChanged {
                    meta: remeta(meta),
                    receipt,
                }
            }
            RolloutLine::Message { meta, message } => RolloutLine::Message {
                meta: remeta(meta),
                message,
            },
            RolloutLine::ProviderUsage { meta, record } => RolloutLine::ProviderUsage {
                meta: remeta(meta),
                record,
            },
            RolloutLine::ResponsesReasoningRemovals {
                meta,
                provider_id,
                route_revision,
                model,
                operation,
                counts,
            } => RolloutLine::ResponsesReasoningRemovals {
                meta: remeta(meta),
                provider_id,
                route_revision,
                model,
                operation,
                counts,
            },
            RolloutLine::Compacted { meta, replacement } => RolloutLine::Compacted {
                meta: remeta(meta),
                replacement,
            },
            RolloutLine::TurnTerminal { meta, terminal } => RolloutLine::TurnTerminal {
                meta: remeta(meta),
                terminal,
            },
            RolloutLine::Repaired {
                meta,
                kind,
                replacement,
                terminals,
                stats,
            } => RolloutLine::Repaired {
                meta: remeta(meta),
                kind,
                replacement,
                terminals,
                stats,
            },
            RolloutLine::RequestStub { meta, stub } => RolloutLine::RequestStub {
                meta: remeta(meta),
                stub,
            },
            RolloutLine::ToolStarted { meta, tool_use_id } => RolloutLine::ToolStarted {
                meta: remeta(meta),
                tool_use_id,
            },
            RolloutLine::Approval {
                meta,
                tool_use_id,
                record,
            } => RolloutLine::Approval {
                meta: remeta(meta),
                tool_use_id,
                record,
            },
            // Emptied, not skipped: later lines name each other by position.
            RolloutLine::Goal { meta, goal: _ } => RolloutLine::Goal {
                meta: remeta(meta),
                goal: None,
            },
        };
        out.push_str(&serde_json::to_string(&line).map_err(io::Error::other)?);
        out.push('\n');
    }
    Ok(out)
}

/// A line that begins a fresh user turn: a plain user message (a tool_result
/// carrier is the tail of the previous turn, not a new one). This is the cut
/// boundary both `legal_cut_seqs` and `fork_points` key off, so a fork point
/// the picker offers is always one a fork will accept.
///
/// A rewind's branch summary is not one: it opens the branch, and the user's
/// next message is the turn. Rewinding to that turn keeps the summary, and
/// the picker previews what the user said rather than the summary's framing.
fn opens_user_turn(line: &RolloutLine) -> bool {
    match line {
        RolloutLine::Message { message, .. } => {
            message.role == Role::User
                && message.injected != Some(Injected::BranchSummary)
                && !message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
        }
        RolloutLine::Session { .. }
        | RolloutLine::ProviderRouteInitial { .. }
        | RolloutLine::ProviderRouteChanged { .. }
        | RolloutLine::ProviderUsage { .. }
        | RolloutLine::ResponsesReasoningRemovals { .. }
        | RolloutLine::Compacted { .. }
        | RolloutLine::TurnTerminal { .. }
        | RolloutLine::Repaired { .. }
        | RolloutLine::RequestStub { .. }
        | RolloutLine::ToolStarted { .. }
        | RolloutLine::Approval { .. }
        | RolloutLine::Goal { .. } => false,
    }
}

/// Every legal cut in file order as `(index, seq)`: a line whose successor
/// opens a fresh user turn, plus the tip. The one place the boundary rule
/// lives — `legal_cut_seqs` keeps just the seqs, `fork_points` also needs the
/// index so it can read the turn that cutting there would drop.
fn cut_points(lines: &[RolloutLine]) -> Vec<(usize, u64)> {
    let mut seen_user_turn = false;
    let mut cuts = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if opens_user_turn(line) {
            seen_user_turn = true;
        }
        let boundary = lines.get(index + 1).is_none_or(opens_user_turn);
        if seen_user_turn && boundary {
            cuts.push((index, seq_of(line.meta())));
        }
    }
    cuts
}

/// Seqs after which the file may be cut: every line whose successor starts
/// a fresh user turn, plus the last line.
fn legal_cut_seqs(lines: &[RolloutLine]) -> Vec<u64> {
    cut_points(lines).into_iter().map(|(_, seq)| seq).collect()
}

/// A turn boundary a live session can rewind to: the cut `seq` plus a preview
/// of the user message that opens the turn dropped by cutting there — what the
/// TUI shows as "rewind to before this".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkPoint {
    pub seq: u64,
    pub preview: String,
}

/// The rewind targets of a live session, oldest first. Each is a legal cut whose
/// next line starts a user turn, paired with that turn's opening message — so the
/// caller picks by content, never by raw seq. Excludes the tip (rewinding to the
/// current end is a no-op) and the first turn (nothing precedes it). The seqs are
/// exactly the non-tip entries of `legal_cut_seqs`, so a fork accepts any
/// of them. Reads the whole file.
pub fn fork_points(path: &Path) -> io::Result<Vec<ForkPoint>> {
    let raw = std::fs::read(path)?;
    let (lines, _) = intact_lines(&raw)?;
    Ok(cut_points(&lines)
        .into_iter()
        .filter_map(|(index, seq)| {
            // The tip has no successor: skip it (a no-op rewind). Anything left
            // opens a user turn, so the message pattern always matches.
            let RolloutLine::Message { message, .. } = lines.get(index + 1)? else {
                return None;
            };
            Some(ForkPoint {
                seq,
                preview: user_turn_preview(message),
            })
        })
        .collect())
}

/// A one-line gist of a user turn's opening message for the rewind picker: the
/// first text block, with steering framing stripped (a steer is `PREFIX\ntext`)
/// and whitespace collapsed. Empty if the message carries no text.
fn user_turn_preview(message: &Message) -> String {
    let text = message
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("");
    let text = text
        .strip_prefix(STEERING_PREFIX)
        .map(str::trim_start)
        .unwrap_or(text);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where a session was forked from: the first line's cross-file parent
/// (`{src stem}#{seq}`), or None for a session started fresh (its first
/// line has no parent). Reads only the first line.
pub fn fork_origin(path: &Path) -> Option<String> {
    read_first_meta(path).and_then(|meta| meta.parent)
}

/// How a session file relates to another, read from its first line: forked
/// from a cut point of another session, or spawned as a sub-agent of a parent
/// turn. None for a session started fresh at the top level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionOrigin {
    /// A fork's cross-file `parent` (`{src stem}#{cut}`).
    Fork(String),
    /// A sub-agent's `subagent_of` (`{parent stem}#{spawning line seq}`).
    SubAgent(String),
}

/// The first line's lineage. `subagent_of` wins over `parent`: a sub-agent's
/// first line never has a cross-file `parent` (its chain starts fresh), so the
/// two are mutually exclusive in practice, but the precedence keeps the label
/// unambiguous. Reads only the first line.
pub fn session_origin(path: &Path) -> Option<SessionOrigin> {
    origin_of(&read_first_meta(path)?)
}

fn origin_of(meta: &LineMeta) -> Option<SessionOrigin> {
    match (&meta.subagent_of, &meta.parent) {
        (Some(sa), _) => Some(SessionOrigin::SubAgent(sa.clone())),
        (None, Some(parent)) => Some(SessionOrigin::Fork(parent.clone())),
        (None, None) => None,
    }
}

/// A sub-agent's session is kept out of the default resume picker (like cc's
/// sidechain files and codex's subagent-source filter) — it is reachable
/// only by explicit id. `--list-sessions` still shows it, labelled.
pub fn is_subagent_session(path: &Path) -> bool {
    matches!(session_origin(path), Some(SessionOrigin::SubAgent(_)))
}

fn read_first_meta(path: &Path) -> Option<LineMeta> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    let mut first = String::new();
    std::io::BufReader::new(file).read_line(&mut first).ok()?;
    let line: RolloutLine = serde_json::from_str(first.trim()).ok()?;
    Some(line.into_meta())
}

/// Everything a list or picker needs for one file, read without replaying it.
/// `inspect_session` reads and JSON-parses every byte and then repairs pairing;
/// a picker facing dozens of megabyte-sized transcripts would pay that for all
/// of them before drawing its first frame. The digest stops at the first user
/// text: a row needs exactly that, its lineage and its file metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDigest {
    pub id: String,
    /// First user text, truncated. Empty when the session has none yet.
    pub title: String,
    pub origin: Option<SessionOrigin>,
    /// Last write = when the session was last active, the order a list wants.
    pub modified: SystemTime,
    pub bytes: u64,
    /// The file holds a conversation, not just the opening preamble.
    pub has_content: bool,
}

/// The list-row fields accumulated line by line, shared by the streaming
/// [`session_digest`] and the whole-file [`session_summary`].
#[derive(Default)]
struct DigestFold {
    title: String,
    origin: Option<SessionOrigin>,
    has_content: bool,
    messages: usize,
}

impl DigestFold {
    /// Fold one parsed line in; `first` marks the file's first line, whose
    /// envelope carries lineage.
    fn observe(&mut self, line: &RolloutLine, first: bool) {
        if first {
            self.origin = origin_of(line.meta());
        }
        match line {
            RolloutLine::Message { message, .. } => {
                self.has_content = true;
                self.messages = self.messages.saturating_add(1);
                if self.title.is_empty() {
                    // Wide enough for any terminal the picker will draw in; it
                    // truncates to the real width itself.
                    self.title = user_snippet(std::slice::from_ref(message), 200);
                }
            }
            RolloutLine::Compacted { replacement, .. }
            | RolloutLine::Repaired { replacement, .. } => {
                self.has_content = true;
                self.messages = replacement.len();
            }
            _ => {}
        }
    }

    fn has_row(&self) -> bool {
        self.has_content && !self.title.is_empty()
    }

    fn into_digest(self, id: String, modified: SystemTime, bytes: u64) -> SessionDigest {
        SessionDigest {
            id,
            title: self.title,
            origin: self.origin,
            modified,
            bytes,
            has_content: self.has_content,
        }
    }
}

pub fn session_digest(path: &Path) -> io::Result<SessionDigest> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    let mut fold = DigestFold::default();
    let mut reader = std::io::BufReader::new(file);
    let mut raw = Vec::new();
    let mut at_first_line = true;
    loop {
        raw.clear();
        if reader.read_until(b'\n', &mut raw)? == 0 {
            break;
        }
        // Lineage rides the first line only, and an unparseable line is skipped
        // rather than fatal — `parse_session` tolerates a torn tail the same
        // way, and a damaged session must still be listable. That includes a
        // torn multi-byte character: it is bytes, not `String`, so one bad
        // line cannot fail the whole digest and hide the session's lineage.
        let first = std::mem::take(&mut at_first_line);
        let Ok(text) = std::str::from_utf8(&raw) else {
            continue;
        };
        let Ok(line) = serde_json::from_str::<RolloutLine>(text.trim()) else {
            continue;
        };
        fold.observe(&line, first);
        if fold.has_row() {
            break;
        }
    }
    Ok(fold.into_digest(session_id_of(path), metadata.modified()?, metadata.len()))
}

/// The listing view: the same row as [`SessionDigest`] plus what `thread/list`
/// reports, after the same format/route/envelope validation a replay performs.
/// It scans the whole file because a compaction can replace the message count
/// and the last route sits anywhere before the end, but it never builds a
/// replayed history or runs pairing repair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub digest: SessionDigest,
    pub messages: usize,
    pub runtime: Option<SessionRuntime>,
    pub route: Option<ProviderRouteReceipt>,
}

pub fn session_summary(path: &Path) -> io::Result<SessionSummary> {
    let raw = std::fs::read(path)?;
    let metadata = std::fs::metadata(path)?;
    let (lines, intact_end) = intact_lines(&raw)?;
    if lines.is_empty() && intact_end != raw.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "session does not start with an intact line",
        ));
    }
    super::validate::validate_session_lines(&lines)?;

    let mut fold = DigestFold::default();
    let mut runtime = None;
    let mut route = None;
    for (index, line) in lines.iter().enumerate() {
        fold.observe(line, index == 0);
        match line {
            RolloutLine::Session { runtime: found, .. } => runtime = Some(found.clone()),
            RolloutLine::ProviderRouteInitial { receipt, .. }
            | RolloutLine::ProviderRouteChanged { receipt, .. } => {
                route = Some(receipt.clone());
            }
            _ => {}
        }
    }
    let messages = fold.messages;
    Ok(SessionSummary {
        digest: fold.into_digest(session_id_of(path), metadata.modified()?, metadata.len()),
        messages,
        runtime,
        route,
    })
}

/// Make the replayed history legal to send. Both directions, mirroring what
/// the live loop guarantees (cc's ensureToolResultPairing is also two-way):
/// a tool_result must answer a tool_use in the immediately preceding
/// assistant message — strays are dropped (a message stripped empty goes
/// entirely) — and every tool_use left unanswered gets an is_error result
/// saying which way the session died around it: `started` holds the calls
/// that got past their gates (plan 204), the only ones that may have acted.
fn repair_pairing(
    items: Vec<Message>,
    terminals: Vec<SnapshotTerminal>,
    started: &HashSet<String>,
) -> (Vec<Message>, Vec<SnapshotTerminal>, PairingRepair) {
    #[derive(Debug)]
    struct Entry {
        message: Message,
        origin: Option<usize>,
        inserted_after: Option<usize>,
    }

    let messages_before = items.len();
    // Reverse: drop tool_results that answer nothing while retaining the
    // original message index for terminal boundary remapping.
    let mut repaired: Vec<Entry> = Vec::with_capacity(items.len());
    let mut dropped_tool_results = 0;
    let mut duplicate_tool_results = 0;
    let mut dropped_messages = 0;
    for (index, mut msg) in items.into_iter().enumerate() {
        let prev_uses = repaired
            .last()
            .map(|entry| tool_use_ids(&entry.message))
            .unwrap_or_default();
        let mut answered_ids = HashSet::new();
        let before_blocks = msg.content.len();
        msg.content.retain(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => {
                if prev_uses.contains(tool_use_id) {
                    if answered_ids.insert(tool_use_id.clone()) {
                        true
                    } else {
                        duplicate_tool_results += 1;
                        false
                    }
                } else {
                    false
                }
            }
            _ => true,
        });
        dropped_tool_results += before_blocks - msg.content.len();
        if !msg.content.is_empty() {
            repaired.push(Entry {
                message: msg,
                origin: Some(index),
                inserted_after: None,
            });
        } else {
            dropped_messages += 1;
        }
    }

    // Forward: patch tool_uses left unanswered.
    let mut inserted_tool_results = 0;
    let mut i = 0;
    while i < repaired.len() {
        let uses = tool_use_ids(&repaired[i].message);
        if !uses.is_empty() {
            let answered: HashSet<String> = repaired
                .get(i + 1)
                .map(|next| {
                    next.message
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::ToolResult { tool_use_id, .. } => {
                                Some(tool_use_id.clone())
                            }
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let missing: Vec<ContentBlock> = repaired[i]
                .message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { id, .. } if !answered.contains(id) => {
                        Some(unfinished_result(id, started.contains(id)))
                    }
                    _ => None,
                })
                .collect();
            inserted_tool_results += missing.len();
            if !missing.is_empty() {
                let origin = repaired[i].origin;
                if answered.is_empty() {
                    repaired.insert(
                        i + 1,
                        Entry {
                            message: Message::tool_results(missing),
                            origin: None,
                            inserted_after: origin,
                        },
                    );
                } else {
                    // A partially written results message: complete it in
                    // place rather than splitting results across two messages.
                    repaired[i + 1].message.content.extend(missing);
                }
            }
        }
        i += 1;
    }

    let original_terminals = terminals.clone();
    let mut canonical_terminals = Vec::with_capacity(terminals.len());
    for terminal in terminals {
        let boundary = terminal.after_message;
        let after_message = repaired
            .iter()
            .filter(|entry| {
                entry.origin.is_some_and(|origin| origin < boundary)
                    || entry.inserted_after.is_some_and(|origin| origin < boundary)
            })
            .count();
        canonical_terminals.push(SnapshotTerminal {
            after_message,
            ..terminal
        });
    }
    let changed_messages = repaired
        .iter()
        .filter(|entry| entry.origin.is_none())
        .count()
        + dropped_messages;
    let messages: Vec<Message> = repaired.into_iter().map(|entry| entry.message).collect();
    let stats = PairingRepairStats {
        messages_before,
        messages_after: messages.len(),
        dropped_tool_results,
        duplicate_tool_results,
        dropped_messages,
        inserted_tool_results,
        changed_messages,
    };
    let changed = dropped_tool_results != 0
        || dropped_messages != 0
        || inserted_tool_results != 0
        || canonical_terminals != original_terminals;
    (
        messages,
        canonical_terminals,
        PairingRepair { stats, changed },
    )
}

/// What a crash left a call that never reported back. The two texts differ
/// in what they tell the model to do next: a call that never started can be
/// repeated as is; one that started may have acted, fully or partly, and the
/// state has to be checked before repeating it. Both halves of that second
/// instruction were measured against a real model (plan 204 §九): without
/// "check" it reran blind, without "finish only what remains" it checked,
/// saw the half-done work, and reran the whole call anyway. Only calls that may have
/// side effects are ever recorded as started — a read that died midway is
/// reported as not run, which is just as safe to act on.
fn unfinished_result(tool_use_id: &str, started: bool) -> ContentBlock {
    let content = if started {
        "interrupted: the session ended while this call was running. It may have taken \
         effect, fully or partly. Check the current state before repeating it. If it took \
         effect partly, finish only what remains instead of repeating it."
    } else {
        "not run: the session ended before this call started. Nothing happened; \
         calling it again is safe."
    };
    ContentBlock::ToolResult {
        tool_use_id: tool_use_id.into(),
        content: content.into(),
        is_error: true,
    }
}

fn tool_use_ids(message: &Message) -> HashSet<String> {
    if message.role != Role::Assistant {
        return HashSet::new();
    }
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

// ── sessions directory helpers ──────────────────────────────────────────
// Shared by every frontend that manages sessions (cli picker, server
// thread/start|resume|list), so they live next to the file format.

/// A new session's id, held by having created its file (empty) under that id.
#[derive(Debug)]
pub struct ClaimedSession {
    id: String,
    pub(super) path: PathBuf,
}

impl ClaimedSession {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Session ids are a UTC wall-clock timestamp, readable and sortable, plus a
/// random token. The timestamp alone was unique only within one directory,
/// while the server finds a thread by id across every project: two projects
/// opened in the same second shared an id, and a lookup could open the other
/// project's session. No directory scan closes that gap, because two processes
/// can both look before either creates its file.
///
/// Creating the file (`create_new`) is still what claims the id, so a claim
/// can never adopt or truncate an existing transcript.
pub fn claim_new_session(sessions_dir: &Path) -> io::Result<ClaimedSession> {
    claim_session_at(sessions_dir, &current_timestamp_id())
}

fn current_timestamp_id() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    crate::utc::timestamp_id(secs)
}

fn claim_session_at(sessions_dir: &Path, timestamp: &str) -> io::Result<ClaimedSession> {
    let (id, path, _) =
        crate::resource_id::create_file(sessions_dir, &format!("{timestamp}-"), ".jsonl")?;
    Ok(ClaimedSession { id, path })
}

pub fn session_path(sessions_dir: &Path, id: &str) -> PathBuf {
    sessions_dir.join(format!("{id}.jsonl"))
}

/// The character set a session id may use. Every id kloop mints already fits —
/// new sessions are `YYYYMMDD-HHMMSS-<token>`, forks `YYYYMMDD-HHMMSS-fork-<token>`,
/// sub-agent transcripts append `-agent-*` — so this rejects
/// nothing kloop produces.
///
/// The rule it replaced asked only about path traversal (no `/`, no `..`, no
/// control characters), which left non-ASCII ids accepted. That was never
/// reachable into a wrong session — the ids kloop mints are all ASCII, and a
/// pure-ASCII name has no non-ASCII Unicode-canonical equivalent, so a
/// non-ASCII id could not collide with one on a normalizing filesystem — but
/// "no caller happens to produce one" is a weaker guarantee than "none is
/// accepted", and it was the only guarantee downstream had. Consumers now get
/// an id that is safe as a filename *and* as an HTTP header value, a log field,
/// and a wire token, instead of each re-deriving that for itself (the gateway
/// session header in `provider/src/anthropic.rs` had to).
///
/// The leading-dot rule subsumes `.` and `..`; the charset subsumes separators
/// and control characters, so the old path-component check is implied.
fn session_id_is_safe(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

pub fn validate_session_id(id: &str) -> io::Result<()> {
    if !session_id_is_safe(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "session id must be ASCII letters, digits, '.', '-' or '_', and cannot start with '.'",
        ));
    }
    Ok(())
}

/// The path `id` names in `sessions_dir`, whether or not it exists yet.
///
/// An existing file must be spelled exactly like `id`. A case-insensitive
/// filesystem opens the same transcript for another casing, but everything
/// bound to the session compares ids as strings: the session would open while
/// its scheduled jobs silently stayed behind under the real id.
pub fn checked_session_path(sessions_dir: &Path, id: &str) -> io::Result<PathBuf> {
    validate_session_id(id)?;
    let path = session_path(sessions_dir, id);
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return Ok(path);
    };
    if !metadata.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "session path is not a regular file",
        ));
    }
    if let Some(actual) = other_casing_on_disk(sessions_dir, id)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("session ids are case-sensitive; did you mean '{actual}'?"),
        ));
    }
    Ok(path)
}

/// The id on disk when it differs from `id` only in ASCII case and no file is
/// spelled exactly like `id`.
fn other_casing_on_disk(sessions_dir: &Path, id: &str) -> io::Result<Option<String>> {
    let wanted = format!("{id}.jsonl");
    let mut other = None;
    for entry in std::fs::read_dir(sessions_dir)? {
        let name = entry?.file_name();
        if name == wanted.as_str() {
            return Ok(None);
        }
        if name.eq_ignore_ascii_case(&wanted) {
            other = Some(session_id_of(Path::new(&name)));
        }
    }
    Ok(other)
}

/// All session files, most recently modified first (modified = last active,
/// which is what "continue the latest" should pick up).
pub fn sessions_by_recency(sessions_dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(sessions_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|file_type| file_type.is_file()))
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    files.into_iter().map(|(_, path)| path).collect()
}

pub fn session_id_of(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session")
        .to_string()
}

/// First user text in a session, truncated — the human-readable label for
/// session lists.
pub fn first_user_snippet(messages: &[Message]) -> String {
    user_snippet(messages, 60)
}

/// The cap is the caller's: a one-line stdout listing wants a short label,
/// while the picker truncates to the terminal's width and would rather have
/// the room.
fn user_snippet(messages: &[Message], max_chars: usize) -> String {
    for message in messages {
        if message.role != Role::User {
            continue;
        }
        for block in &message.content {
            if let ContentBlock::Text { text } = block {
                return kloop_protocol::clip_chars(text, max_chars, "…").replace('\n', " ");
            }
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::super::{SessionRuntime, TurnError, TurnTerminal};
    use super::*;
    use kloop_protocol::{AssistantOutcome, IncompleteReason};
    use kloop_provider::ProviderFailure;
    use serde_json::{Value, json};

    #[test]
    fn user_snippet_flattens_newlines_and_marks_truncation() {
        let messages = vec![Message::user_text("ab\ncd\nef")];
        assert_eq!(user_snippet(&messages, 4), "ab c…");
        assert_eq!(user_snippet(&messages, 8), "ab cd ef");
    }

    #[test]
    fn a_live_session_can_be_inspected_but_cannot_get_a_second_writer() {
        let dir =
            std::env::temp_dir().join(crate::resource_id::fresh("kloop-session-lease-").unwrap());
        let path = dir.join("session.jsonl");
        let mut writer = Rollout::new(path.clone());
        let message = Message::user_text("owned by the first writer");
        writer.append_message(&message).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            inspect_session(&path)
                .unwrap()
                .snapshot()
                .messages
                .as_slice(),
            std::slice::from_ref(&message)
        );
        assert!(resume_session(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        #[cfg(not(windows))]
        assert!(
            !path.with_extension("lock").exists(),
            "the lease is the transcript, not a sidecar"
        );
        drop(writer);
        let resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.messages(), [message]);
        drop(resumed);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Resuming a path that is not there is an error and must not leave a
    /// newly created empty transcript (the lease is the transcript itself).
    #[test]
    fn resuming_a_missing_session_creates_nothing() {
        let path = temp_file("missing-resume");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(resume_session(&path).is_err());
        assert!(!path.exists());
        cleanup(&path);
    }

    #[test]
    fn resume_continues_the_id_chain() {
        let path = temp_file("chain");
        let mut rollout = Rollout::new(path.clone());
        rollout.append_message(&Message::user_text("one")).unwrap();
        rollout.append_message(&Message::user_text("two")).unwrap();
        drop(rollout);

        let mut resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.messages().len(), 2);
        resumed
            .rollout
            .append_message(&Message::user_text("three"))
            .unwrap();

        let lines = raw_lines(&path);
        assert_eq!(lines[2]["id"], "session#3", "seq continues, no collision");
        assert_eq!(lines[2]["parent"], "session#2", "chain links across runs");
        cleanup(&path);
    }

    /// Plan 200: stubs ride beside the conversation, never in it; a compacted
    /// marker voids those before it, and a fork keeps those it copies.
    #[test]
    fn request_stubs_replay_beside_the_messages_until_a_compaction() {
        let path = temp_file("request-stubs");
        let stub = |id: &str| FrozenStub {
            tool_use_id: id.into(),
            stub: format!("[stub of {id}]"),
            saved_tokens: 7,
            recall: None,
        };
        let mut rollout = Rollout::new(path.clone());
        let conversation = vec![
            Message::user_text("go"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![tool_result("t1")]),
        ];
        for message in &conversation {
            rollout.append_message(message).unwrap();
        }
        rollout.append_request_stub(&stub("t1")).unwrap();
        rollout.append_message(&Message::user_text("next")).unwrap();
        let stub_seq = raw_lines(&path)
            .iter()
            .find(|line| line["type"] == "request_stub")
            .and_then(|line| line["id"].as_str()?.rsplit_once('#')?.1.parse().ok())
            .unwrap();

        drop(rollout);
        let resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.request_stubs, vec![stub("t1")]);
        let mut with_next = conversation.clone();
        with_next.push(Message::user_text("next"));
        assert_eq!(resumed.messages(), with_next);
        drop(resumed);

        let sessions = path.with_extension("forks");
        let fork = fork_session(&path, Some(stub_seq), &sessions).unwrap();
        let forked = resume_session(&fork).unwrap();
        assert_eq!(forked.request_stubs, vec![stub("t1")]);
        assert_eq!(forked.messages(), conversation);
        drop(forked);

        let mut rollout = resume_session(&path).unwrap().rollout;
        rollout
            .append_compacted(&[Message::user_text("[summary]")])
            .unwrap();
        rollout.append_request_stub(&stub("t2")).unwrap();
        drop(rollout);
        assert_eq!(
            resume_session(&path).unwrap().request_stubs,
            vec![stub("t2")]
        );
        cleanup(&path);
        let _ = std::fs::remove_dir_all(sessions);
    }

    /// Plan 334: the last `goal` line is the goal. What its judge had read is
    /// counted in messages, so whatever rewrites the messages voids the count.
    #[test]
    fn a_goal_replays_with_what_was_judged_and_a_fork_has_none() {
        let path = temp_file("goal-lines");
        let goal = |turns, judged| GoalRecord {
            spec: crate::goal::GoalSpec {
                objective: "go".into(),
                check: None,
                max_turns: Some(9),
            },
            paused: None,
            turns,
            last: Some("more to do".into()),
            judged,
        };
        let replayed = || {
            let resumed = resume_session(&path).unwrap();
            (resumed.goal, resumed.judged_items)
        };
        let mut rollout = Rollout::new(path.clone());
        let say = |rollout: &mut Rollout, text: &str| {
            rollout.append_message(&Message::user_text(text)).unwrap();
        };
        say(&mut rollout, "one");
        rollout.append_goal(Some(goal(1, true))).unwrap();
        say(&mut rollout, "two");
        rollout.append_goal(Some(goal(2, false))).unwrap();
        drop(rollout);
        assert_eq!(replayed(), (Some(goal(2, false)), 1));

        let sessions = path.with_extension("forks");
        let fork = fork_session(&path, None, &sessions).unwrap();
        let forked = resume_session(&fork).unwrap();
        assert_eq!((forked.goal, forked.snapshot.messages.len()), (None, 2));

        let mut rollout = resume_session(&path).unwrap().rollout;
        rollout
            .append_compacted(&[Message::user_text("[summary]")])
            .unwrap();
        drop(rollout);
        assert_eq!(replayed(), (Some(goal(2, false)), 0));

        // An unanswered call is repaired on the way in, which writes a line
        // that replaces the messages: both readings have to agree.
        let mut rollout = resume_session(&path).unwrap().rollout;
        rollout
            .append_message(&Message::assistant(vec![tool_use("t1")]))
            .unwrap();
        rollout.append_goal(Some(goal(3, true))).unwrap();
        drop(rollout);
        assert_eq!(replayed(), (Some(goal(3, true)), 0));
        assert_eq!(replayed(), (Some(goal(3, true)), 0));

        let mut rollout = resume_session(&path).unwrap().rollout;
        rollout.append_goal(None).unwrap();
        drop(rollout);
        assert_eq!(replayed().0, None);
        cleanup(&path);
        let _ = std::fs::remove_dir_all(sessions);
    }

    #[test]
    fn orphaned_tool_use_that_never_started_gets_not_run() {
        let path = temp_file("orphan");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("do it"))
            .unwrap();
        // Killed after the assistant message, before any results landed.
        rollout
            .append_message(&Message::assistant(vec![tool_use("t1")]))
            .unwrap();

        let loaded = load_session(&path).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(
            loaded[2],
            Message::tool_results(vec![unfinished_result("t1", false)])
        );
        cleanup(&path);
    }

    #[test]
    fn partially_answered_tool_uses_are_completed_in_place() {
        let path = temp_file("partial");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::assistant(vec![tool_use("t1"), tool_use("t2")]))
            .unwrap();
        rollout
            .append_message(&Message::tool_results(vec![tool_result("t1")]))
            .unwrap();

        let loaded = load_session(&path).unwrap();
        assert_eq!(loaded.len(), 2, "no extra message inserted");
        assert_eq!(
            loaded[1],
            Message::tool_results(vec![tool_result("t1"), unfinished_result("t2", false),])
        );
        cleanup(&path);
    }

    #[test]
    fn stray_tool_result_is_stripped() {
        let path = temp_file("stray");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("start"))
            .unwrap();
        // A results message answering nothing (e.g. its tool_use line was
        // lost to a torn write): the whole message must go.
        rollout
            .append_message(&Message::tool_results(vec![tool_result("ghost")]))
            .unwrap();
        rollout
            .append_message(&Message::assistant(vec![ContentBlock::Text {
                text: "hi".into(),
            }]))
            .unwrap();

        assert_eq!(
            load_session(&path).unwrap(),
            vec![
                Message::user_text("start"),
                Message::assistant(vec![ContentBlock::Text { text: "hi".into() }]),
            ]
        );
        cleanup(&path);
    }

    #[test]
    fn mixed_stray_and_valid_results_repair_both_ways() {
        let path = temp_file("mixed");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::assistant(vec![tool_use("t1"), tool_use("t2")]))
            .unwrap();
        // t1 answered, "ghost" answers nothing, t2 left unanswered.
        rollout
            .append_message(&Message::tool_results(vec![
                tool_result("t1"),
                tool_result("ghost"),
            ]))
            .unwrap();

        let loaded = load_session(&path).unwrap();
        assert_eq!(
            loaded[1],
            Message::tool_results(vec![tool_result("t1"), unfinished_result("t2", false),]),
            "ghost dropped, t2 patched, t1 kept"
        );
        cleanup(&path);
    }

    /// Plan 204: a round of three side-effecting calls, killed while the
    /// second ran. Results are recorded for the round as a whole, so the
    /// first — which finished — has none either; what tells the three apart
    /// is only which ones got as far as starting.
    #[test]
    fn a_crash_mid_round_tells_started_calls_from_ones_that_never_ran() {
        let dir = temp_file("started").parent().unwrap().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("session.jsonl");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("do three things"))
            .unwrap();
        let assistant = Message::assistant(vec![tool_use("w1"), tool_use("w2"), tool_use("w3")]);
        rollout.append_message(&assistant).unwrap();
        rollout.append_tool_started("w1").unwrap();
        rollout.append_tool_started("w2").unwrap();
        drop(rollout);

        let expected = vec![
            Message::user_text("do three things"),
            assistant,
            Message::tool_results(vec![
                unfinished_result("w1", true),
                unfinished_result("w2", true),
                unfinished_result("w3", false),
            ]),
        ];
        assert_eq!(
            expected[2].content[0],
            ContentBlock::ToolResult {
                tool_use_id: "w1".into(),
                content: "interrupted: the session ended while this call was running. It may \
                          have taken effect, fully or partly. Check the current state before \
                          repeating it. If it took effect partly, finish only what remains \
                          instead of repeating it."
                    .into(),
                is_error: true,
            }
        );
        assert_eq!(
            expected[2].content[2],
            ContentBlock::ToolResult {
                tool_use_id: "w3".into(),
                content: "not run: the session ended before this call started. Nothing \
                          happened; calling it again is safe."
                    .into(),
                is_error: true,
            }
        );

        // A fork copies the started lines with the prefix, so its own resume
        // repairs the same way.
        let fork = fork_session(&path, None, &dir).unwrap();
        assert_eq!(resume_session(&fork).unwrap().messages(), expected, "fork");

        assert_eq!(
            resume_session(&path).unwrap().messages(),
            expected,
            "resume"
        );
        // The repair marker persisted by that resume carries the texts; a
        // second resume reads them back instead of repairing again.
        assert_eq!(resume_session(&path).unwrap().messages(), expected, "again");
        let kinds: Vec<Value> = raw_lines(&path)
            .into_iter()
            .map(|line| line["type"].clone())
            .collect();
        assert_eq!(
            kinds,
            vec![
                json!("provider_route_initial"),
                json!("message"),
                json!("message"),
                json!("tool_started"),
                json!("tool_started"),
                json!("repaired"),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The full resume story over the agent loop: a persisted turn, a process
    /// restart (drop + reload), and a second turn appending to the same file.
    #[tokio::test]
    async fn agent_turn_resumes_across_a_restart() {
        use crate::agent::{EndReason, Ui, run_turn};
        use crate::history::History;
        use kloop_provider::Provider;
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        struct NullUi;
        impl Ui for NullUi {
            fn emit(&self, _: &crate::event::Event) {}
        }
        let cfg_with = |provider: Provider, dir: &Path| {
            crate::tools::testutil::TestConfig::new("rollout-restart")
                .provider(provider)
                .dirs(dir)
                .build()
        };
        let path = temp_file("restart");
        let dir = path.parent().unwrap().to_path_buf();
        let ui: Arc<dyn Ui> = Arc::new(NullUi);

        // First run: one completed turn, then the process "exits" (drop).
        let cfg = cfg_with(
            Provider::mock(vec![vec![kloop_protocol::AssistantBlock::Text {
                text: "noted: the magic word is kumquat".into(),
            }]]),
            &dir,
        );
        let mut history = History::new(dir.clone());
        history.attach_rollout(Rollout::new(path.clone()));
        history.record(Message::user_text("remember the magic word: kumquat"));
        let outcome = run_turn(&cfg, &mut history, &ui, &CancellationToken::new(), 0).await;
        assert_eq!(outcome.reason, EndReason::Completed);
        let before_restart = history.messages().to_vec();
        drop(history);

        // Second run: resume from disk and continue the conversation.
        let resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.messages(), before_restart);
        let cfg = cfg_with(
            Provider::mock(vec![vec![kloop_protocol::AssistantBlock::Text {
                text: "it was kumquat".into(),
            }]]),
            &dir,
        );
        let mut history = History::resume(dir.clone(), resumed);
        history.record(Message::user_text("what was the magic word?"));
        let outcome = run_turn(&cfg, &mut history, &ui, &CancellationToken::new(), 0).await;
        assert_eq!(outcome.reason, EndReason::Completed);
        assert_eq!(outcome.final_text, "it was kumquat");
        // The file now replays to the full two-run conversation.
        assert_eq!(load_session(&path).unwrap(), history.messages());
        assert_eq!(history.messages().len(), 4);
        cleanup(&path);
    }

    /// Six lines with one tool exchange: legal cuts are #4 (next line opens
    /// a user turn) and #6 (end).
    fn seed_forkable(path: &Path) -> Vec<Message> {
        let messages = vec![
            Message::user_text("one"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![tool_result("t1")]),
            Message::assistant(vec![ContentBlock::Text {
                text: "done".into(),
            }]),
            Message::user_text("two"),
            Message::assistant(vec![ContentBlock::Text { text: "bye".into() }]),
        ];
        let mut rollout = Rollout::new(path.to_path_buf());
        for m in &messages {
            rollout.append_message(m).unwrap();
        }
        messages
    }

    #[test]
    fn fork_copies_prefix_and_branches_diverge_independently() {
        let path = temp_file("fork");
        let dir = path.parent().unwrap().to_path_buf();
        let messages = seed_forkable(&path);

        let fork_path = fork_session(&path, Some(5), &dir).unwrap();
        let fork_stem = session_id_of(&fork_path);
        assert_ne!(fork_stem, "session");
        assert_eq!(load_session(&fork_path).unwrap(), messages[..4].to_vec());
        assert_eq!(fork_origin(&fork_path).unwrap(), "session#5");
        assert_eq!(fork_origin(&path), None, "fresh session has no origin");

        // Re-enveloped chain: new stem, seq from 1, first parent crosses
        // files, timestamps preserved from the source lines.
        let src_lines = raw_lines(&path);
        let lines = raw_lines(&fork_path);
        assert_eq!(lines.len(), 5);
        // The renumbered prefix carries the version on the fork's own first
        // line, not on whichever copied line happened to hold it.
        assert_eq!(lines[0]["format_version"], SESSION_FORMAT_VERSION);
        for line in &lines[1..] {
            assert_eq!(line.get("format_version"), None, "{line}");
        }
        assert_eq!(lines[0]["id"], format!("{fork_stem}#1"));
        assert_eq!(lines[0]["parent"], "session#5");
        assert_eq!(lines[1]["id"], format!("{fork_stem}#2"));
        assert_eq!(lines[1]["parent"], format!("{fork_stem}#1"));
        for (line, src) in lines.iter().zip(&src_lines) {
            assert_eq!(line["ts"], src["ts"], "history keeps its original time");
        }

        // Both branches keep appending without seeing each other.
        let mut fork_rollout = resume_session(&fork_path).unwrap().rollout;
        fork_rollout
            .append_message(&Message::user_text("fork branch"))
            .unwrap();
        let mut src_rollout = resume_session(&path).unwrap().rollout;
        src_rollout
            .append_message(&Message::user_text("main branch"))
            .unwrap();
        let mut fork_expected = messages[..4].to_vec();
        fork_expected.push(Message::user_text("fork branch"));
        assert_eq!(load_session(&fork_path).unwrap(), fork_expected);
        let mut src_expected = messages;
        src_expected.push(Message::user_text("main branch"));
        assert_eq!(load_session(&path).unwrap(), src_expected);
        let appended = raw_lines(&fork_path);
        assert_eq!(appended[5]["id"], format!("{fork_stem}#6"));
        assert_eq!(appended[5]["parent"], format!("{fork_stem}#5"));
        cleanup(&path);
    }

    #[test]
    fn fork_inherits_only_usage_lines_before_the_cut() {
        let path = temp_file("fork-usage");
        let dir = path.parent().unwrap().to_path_buf();
        let mut rollout = Rollout::new(path.clone());
        rollout.append_message(&Message::user_text("one")).unwrap();
        rollout
            .append_provider_usage(&usage_record("primary", 10))
            .unwrap();
        rollout
            .append_message(&Message::assistant(vec![ContentBlock::Text {
                text: "done".into(),
            }]))
            .unwrap();
        rollout.append_message(&Message::user_text("two")).unwrap();
        rollout
            .append_provider_usage(&usage_record("fallback", 20))
            .unwrap();
        rollout
            .append_message(&Message::assistant(vec![ContentBlock::Text {
                text: "bye".into(),
            }]))
            .unwrap();

        let fork_path = fork_session(&path, Some(4), &dir).unwrap();
        drop(rollout);
        let forked = resume_session(&fork_path).unwrap();
        assert_eq!(
            forked.provider_usage.records(),
            &[usage_record("primary", 10)]
        );
        assert_eq!(
            resume_session(&path).unwrap().provider_usage.records(),
            &[usage_record("primary", 10), usage_record("fallback", 20),]
        );
        drop(forked);
        let fork_of_fork = fork_session(&fork_path, None, &dir).unwrap();
        assert_eq!(
            resume_session(&fork_of_fork)
                .unwrap()
                .provider_usage
                .records(),
            &[usage_record("primary", 10)]
        );
        cleanup(&path);
    }

    #[test]
    fn fork_without_cut_copies_the_whole_session() {
        let path = temp_file("forkend");
        let dir = path.parent().unwrap().to_path_buf();
        let messages = seed_forkable(&path);
        let fork_path = fork_session(&path, None, &dir).unwrap();
        assert_eq!(load_session(&fork_path).unwrap(), messages);
        assert_eq!(fork_origin(&fork_path).unwrap(), "session#7");
        cleanup(&path);
    }

    #[test]
    fn illegal_cuts_are_rejected_with_nearby_legal_points() {
        let path = temp_file("forkbad");
        let dir = path.parent().unwrap().to_path_buf();
        seed_forkable(&path);
        // #2 would split the t1 tool exchange.
        let err = fork_session(&path, Some(3), &dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let msg = err.to_string();
        assert!(msg.contains("#5") && msg.contains("end = #7"), "{msg}");
        // Past the end of the file.
        assert!(fork_session(&path, Some(99), &dir).is_err());
        // Nothing to fork at all.
        let empty = dir.join("empty.jsonl");
        std::fs::write(&empty, "").unwrap();
        assert!(fork_session(&empty, None, &dir).is_err());
        cleanup(&path);
    }

    #[test]
    fn fork_across_a_compacted_marker_replays_each_side() {
        let path = temp_file("forkcompact");
        let dir = path.parent().unwrap().to_path_buf();
        let mut rollout = Rollout::new(path.clone());
        let assistant_text =
            |t: &str| Message::assistant(vec![ContentBlock::Text { text: t.into() }]);
        let pre = vec![Message::user_text("a"), assistant_text("b")];
        for m in &pre {
            rollout.append_message(m).unwrap();
        }
        rollout.append_message(&Message::user_text("c")).unwrap();
        rollout.append_message(&assistant_text("d")).unwrap();
        let replacement = vec![Message::user_text("[summary]")];
        rollout.append_compacted(&replacement).unwrap(); // #5
        rollout.append_message(&Message::user_text("e")).unwrap();

        // Cutting at the marker keeps it: the fork replays the replacement.
        let at_marker = fork_session(&path, Some(6), &dir).unwrap();
        assert_eq!(load_session(&at_marker).unwrap(), replacement);
        // Cutting before compaction forks the raw history the marker later
        // superseded — those lines never left the file.
        let before = fork_session(&path, Some(3), &dir).unwrap();
        assert_eq!(load_session(&before).unwrap(), pre);
        // The line just before the marker is not a legal cut (its successor
        // is the marker, not a user turn).
        assert!(fork_session(&path, Some(5), &dir).is_err());
        cleanup(&path);
    }

    #[test]
    fn fork_of_a_fork_points_at_the_middle_file() {
        let path = temp_file("forkfork");
        let dir = path.parent().unwrap().to_path_buf();
        seed_forkable(&path);
        let first = fork_session(&path, Some(5), &dir).unwrap();
        let second = fork_session(&first, None, &dir).unwrap();
        let first_stem = session_id_of(&first);
        assert_eq!(fork_origin(&second).unwrap(), format!("{first_stem}#5"));
        assert_eq!(
            load_session(&second).unwrap(),
            load_session(&first).unwrap()
        );
        cleanup(&path);
    }

    #[test]
    fn fork_points_list_turn_boundaries_with_previews() {
        let path = temp_file("forkpoints");
        seed_forkable(&path);
        // seed_forkable's legal cuts are {4, 6}; #6 is the tip (a no-op rewind)
        // so only #4 remains, previewed by the turn it drops (user "two").
        assert_eq!(
            fork_points(&path).unwrap(),
            vec![ForkPoint {
                seq: 5,
                preview: "two".into(),
            }]
        );
        // Every offered seq is one fork accepts.
        for point in fork_points(&path).unwrap() {
            let dir = path.parent().unwrap();
            assert!(fork_session(&path, Some(point.seq), dir).is_ok());
        }
        cleanup(&path);
    }

    #[test]
    fn fork_points_strip_steering_framing_and_skip_the_tip() {
        let path = temp_file("forkpointsteer");
        let mut rollout = Rollout::new(path.clone());
        for m in [
            Message::user_text("start"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![tool_result("t1")]),
            // A mid-turn steer is a user message with no tool_result block, so
            // it opens a turn the picker can rewind to — shown by its own words.
            Message::user_text(format!("{STEERING_PREFIX}\nmid-turn nudge")),
            Message::assistant(vec![ContentBlock::Text { text: "ok".into() }]),
        ] {
            rollout.append_message(&m).unwrap();
        }
        assert_eq!(
            fork_points(&path).unwrap(),
            vec![ForkPoint {
                seq: 4,
                preview: "mid-turn nudge".into(),
            }]
        );
        cleanup(&path);
    }

    #[test]
    fn fork_points_of_a_single_turn_session_is_empty() {
        let path = temp_file("forkpointsone");
        let mut rollout = Rollout::new(path.clone());
        rollout.append_message(&Message::user_text("only")).unwrap();
        rollout
            .append_message(&Message::assistant(vec![ContentBlock::Text {
                text: "hi".into(),
            }]))
            .unwrap();
        assert!(fork_points(&path).unwrap().is_empty());
        cleanup(&path);
    }

    /// A rewind's summary opens its branch but is not a turn: the user's next
    /// message is, so rewinding there keeps the summary, and the picker shows
    /// what the user said rather than the summary's framing.
    #[test]
    fn a_branch_summary_is_not_a_turn_the_picker_offers() {
        let path = temp_file("forkpointsbranch");
        let mut rollout = Rollout::new(path.clone());
        for m in [
            Message::user_text("start"),
            Message::assistant(vec![ContentBlock::Text { text: "ok".into() }]),
            Message::injected(Injected::BranchSummary, "[rewound] what was learned"),
            Message::user_text("a different way"),
            Message::assistant(vec![ContentBlock::Text {
                text: "done".into(),
            }]),
        ] {
            rollout.append_message(&m).unwrap();
        }
        assert_eq!(
            fork_points(&path).unwrap(),
            vec![ForkPoint {
                seq: 4,
                preview: "a different way".into(),
            }]
        );
        cleanup(&path);
    }

    #[test]
    fn forked_branches_share_the_offload_dir_without_clobbering() {
        use crate::history::History;
        let path = temp_file("forkoffload");
        let dir = path.parent().unwrap().to_path_buf();
        seed_forkable(&path);
        let fork_path = fork_session(&path, Some(5), &dir).unwrap();

        // Resume both branches against the shared offload dir and spill from
        // each: exclusive creation must preserve both branches’ output.
        let spill_from = |session: &Path| {
            let resumed = resume_session(session).unwrap();
            let mut history = History::resume(dir.clone(), resumed);
            history.record(Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "big".into(),
                content: "x".repeat(crate::history::OFFLOAD_CAP_CHARS + 1_000).into(),
                is_error: false,
            }]));
            let ContentBlock::ToolResult { content, .. } =
                &history.messages().last().unwrap().content[0]
            else {
                panic!("expected tool result");
            };
            let content = content.as_text();
            // The id lives only in the path the pointer names now.
            let start = content.find("off-").expect("pointer names the file");
            content[start..].split_once(".txt").unwrap().0.to_string()
        };
        let main_id = spill_from(&path);
        let fork_id = spill_from(&fork_path);
        assert_ne!(main_id, fork_id);
        assert!(dir.join(format!("{main_id}.txt")).exists());
        assert!(dir.join(format!("{fork_id}.txt")).exists());
        cleanup(&path);
    }

    /// The lightweight digest stops at the first user line: a picker only needs
    /// the title, lineage and file metadata. Anything later (including a torn
    /// tail) is not this function's concern.
    #[test]
    fn session_digest_stops_at_the_first_user_line() {
        use std::io::Write as _;

        let path = temp_file("digest");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("review the picker"))
            .unwrap();
        rollout
            .append_message(&Message::assistant(vec![ContentBlock::Text {
                text: "on it".into(),
            }]))
            .unwrap();
        rollout
            .append_message(&Message::user_text("a later prompt"))
            .unwrap();
        drop(rollout);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(b"{\"type\": \"mess").unwrap();
        drop(file);

        let digest = session_digest(&path).unwrap();
        assert_eq!(digest.id, "session");
        assert_eq!(digest.title, "review the picker");
        assert_eq!(digest.origin, None);
        assert!(digest.has_content);
        assert_eq!(digest.bytes, std::fs::metadata(&path).unwrap().len());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A file holding only its preamble replays as an empty conversation, and
    /// the digest says so without a title to show for it.
    #[test]
    fn session_digest_marks_a_preamble_only_file_as_empty() {
        let path = temp_file("digest-shell");
        // A writer that never gets past the preamble removes the file on drop;
        // a hard kill does not, and that is the file this covers.
        std::mem::forget(Rollout::new(path.clone()));

        let digest = session_digest(&path).unwrap();
        assert!(!digest.has_content);
        assert_eq!(digest.title, "");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Lineage rides the first line, so the digest reads it for free — that is
    /// what keeps sub-agent transcripts out of the picker without a second pass
    /// over every file.
    #[test]
    fn session_digest_carries_lineage() {
        let path = temp_file("digest-fork");
        let dir = path.parent().unwrap().to_path_buf();
        seed_forkable(&path);
        let fork = fork_session(&path, Some(5), &dir).unwrap();

        let digest = session_digest(&fork).unwrap();
        assert!(matches!(digest.origin, Some(SessionOrigin::Fork(_))));
        assert_eq!(digest.title, "one");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A list row needs more than the title: the message count, runtime cwd and
    /// last route come from the validated summary. A compaction replaces the
    /// count exactly as replay would.
    #[test]
    fn session_summary_counts_messages_and_keeps_runtime_and_route() {
        let path = temp_file("digest-shape");
        let mut rollout = Rollout::new_with_runtime(
            path.clone(),
            SessionRuntime {
                cwd: "/work".into(),
            },
        )
        .unwrap();
        rollout.append_message(&Message::user_text("one")).unwrap();
        rollout.append_message(&Message::user_text("two")).unwrap();

        let summary = session_summary(&path).unwrap();
        assert_eq!(summary.messages, 2);
        assert_eq!(
            summary.runtime.as_ref().map(|runtime| runtime.cwd.as_str()),
            Some("/work")
        );
        assert!(summary.route.is_some());

        rollout
            .append_compacted(&[Message::user_text("the summary")])
            .unwrap();
        let summary = session_summary(&path).unwrap();
        assert_eq!(summary.messages, 1);
        assert_eq!(summary.digest.title, "one");
        drop(rollout);
        cleanup(&path);
    }

    /// A non-empty file whose opening line is unreadable is not a session; a
    /// list must skip it instead of handing the client an id that only fails
    /// on resume. The summary also keeps the format-version check a replay
    /// makes, so an unsupported version never becomes a live-looking row.
    #[test]
    fn session_summary_rejects_invalid_sessions() {
        let path = temp_file("digest-no-runtime");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"type":"session","id":"session#1","ts":0}"#.to_string() + "\n",
        )
        .unwrap();
        let error = session_summary(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        // A readable opening line without a runtime (old fixture sessions) is
        // still listable.
        let fixture = temp_file("digest-route-only");
        std::mem::forget(Rollout::new(fixture.clone()));
        let summary = session_summary(&fixture).unwrap();
        assert!(summary.runtime.is_none());
        assert!(summary.route.is_some());

        // The same file claiming a future format version must be refused.
        let future = temp_file("digest-future-format");
        std::fs::create_dir_all(future.parent().unwrap()).unwrap();
        let raw = std::fs::read(&fixture).unwrap();
        let raw = String::from_utf8(raw).unwrap().replacen(
            "\"format_version\":1",
            "\"format_version\":2",
            1,
        );
        std::fs::write(&future, raw).unwrap();
        assert!(session_summary(&future).is_err());

        cleanup(&path);
        cleanup(&fixture);
        cleanup(&future);
    }

    /// One line that is not UTF-8 — a torn multi-byte character, a stray
    /// byte — must not fail the whole digest and turn the row into an
    /// `origin: None, modified: EPOCH` error row: the picker would stop
    /// filtering a sub-agent transcript and `--list-sessions` would lose the
    /// title it could still read.
    #[test]
    fn session_digest_skips_a_non_utf8_line_and_keeps_reading() {
        let path = temp_file("digest-bad-line");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            [
                // Lineage rides the first line and survives the damage below.
                br#"{"type":"session","id":"session#1","ts":0,"format_version":1,"subagent_of":"parent#1","runtime":{"cwd":"/work"}}"#.as_slice(),
                b"\n",
                b"\xff\xfe torn\n",
                br#"{"type":"message","id":"session#3","parent":"session#2","ts":0,"role":"user","content":[{"type":"text","text":"resume me"}]}"#.as_slice(),
                b"\n",
            ]
            .concat(),
        )
        .unwrap();

        let digest = session_digest(&path).unwrap();
        assert_eq!(
            digest.origin,
            Some(SessionOrigin::SubAgent("parent#1".into()))
        );
        assert_eq!(digest.title, "resume me");
        assert!(digest.has_content);
        cleanup(&path);
    }

    /// A writer killed between its runtime line and the first turn's initial
    /// route leaves a file with a runtime and no route timeline. It holds no
    /// conversation, so it is an empty session rather than a corrupt one:
    /// listing and resuming both work, and the first turn opens the route.
    #[test]
    fn a_preamble_only_file_without_a_route_is_readable_and_resumable() {
        let path = temp_file("pending-route");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","id":"session#1","ts":0,"format_version":1,"runtime":{"cwd":"/work"}}"#,
                "\n"
            ),
        )
        .unwrap();

        let snapshot = load_session_snapshot(&path).unwrap();
        assert!(snapshot.messages.is_empty());
        assert!(snapshot.provider_routes.is_empty());
        assert_eq!(snapshot.runtime.unwrap().cwd, "/work");

        let resumed = resume_session(&path).unwrap();
        assert!(resumed.messages().is_empty());
        assert!(resumed.snapshot.provider_routes.is_empty());
        drop(resumed);
        cleanup(&path);
    }

    /// Resume takes the writer lease first and reads the transcript once. The
    /// old path read it, locked, then read it again — paying for the whole
    /// parse twice and racing the second read against a writer that could
    /// have appended in between.
    #[test]
    fn resume_reads_the_transcript_once() {
        let path = temp_file("resume-once");
        let mut rollout = Rollout::new(path.clone());
        rollout.append_message(&Message::user_text("one")).unwrap();
        drop(rollout);
        // Ignore anything the setup itself read.
        read_probe::take(&path);

        let resumed = resume_session(&path).unwrap();
        assert_eq!(read_probe::take(&path), 1);
        drop(resumed);
        cleanup(&path);
    }

    #[test]
    fn session_origin_distinguishes_fork_subagent_and_fresh() {
        let path = temp_file("origin");
        let dir = path.parent().unwrap().to_path_buf();
        seed_forkable(&path);

        // A fresh top-level session has no origin and is not a sub-agent.
        assert_eq!(session_origin(&path), None);
        assert!(!is_subagent_session(&path));

        // A fork: cross-file parent, no subagent_of → Fork.
        let fork_path = fork_session(&path, Some(5), &dir).unwrap();
        assert_eq!(
            session_origin(&fork_path),
            Some(SessionOrigin::Fork("session#5".into()))
        );
        assert!(!is_subagent_session(&fork_path));
        cleanup(&path);
    }

    #[test]
    fn forking_a_subagent_session_becomes_a_fork_not_a_subagent() {
        let path = temp_file("subfork");
        let dir = path.parent().unwrap().to_path_buf();
        let mut rollout = Rollout::new_subagent(path.clone(), "parent#5".into());
        rollout
            .append_message(&Message::user_text("sub work"))
            .unwrap();
        rollout
            .append_message(&Message::assistant(vec![ContentBlock::Text {
                text: "done".into(),
            }]))
            .unwrap();

        // Forking it yields an independent branch: the copied subagent_of is
        // dropped and the new first line is a fork pointer.
        let fork = fork_session(&path, None, &dir).unwrap();
        assert!(matches!(
            session_origin(&fork),
            Some(SessionOrigin::Fork(_))
        ));
        assert!(!is_subagent_session(&fork));
        cleanup(&path);
    }

    #[test]
    fn fork_copies_runtime_and_terminal_records() {
        let path = temp_file("snapshot-fork");
        let dir = path.parent().unwrap().to_path_buf();
        let runtime = SessionRuntime {
            cwd: "/tmp/fork-project".into(),
        };
        let mut rollout = Rollout::new_with_runtime(path.clone(), runtime.clone()).unwrap();
        rollout.append_message(&Message::user_text("q")).unwrap();
        rollout
            .append_message(&Message::assistant(vec![ContentBlock::Text {
                text: "a".into(),
            }]))
            .unwrap();
        rollout
            .append_turn_terminal(&TurnTerminal {
                status: "completed".into(),
                error: None,
                typed_error: None,
            })
            .unwrap();

        let fork = fork_session(&path, None, &dir).unwrap();
        let snapshot = load_session_snapshot(&fork).unwrap();
        assert_eq!(snapshot.runtime, Some(runtime));
        assert_eq!(
            snapshot.terminals,
            vec![SnapshotTerminal {
                after_message: 2,
                status: "completed".into(),
                error: None,
            }]
        );
        assert_eq!(fork_origin(&fork), Some("session#5".into()));
        cleanup(&path);
    }

    #[test]
    fn reasoning_provenance_and_typed_terminal_survive_resume_and_fork() {
        let path = temp_file("reasoning-continuity");
        let dir = path.parent().unwrap().to_path_buf();
        let provenance = kloop_protocol::ProviderResponseProvenance {
            route_revision: 1,
            route_boundary: 3,
            provider_id: "test".into(),
            api_family: kloop_protocol::ProviderApiFamily::Mock,
            endpoint_fingerprint: kloop_provider::Provider::endpoint_fingerprint_for(
                kloop_protocol::ProviderApiFamily::Mock,
                "mock",
            ),
            model: "mock".into(),
        };
        let assistant = Message::assistant_from_provider(
            vec![ContentBlock::Thinking {
                thinking: "summary".into(),
                signature: "encrypted".into(),
            }],
            provenance.clone(),
        );
        let typed_error = TurnError::ProviderOutcome(AssistantOutcome::Incomplete(
            IncompleteReason::Provider("provider_status".into()),
        ));
        let mut rollout = Rollout::new(path.clone());
        rollout.append_message(&Message::user_text("q")).unwrap();
        rollout.append_message(&assistant).unwrap();
        rollout
            .append_turn_terminal(&TurnTerminal {
                status: "error".into(),
                error: Some(typed_error.to_string()),
                typed_error: Some(typed_error.clone()),
            })
            .unwrap();

        let snapshot = load_session_snapshot(&path).unwrap();
        assert_eq!(snapshot.messages[1], assistant);
        assert_eq!(
            snapshot.messages[1].provider_provenance,
            Some(provenance.clone())
        );
        let raw = raw_lines(&path);
        assert_eq!(raw[3]["typed_error"]["kind"], "provider_outcome");
        assert_eq!(raw[3]["typed_error"]["value"]["type"], "incomplete");
        let failure = ProviderFailure::transport("stream dropped").with_semantic_output(true);
        let encoded = serde_json::to_value(TurnError::ProviderFailure(failure.clone())).unwrap();
        assert_eq!(
            serde_json::from_value::<TurnError>(encoded).unwrap(),
            TurnError::ProviderFailure(failure)
        );

        drop(rollout);
        let resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.messages()[1].provider_provenance, Some(provenance));
        let fork = fork_session(&path, None, &dir).unwrap();
        assert_eq!(load_session_snapshot(&fork).unwrap().messages[1], assistant);
        assert_eq!(raw_lines(&fork)[3]["typed_error"], raw[3]["typed_error"]);
        cleanup(&path);
    }

    #[test]
    fn complete_usage_before_torn_tail_is_recovered() {
        let path = temp_file("usage-before-torn");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_provider_usage(&usage_record("model", 10))
            .unwrap();
        let good_len = std::fs::metadata(&path).unwrap().len();
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("{\"type\":\"message");
        std::fs::write(&path, raw).unwrap();

        drop(rollout);
        let resumed = resume_session(&path).unwrap();
        assert_eq!(
            resumed.provider_usage.records(),
            &[usage_record("model", 10)]
        );
        assert_eq!(std::fs::metadata(&path).unwrap().len(), good_len);
        cleanup(&path);
    }

    #[test]
    fn torn_usage_line_is_ignored_and_truncated() {
        let path = temp_file("torn-usage");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("intact"))
            .unwrap();
        let good_len = std::fs::metadata(&path).unwrap().len();
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("{\"type\":\"provider_usage\",\"id\":\"session#2\"");
        std::fs::write(&path, raw).unwrap();

        drop(rollout);
        let resumed = resume_session(&path).unwrap();
        assert!(resumed.provider_usage.records().is_empty());
        assert_eq!(resumed.messages(), vec![Message::user_text("intact")]);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), good_len);
        cleanup(&path);
    }

    /// The plan-7 latent bug: appending after a torn tail merges into the
    /// partial line and everything after becomes unreadable. Resume must
    /// physically truncate the tail before the chain continues.
    #[test]
    fn resume_truncates_torn_tail_so_appends_survive() {
        let path = temp_file("torn");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("intact"))
            .unwrap();
        let good_len = std::fs::metadata(&path).unwrap().len();
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("{\"type\":\"mess"); // torn write, no newline
        std::fs::write(&path, &raw).unwrap();

        drop(rollout);
        let mut resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.messages(), vec![Message::user_text("intact")]);
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            good_len,
            "torn tail physically removed"
        );
        resumed
            .rollout
            .append_message(&Message::user_text("after crash"))
            .unwrap();
        assert_eq!(
            load_session(&path).unwrap(),
            vec![
                Message::user_text("intact"),
                Message::user_text("after crash"),
            ]
        );
        cleanup(&path);
    }

    #[test]
    fn read_is_side_effect_free_but_recovery_persists_pairing_marker() {
        let path = temp_file("repair-marker");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::assistant(vec![tool_use("missing")]))
            .unwrap();
        let before = std::fs::read(&path).unwrap();

        let inspected = inspect_session(&path).unwrap();
        assert_eq!(inspected.repair_stats().inserted_tool_results, 1);
        assert_eq!(std::fs::read(&path).unwrap(), before);

        drop(rollout);
        // Recovery starts from a read taken under the lease, never from the
        // read-only inspection above.
        let resumed = inspect_session_for_writing(&path)
            .unwrap()
            .recover_for_writing()
            .unwrap();
        assert_eq!(resumed.repair.inserted_tool_results, 1);
        let lines = raw_lines(&path);
        assert_eq!(lines.last().unwrap()["type"], "repaired");
        let after_marker = lines.len();
        drop(resumed);

        let inspected = inspect_session_for_writing(&path).unwrap();
        assert_eq!(
            inspected.repair_stats(),
            &PairingRepairStats {
                messages_before: 2,
                messages_after: 2,
                ..PairingRepairStats::default()
            }
        );
        let resumed = inspected.recover_for_writing().unwrap();
        assert_eq!(
            resumed.repair,
            PairingRepairStats {
                messages_before: 2,
                messages_after: 2,
                ..PairingRepairStats::default()
            }
        );
        assert_eq!(raw_lines(&path).len(), after_marker);
        cleanup(&path);
    }

    /// Sessions started in the same second get ids of their own, in one
    /// project's directory and across projects: the server looks an id up in
    /// every project, so a shared one could open the wrong session.
    #[test]
    fn claims_in_one_second_never_share_an_id_even_across_directories() {
        let path = temp_file("claim-race");
        let root = path.parent().unwrap().to_path_buf();
        let timestamp = "20260930-120000";
        let racers = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(racers));
        let handles: Vec<_> = (0..racers)
            .map(|index| {
                let dir = root.join(format!("project-{}", index % 2));
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    claim_session_at(&dir, timestamp).unwrap()
                })
            })
            .collect();
        let claims: Vec<ClaimedSession> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        for claim in &claims {
            assert!(claim.id().starts_with(&format!("{timestamp}-")));
            assert!(claim.path().exists());
            assert_eq!(session_id_of(claim.path()), claim.id());
        }
        let ids: std::collections::HashSet<&str> = claims.iter().map(ClaimedSession::id).collect();
        assert_eq!(ids.len(), racers);
        cleanup(&path);
    }

    #[test]
    fn repair_remaps_snapshot_terminal_boundaries() {
        let path = temp_file("repair-terminal-boundary");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::assistant(vec![tool_use("missing")]))
            .unwrap();
        rollout
            .append_turn_terminal(&TurnTerminal {
                status: "error".into(),
                error: None,
                typed_error: None,
            })
            .unwrap();

        let snapshot = load_session_snapshot(&path).unwrap();
        assert_eq!(snapshot.messages.len(), 2);
        assert_eq!(snapshot.terminals[0].after_message, 2);
        drop(rollout);
        let resumed = resume_session(&path).unwrap();
        assert_eq!(resumed.snapshot.terminals[0].after_message, 2);
        assert_eq!(load_session_snapshot(&path).unwrap(), resumed.snapshot);
        cleanup(&path);
    }

    #[test]
    fn invalid_utf8_tail_is_read_only_until_explicit_recovery() {
        let path = temp_file("invalid-utf8-tail");
        let mut rollout = Rollout::new(path.clone());
        rollout.append_message(&Message::user_text("good")).unwrap();
        let good_len = std::fs::metadata(&path).unwrap().len();
        let mut raw = std::fs::read(&path).unwrap();
        raw.extend_from_slice(b"{\"type\":\"message\",\"content\":\xff");
        std::fs::write(&path, &raw).unwrap();

        assert_eq!(
            load_session(&path).unwrap(),
            vec![Message::user_text("good")]
        );
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        drop(rollout);
        resume_session(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), good_len);
        cleanup(&path);
    }

    #[test]
    fn checked_session_paths_reject_traversal_and_symlink_leaves() {
        let path = temp_file("checked-path");
        let dir = path.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        for id in [
            "",
            ".",
            "..",
            "../outside",
            "a/b",
            "a\\\\b",
            "/tmp/out",
            // Beyond traversal: an id is a token every downstream consumer can
            // hand to a filesystem, an HTTP header, a log, and the wire.
            "线程-1",    // non-ASCII
            "a b",       // space
            ".hidden",   // leading dot
            "a\\u{7f}b", // control character
            "sess:1",    // punctuation outside the set
        ] {
            assert!(checked_session_path(dir, id).is_err(), "accepted {id:?}");
        }
        // Everything kloop mints must still pass: CLI/server stems and the
        // sub-agent transcripts derived from them.
        for id in [
            claim_new_session(dir).unwrap().id(),
            "20260831-083106-fork-Ab3dEf6hIjKl",
            "20260831-083106-3kF9xYzAbCd-agent-1",
        ] {
            assert!(checked_session_path(dir, id).is_ok(), "rejected {id:?}");
        }
        #[cfg(unix)]
        {
            let target = dir.join("outside.jsonl");
            std::fs::write(&target, b"not a session").unwrap();
            let leaf = dir.join("link.jsonl");
            std::os::unix::fs::symlink(&target, &leaf).unwrap();
            assert!(checked_session_path(dir, "link").is_err());
        }
        cleanup(&path);
    }

    /// Only a case-insensitive filesystem resolves the other casing at all; on
    /// any other one it names a session that does not exist.
    #[test]
    fn an_id_in_another_casing_does_not_name_the_session() {
        let path = temp_file("id-casing");
        let dir = path.parent().unwrap();
        let id = "20260930-120000-3kF9xYzAbCd";
        let other = "20260930-120000-3KF9xyzAbCd";
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(session_path(dir, id), b"").unwrap();

        assert_eq!(
            checked_session_path(dir, id).unwrap(),
            session_path(dir, id)
        );
        if session_path(dir, other).exists() {
            let error = checked_session_path(dir, other).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(
                error.to_string(),
                format!("session ids are case-sensitive; did you mean '{id}'?")
            );
        } else {
            assert!(!checked_session_path(dir, other).unwrap().exists());
        }
        cleanup(&path);
    }

    #[test]
    fn duplicate_tool_results_are_dropped_and_counted() {
        let path = temp_file("duplicate-results");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::assistant(vec![tool_use("same")]))
            .unwrap();
        rollout
            .append_message(&Message::tool_results(vec![
                tool_result("same"),
                tool_result("same"),
            ]))
            .unwrap();
        let inspected = inspect_session(&path).unwrap();
        assert_eq!(inspected.repair_stats().duplicate_tool_results, 1);
        assert_eq!(inspected.snapshot().messages[1].content.len(), 1);
        cleanup(&path);
    }

    #[test]
    fn sequence_exhaustion_at_next_line_fails_before_recovery_truncates() {
        let path = temp_file("sequence-next-overflow");
        let raw = format!(
            "{{\"type\":\"message\",\"id\":\"session#{}\",\"ts\":1,\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}]}}\n{{\"type\":\"message\"",
            u64::MAX - 1
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, raw.as_bytes()).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(resume_session(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        #[cfg(not(windows))]
        assert!(
            !path.with_extension("lock").exists(),
            "the lease is the transcript, not a sidecar"
        );
        cleanup(&path);
    }

    #[test]
    fn sequence_exhaustion_fails_before_recovery_truncates() {
        let path = temp_file("sequence-overflow");
        let raw = format!(
            "{{\"type\":\"message\",\"id\":\"session#{}\",\"ts\":1,\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}]}}\n{{\"type\":\"message\"",
            u64::MAX
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, raw.as_bytes()).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(resume_session(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        #[cfg(not(windows))]
        assert!(
            !path.with_extension("lock").exists(),
            "the lease is the transcript, not a sidecar"
        );
        cleanup(&path);
    }

    #[test]
    fn staged_fork_is_invisible_until_published_and_keeps_its_lease() {
        let path = temp_file("fork-writing-lease");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("hello"))
            .unwrap();
        drop(rollout);
        let sessions = tempfile::tempdir().unwrap();
        let (staged, read) = stage_fork_for_writing(&path, None, sessions.path(), false).unwrap();
        let fork = staged.destination().to_path_buf();
        let resumed = read.recover_for_writing().unwrap();
        assert_eq!(resumed.messages(), &[Message::user_text("hello")]);
        assert!(sessions_by_recency(sessions.path()).is_empty());
        assert!(!fork.exists());
        staged.publish().unwrap();
        assert_eq!(sessions_by_recency(sessions.path()), vec![fork.clone()]);
        assert!(inspect_session_for_writing(&fork).is_err());
        drop(resumed);
        assert!(inspect_session_for_writing(&fork).is_ok());
        cleanup(&path);
    }

    #[test]
    fn staged_fork_refuses_an_unsupported_source_version() {
        let path = temp_file("fork-source-version");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("hello"))
            .unwrap();
        drop(rollout);
        let mut lines = raw_lines(&path);
        lines[0]["format_version"] = serde_json::json!(SESSION_FORMAT_VERSION + 1);
        let raw = lines
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        std::fs::write(&path, raw).unwrap();

        let sessions = tempfile::tempdir().unwrap();
        let error = stage_fork_for_writing(&path, None, sessions.path(), false)
            .err()
            .expect("the source must be validated before rewriting its version");
        assert!(
            error
                .to_string()
                .contains("unsupported session format version"),
            "{error}"
        );
        assert!(sessions_by_recency(sessions.path()).is_empty());
        cleanup(&path);
    }

    #[test]
    fn a_failed_publish_clears_the_original_staged_file_not_a_replacement_path() {
        let path = temp_file("publish-swap-source");
        seed_forkable(&path);
        let dir = path.parent().unwrap();
        let (staged, _read) = stage_fork_for_writing(&path, None, dir, false).unwrap();
        let destination = staged.destination().to_path_buf();
        let temporary = staged.temporary.as_ref().unwrap().to_path_buf();
        let moved = dir.join("moved-fork.tmp");
        std::fs::rename(&temporary, &moved).unwrap();
        std::fs::write(&temporary, b"unrelated replacement").unwrap();
        std::fs::write(&destination, b"existing destination").unwrap();

        assert!(staged.publish().is_err());
        assert_eq!(
            std::fs::read(&temporary).unwrap(),
            b"unrelated replacement",
            "the replacement path must not be truncated"
        );
        assert_eq!(std::fs::metadata(&moved).unwrap().len(), 0);
        let _ = std::fs::remove_file(&temporary);
        let _ = std::fs::remove_file(&moved);
        let _ = std::fs::remove_file(&destination);
        cleanup(&path);
    }

    #[test]
    fn publishing_refuses_a_staged_path_replaced_after_staging() {
        let path = temp_file("publish-replaced-source");
        seed_forkable(&path);
        let dir = path.parent().unwrap();
        let (staged, _read) = stage_fork_for_writing(&path, None, dir, false).unwrap();
        let destination = staged.destination().to_path_buf();
        let temporary = staged.temporary.as_ref().unwrap().to_path_buf();
        let moved = dir.join("moved-replaced.tmp");
        std::fs::rename(&temporary, &moved).unwrap();
        std::fs::write(&temporary, b"replaced contents").unwrap();

        let error = staged.publish().unwrap_err();
        assert!(
            error.to_string().contains("replaced before publication"),
            "{error}"
        );
        assert!(
            !destination.exists(),
            "the replacement must not be published"
        );
        assert_eq!(std::fs::read(&temporary).unwrap(), b"replaced contents");
        assert_eq!(std::fs::metadata(&moved).unwrap().len(), 0);
        let _ = std::fs::remove_file(&temporary);
        let _ = std::fs::remove_file(&moved);
        cleanup(&path);
    }

    #[test]
    fn dropping_a_staged_fork_does_not_delete_a_replacement_at_its_path() {
        let path = temp_file("drop-replaced-source");
        seed_forkable(&path);
        let dir = path.parent().unwrap();
        let (staged, _read) = stage_fork_for_writing(&path, None, dir, false).unwrap();
        let temporary = staged.temporary.as_ref().unwrap().to_path_buf();
        let moved = dir.join("moved-dropped.tmp");
        std::fs::rename(&temporary, &moved).unwrap();
        std::fs::write(&temporary, b"innocent replacement").unwrap();

        drop(staged);
        assert_eq!(std::fs::read(&temporary).unwrap(), b"innocent replacement");
        assert!(
            moved.exists(),
            "the original staged file is not removed by path"
        );
        let _ = std::fs::remove_file(&temporary);
        let _ = std::fs::remove_file(&moved);
        cleanup(&path);
    }

    #[test]
    fn publishing_a_staged_fork_preserves_an_existing_destination() {
        let path = temp_file("fork-destination-exists");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("hello"))
            .unwrap();
        drop(rollout);
        let sessions = tempfile::tempdir().unwrap();
        let (staged, _read) = stage_fork_for_writing(&path, None, sessions.path(), false).unwrap();
        let destination = staged.destination().to_path_buf();
        std::fs::write(&destination, "existing").unwrap();
        assert!(staged.publish().is_err());
        assert_eq!(std::fs::read_to_string(destination).unwrap(), "existing");
        cleanup(&path);
    }

    /// A dormant source has no live writer to gate its turns, so the fork
    /// leases it; a source another writer holds is refused rather than copied
    /// while it can still grow.
    #[test]
    fn a_dormant_fork_source_must_be_leaseable() {
        let path = temp_file("fork-source-lease");
        let mut rollout = Rollout::new(path.clone());
        rollout
            .append_message(&Message::user_text("hello"))
            .unwrap();
        drop(rollout);
        let sessions = tempfile::tempdir().unwrap();

        let held = inspect_session_for_writing(&path).unwrap();
        let error = stage_fork_for_writing(&path, None, sessions.path(), false)
            .err()
            .expect("a source held by another writer cannot be forked");
        assert!(error.to_string().contains("already active"), "{error}");
        drop(held);

        // A live source is already leased by its owner; the caller gates it.
        let held = inspect_session_for_writing(&path).unwrap();
        let (staged, read) = stage_fork_for_writing(&path, None, sessions.path(), true).unwrap();
        let destination = staged.destination().to_path_buf();
        drop(read);
        drop(staged);
        drop(held);
        assert!(!destination.exists());
        cleanup(&path);
    }
}
