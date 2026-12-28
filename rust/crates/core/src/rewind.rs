//! Rewind: continue the live session from an earlier turn, as a new session
//! (plans 18, 205, 210). The front-end owns the Config and History being
//! replaced, so this builds the branch's Config, rebases History onto the
//! branch, and hands the Config back for the front-end to swap in — the split
//! `/clear` has with [`crate::commands::start_fresh_session`].
//!
//! A rewind does not undo anything on disk: the files the abandoned turns
//! changed stay changed. A summarizing rewind is the one that tells the branch.

use std::sync::Arc;

use anyhow::Context as _;
use tokio_util::sync::CancellationToken;

use crate::agent::Ui;
use crate::compact::summarize_abandoned_branch;
use crate::config::Config;
use crate::history::History;
use crate::rollout::ResumedSession;
use crate::rollout::session_id_of;
use crate::rollout::stage_fork_for_writing;

/// What a rewind does with the turns it drops. Either way they stay in the old
/// session file; only a summary puts anything onto the branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbandonedBranch {
    /// Rewind straight away: free, and what a rewind always did.
    Drop,
    /// Summarize them onto the branch first: one full-price request, and the
    /// branch learns what they found and which files they changed.
    Summarize,
}

/// The session a rewind landed on.
pub struct Rewound {
    pub cfg: Config,
    /// The branch, ready to become the live History. The caller swaps it in
    /// only after this whole outcome is in hand.
    pub history: History,
    pub provider: Arc<crate::provider_route::SessionProviderState>,
    /// What retiring the old session did (see
    /// [`crate::commands::replace_session`]), one line each.
    pub report: Vec<String>,
    /// Anything else about the rewind the user should hear, one line each.
    pub notes: Vec<String>,
}

pub enum RewindOutcome {
    Rewound(Box<Rewound>),
    /// Cancelled while summarizing: the session, History and the files on disk
    /// are as they were.
    Cancelled,
}

/// Rewind onto the fork cut at `seq`. An error leaves History and the session
/// untouched — except for a write it already lost, which the old History keeps
/// running with and which only the turn loop would otherwise report.
pub async fn rewind(
    cfg: &Config,
    history: &mut History,
    seq: u64,
    abandoned: AbandonedBranch,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
) -> anyhow::Result<RewindOutcome> {
    rewind_with_publish(
        cfg,
        history,
        seq,
        abandoned,
        ui,
        cancel,
        |_| {},
        |fork| fork.publish(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn rewind_with_publish(
    cfg: &Config,
    history: &mut History,
    seq: u64,
    abandoned: AbandonedBranch,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    tamper_branch: impl FnOnce(&mut History),
    publish: impl FnOnce(crate::rollout::StagedFork) -> std::io::Result<()>,
) -> anyhow::Result<RewindOutcome> {
    let outcome = rewind_inner(
        cfg,
        history,
        seq,
        abandoned,
        ui,
        cancel,
        tamper_branch,
        publish,
    )
    .await;
    // A failed rewind or a cancelled summary leaves the user on the old
    // session, where they may quit before any turn runs.
    if !matches!(&outcome, Ok(RewindOutcome::Rewound(_))) {
        crate::agent::report_persistence_warning(history, ui.as_ref());
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn rewind_inner(
    cfg: &Config,
    history: &mut History,
    seq: u64,
    abandoned: AbandonedBranch,
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    tamper_branch: impl FnOnce(&mut History),
    publish: impl FnOnce(crate::rollout::StagedFork) -> std::io::Result<()>,
) -> anyhow::Result<RewindOutcome> {
    let (session_id, resumed, branch_fork) = fork_here(history, seq)?;
    // Summarized from the live session, before anything is swapped: the
    // abandoned turns are what it has past the branch, and the transcript
    // pointer has to name this session's file, not the branch's.
    let mut notes = Vec::new();
    let summary = match abandoned {
        AbandonedBranch::Drop => None,
        AbandonedBranch::Summarize => {
            match summarize_abandoned_branch(cfg, history, resumed.messages(), cancel).await {
                Ok(summary) => summary,
                // Cancelling takes the whole rewind back, not just the summary:
                // rewinding without one is a different key. The branch file is
                // this rewind's own and nothing points at it yet; dropping the
                // staged fork on the way out removes it.
                Err(_) if cancel.is_cancelled() => return Ok(RewindOutcome::Cancelled),
                // The rewind is what the user asked for; the summary rode
                // along, and its failure does not get to stop the rewind.
                Err(error) => {
                    let old = history
                        .rollout_path()
                        .map(|path| path.display().to_string())
                        .unwrap_or_default();
                    notes.push(format!(
                        "rewind: the rewound-away turns could not be summarized ({error:#}); \
                         they are still in {old}"
                    ));
                    None
                }
            }
        }
    };
    // Build the branch without touching the live History, and settle its route
    // before retiring the old session: a branch whose route cannot be made
    // runnable is not a rewind, and the live session must survive the refusal.
    let mut branch = history.branch(resumed);
    tamper_branch(&mut branch);
    // A rewind does not change who is using the session, so the route it is
    // running on right now — `/provider` included — carries onto the branch,
    // and the cut's own route is not restored. Adopting writes to the forked
    // rollout.
    let (route, route_notes) = adopt_branch_route(cfg, &mut branch)?;
    notes.extend(route_notes);
    let provider = crate::driver::provider_state_for(cfg, &branch)?;
    if let Some(summary) = summary {
        summary.record(&mut branch);
    }
    let memory_only = branch.rollout_path().is_none();
    note_branch_persistence(&mut branch, &mut notes);
    // Build the successor Config before publishing: binding its scheduler can
    // fail, and the old session must still be running if it does. A memory-only
    // branch gets no durable scheduler store: there is no transcript to resume
    // durable jobs from.
    let fresh = if memory_only {
        cfg.fresh_memory_only_session(session_id)?
    } else {
        cfg.fresh_session(session_id)?
    };
    // A failed branch write drops the writer and its lease; publishing then
    // would let another process open the branch while this one kept the same
    // session id in memory. Drop the staged fork instead.
    if let Err(error) = publish_branch(&branch, branch_fork, publish) {
        // The successor's scheduler worker holds it alive until told to stop;
        // dropping Config alone would leak the worker on every failed publish.
        fresh.scheduler.shutdown().await;
        return Err(error).context("cannot publish the rewound branch");
    }
    let report = crate::commands::retire_session(cfg, ui).await;
    // Background calls can still report approvals as they stop. Flush to the
    // old file while its History still owns the writer — and say so here when
    // it fails, because the branch is about to replace this History and no
    // later turn boundary can surface the failure.
    history.flush_approval_backlog();
    if let Some(failure) = history.take_persistence_failure() {
        notes.push(format!(
            "rewind: the previous session file could not be updated ({failure}); \
             the new branch is a different file"
        ));
    }
    let cfg = fresh.clone_with_provider_route(route);
    Ok(RewindOutcome::Rewound(Box::new(Rewound {
        cfg,
        history: branch,
        provider,
        report,
        notes,
    })))
}

/// The branch becomes the live session here, so a write it already lost has to
/// be said now: the turn loop would only say it at the next boundary, which the
/// user is free never to reach. The wording names the branch's own file — the
/// session being left was a different file that failed for its own reason.
fn note_branch_persistence(branch: &mut History, notes: &mut Vec<String>) {
    if let Some(failure) = branch.take_persistence_failure() {
        notes.push(format!(
            "rewind: the branch file could not be updated ({failure}); \
             this session is running in memory only"
        ));
    }
}

/// Publish only while the branch still owns its writer and lease. A branch
/// that lost them must not put its file on disk under the session id this
/// process keeps using in memory.
fn publish_branch(
    branch: &History,
    fork: crate::rollout::StagedFork,
    publish: impl FnOnce(crate::rollout::StagedFork) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if branch.rollout_path().is_some() {
        publish(fork)
    } else {
        drop(fork);
        Ok(())
    }
}

/// Fork the live session at `seq` and load the branch: the new id, its messages,
/// and a staged rollout writer pointed at the eventual fork file. The fork stays
/// out of the session namespace until the rewind publishes it. The session's
/// own directory is the sessions dir (branches are siblings). Errors if the
/// history isn't backed by a file or the fork/reload fails.
fn fork_here(
    history: &History,
    seq: u64,
) -> anyhow::Result<(String, ResumedSession, crate::rollout::StagedFork)> {
    let src = history
        .rollout_path()
        .context("this session is not being saved, so it cannot be rewound")?;
    let sessions_dir = src
        .parent()
        .context("session file has no parent directory")?;
    let (staged, read) =
        stage_fork_for_writing(src, Some(seq), sessions_dir, /*source_is_live*/ true)?;
    let session_id = session_id_of(staged.destination());
    let resumed = read.recover_for_writing()?;
    Ok((session_id, resumed, staged))
}

/// Put the live route onto the branch and return the Config the branch will
/// run on. When writing the route change fails, fall back to the route the
/// branch's own timeline ends with: new assistant messages stamp that
/// revision as their provenance, and a revision the branch never recorded
/// makes the whole branch fail `validate_provenance` on the next resume. The
/// front-end's route is the old session's, so it is never the fallback.
fn adopt_branch_route(
    cfg: &Config,
    history: &mut History,
) -> anyhow::Result<(crate::provider_route::FrozenProviderRoute, Vec<String>)> {
    match history.adopt_provider_route(&cfg.provider_route) {
        Ok((route, reopened)) => Ok((
            route,
            reopened
                .map(|reopened| vec![format!("rewind: {reopened}")])
                .unwrap_or_default(),
        )),
        Err(error) => {
            let mut notes = vec![format!(
                "rewind landed on the new branch but its provider route \
                 could not be adopted: {error}"
            )];
            let Some(receipt) = history.provider_routes().last() else {
                // A branch with no timeline holds no user turn, so it has no
                // rewind point; keep the caller's route rather than inventing
                // a revision the file would reject.
                return Ok((cfg.provider_route.clone(), notes));
            };
            match cfg.provider_catalog.restore_route(receipt) {
                Ok(route) => {
                    notes.push(format!(
                        "rewind: continuing on the branch's last recorded route \
                         ({} / {})",
                        route.provider_id(),
                        route.model()
                    ));
                    Ok((route, notes))
                }
                // The branch's last route cannot be adopted *and* cannot be
                // restored: the branch would open on a route its timeline does
                // not match, so the first turn would fail before sampling.
                // Refuse before retiring the live session.
                Err(restore) => Err(anyhow::anyhow!(
                    "rewind aborted: the branch's provider route could not be \
                     restored ({restore}), and the current route could not be \
                     written to the branch"
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::path::PathBuf;

    use kloop_protocol::AssistantBlock;
    use kloop_protocol::ContentBlock;
    use kloop_protocol::Injected;
    use kloop_protocol::Message;
    use kloop_provider::MockRequest;
    use kloop_provider::MockTurn;
    use kloop_provider::Provider;
    use kloop_provider::ProviderFailure;
    use serde_json::json;

    use super::*;
    use crate::compact::BRANCH_SUMMARY_PREFIX;
    use crate::event::Event;
    use crate::rollout::Rollout;
    use crate::rollout::fork_points;
    use crate::rollout::fork_session;
    use crate::rollout::inspect_session_for_writing;
    use crate::rollout::session_path;
    use crate::test_support::temp_dir;
    use crate::tools::testutil::SilentUi;
    use crate::tools::testutil::TestConfig;

    const LIVE_ID: &str = "20260101-000000";

    type Seen = Arc<std::sync::Mutex<Vec<MockRequest>>>;

    fn text(text: &str) -> Message {
        Message::assistant(vec![ContentBlock::Text { text: text.into() }])
    }

    fn first_turn() -> Vec<Message> {
        vec![
            Message::user_text("read the parser"),
            text("it is recursive"),
        ]
    }

    /// A saved session of two turns — the second edits a file — whose summary
    /// requests `turns` answers, and the cut that keeps only the first turn.
    fn live_session(tag: &str, dir: &Path, turns: Vec<MockTurn>) -> (Config, History, u64, Seen) {
        let (provider, seen) = Provider::mock_recording(turns);
        let mut cfg = TestConfig::new(&format!("rewind-{tag}"))
            .dirs(dir)
            .provider(provider)
            .build()
            .test_clone();
        cfg.bind_session(LIVE_ID.into()).unwrap();
        let mut history = History::new(dir.to_path_buf());
        history.attach_rollout(
            Rollout::new_with_initial_route(session_path(dir, LIVE_ID), &cfg.provider_route)
                .unwrap(),
        );
        for message in first_turn() {
            history.record(message);
        }
        history.record(Message::user_text("make it iterative"));
        history.record(Message::assistant(vec![ContentBlock::ToolUse {
            id: "e1".into(),
            name: "edit_file".into(),
            input: json!({"path": "src/parser.rs"}),
        }]));
        history.record(Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "e1".into(),
            content: kloop_protocol::ToolResultContent::Text("ok".into()),
            is_error: false,
        }]));
        history.record(text("done"));
        let cut = fork_points(history.rollout_path().unwrap()).unwrap()[0].seq;
        (cfg, history, cut, seen)
    }

    fn ui() -> Arc<dyn Ui> {
        Arc::new(SilentUi)
    }

    #[derive(Default)]
    struct NoteUi(std::sync::Mutex<Vec<String>>);

    impl Ui for NoteUi {
        fn emit(&self, ev: &Event) {
            if let Event::Note(note) = ev {
                self.0.lock().unwrap().push(note.clone());
            }
        }
    }

    #[tokio::test]
    async fn rewind_flushes_queued_approvals_to_the_old_rollout() {
        use crate::permissions::{ApprovalAnswer, ApprovalDoor, ApprovalRecord, AskReason};

        let dir = temp_dir("pending-approvals");
        let (cfg, mut history, cut, _) = live_session("pending-approvals", dir.path(), Vec::new());
        history.approval_backlog().lock().unwrap().push((
            "pending-before-rewind".into(),
            ApprovalRecord {
                door: ApprovalDoor::Gate,
                tool: "bash".into(),
                reason: AskReason::Uncontained,
                detail: "make install".into(),
                keys: Vec::new(),
                rules: Vec::new(),
                offered: Vec::new(),
                answer: ApprovalAnswer::Denied,
            },
        ));
        let RewindOutcome::Rewound(branch) = rewind(
            &cfg,
            &mut history,
            cut,
            AbandonedBranch::Drop,
            &ui(),
            &CancellationToken::new(),
        )
        .await
        .unwrap() else {
            panic!("expected a rewind")
        };
        let read =
            |history: &History| std::fs::read_to_string(history.rollout_path().unwrap()).unwrap();
        assert!(read(&history).contains("pending-before-rewind"));
        assert!(!read(&branch.history).contains("pending-before-rewind"));
        drop((branch, history));
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// The branch replaces the live History right after the old file's last
    /// write, so a failure there has to be said in this rewind's notes: no
    /// later turn boundary can reach the History that owns the warning.
    #[tokio::test]
    async fn rewind_reports_a_failed_flush_to_the_old_rollout() {
        use crate::permissions::{ApprovalAnswer, ApprovalDoor, ApprovalRecord, AskReason};

        let dir = temp_dir("pending-approvals-fail");
        let (cfg, mut history, cut, _) =
            live_session("pending-approvals-fail", dir.path(), Vec::new());
        history.approval_backlog().lock().unwrap().push((
            "pending-before-rewind".into(),
            ApprovalRecord {
                door: ApprovalDoor::Gate,
                tool: "bash".into(),
                reason: AskReason::Uncontained,
                detail: "make install".into(),
                keys: Vec::new(),
                rules: Vec::new(),
                offered: Vec::new(),
                answer: ApprovalAnswer::Denied,
            },
        ));
        history.inject_append_failure();
        let RewindOutcome::Rewound(branch) = rewind(
            &cfg,
            &mut history,
            cut,
            AbandonedBranch::Drop,
            &ui(),
            &CancellationToken::new(),
        )
        .await
        .unwrap() else {
            panic!("expected a rewind")
        };
        assert!(
            branch
                .notes
                .iter()
                .any(|note| note.contains("the previous session file could not be updated")),
            "{:?}",
            branch.notes
        );
        assert!(
            !branch
                .notes
                .iter()
                .any(|note| note.contains("branch file could not be updated")),
            "{:?}",
            branch.notes
        );
        drop(branch);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A write the branch itself lost is reported with the rewind too, and
    /// names the branch: the session is becoming the live one, so leaving the
    /// warning inside it would wait for a turn boundary the user may never
    /// reach.
    #[test]
    fn a_failed_branch_write_is_reported_with_the_rewind() {
        let dir = temp_dir("branch-write-failure");
        let cfg = TestConfig::new("branch-write-failure")
            .dirs(dir.path())
            .build()
            .test_clone();
        let mut branch = History::new(dir.path().to_path_buf());
        branch.attach_rollout(
            Rollout::new_with_initial_route(
                session_path(dir.path(), "20260101-000001"),
                &cfg.provider_route,
            )
            .unwrap(),
        );
        branch.record(Message::user_text("recorded"));
        branch.inject_append_failure();
        branch.record(Message::user_text("lost"));

        let mut notes = Vec::new();
        note_branch_persistence(&mut branch, &mut notes);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("branch file could not be updated"),
            "{notes:?}"
        );
        assert!(notes[0].contains("running in memory only"), "{notes:?}");
        assert!(branch.take_persistence_failure().is_none());
    }

    /// A rewind carries the live route onto the branch by appending a route
    /// revision. When that write fails, the fallback must be the branch's own
    /// last receipt, never the live route: new assistant messages stamp the
    /// fallback's revision as provenance, and a revision the branch never
    /// recorded makes the whole transcript fail to read on the next resume.
    #[test]
    fn a_failed_route_adoption_falls_back_to_the_branch_route() {
        let dir = temp_dir("route-fallback");
        let (provider, _seen) = Provider::mock_recording(Vec::new());
        let mut cfg = TestConfig::new("rewind-route-fallback")
            .dirs(dir.path())
            .provider(provider)
            .models("mock", &["mock", "other"])
            .build()
            .test_clone();
        cfg.bind_session(LIVE_ID.into()).unwrap();
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(
            Rollout::new_with_initial_route(session_path(dir.path(), LIVE_ID), &cfg.provider_route)
                .unwrap(),
        );
        for message in first_turn() {
            history.record(message);
        }
        history.record(Message::user_text("make it iterative"));
        history.record(text("done"));

        // Fork and rebase exactly as `rewind` does before it adopts the route.
        let cut = fork_points(history.rollout_path().unwrap()).unwrap()[0].seq;
        let fork_path =
            fork_session(history.rollout_path().unwrap(), Some(cut), dir.path()).unwrap();
        let resumed = inspect_session_for_writing(&fork_path)
            .unwrap()
            .recover_for_writing()
            .unwrap();
        history.rebase(resumed);

        // The branch is written on `mock`; a live `other` route forces the
        // adoption to append, which the injected failure refuses.
        let live = cfg.clone_with_provider_route(
            cfg.provider_catalog
                .initial_route("test", Some("other"))
                .unwrap(),
        );
        history.inject_append_failure();
        let (adopted, notes) = adopt_branch_route(&live, &mut history).unwrap();

        assert_eq!(adopted.model(), "mock");
        assert_eq!(adopted.revision(), 1);
        // The failed route line poisoned the branch's writer: the rewind still
        // succeeds on the restored route, so this failure must be recorded for
        // the notes rather than discovered by a later write.
        assert!(history.take_persistence_failure().is_some());
        assert!(
            notes
                .iter()
                .any(|note| note.contains("could not be adopted")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|note| note.contains("last recorded route")),
            "{notes:?}"
        );
        drop(history);

        // Nothing was written by the failed adoption, and the branch still
        // reads: its provenance and timeline still agree.
        let reread = crate::rollout::resume_session(&fork_path).unwrap();
        assert_eq!(reread.snapshot.provider_routes.len(), 1);
        assert_eq!(reread.snapshot.provider_routes[0].model, "mock");
        drop(reread);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// The branch's route cannot be adopted *and* cannot be restored (its
    /// provider is gone from this process's catalog). That must be an error,
    /// not a rewind onto a branch whose first turn would fail route validation.
    #[test]
    fn an_unrunnable_branch_route_is_refused() {
        let dir = temp_dir("route-lost");
        let (provider, _seen) = Provider::mock_recording(Vec::new());
        let mut cfg = TestConfig::new("rewind-route-lost")
            .dirs(dir.path())
            .provider(provider)
            .models("mock", &["mock", "other"])
            .build()
            .test_clone();
        cfg.bind_session(LIVE_ID.into()).unwrap();
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(
            Rollout::new_with_initial_route(session_path(dir.path(), LIVE_ID), &cfg.provider_route)
                .unwrap(),
        );
        for message in first_turn() {
            history.record(message);
        }
        history.record(Message::user_text("make it iterative"));
        history.record(text("done"));

        let cut = fork_points(history.rollout_path().unwrap()).unwrap()[0].seq;
        let fork_path =
            fork_session(history.rollout_path().unwrap(), Some(cut), dir.path()).unwrap();
        let resumed = inspect_session_for_writing(&fork_path)
            .unwrap()
            .recover_for_writing()
            .unwrap();
        let mut branch = history.branch(resumed);

        // The live route moves to `other`; the catalog no longer carries the
        // branch's `mock`, so the fallback restore cannot succeed either.
        let (provider, _seen) = Provider::mock_recording(Vec::new());
        let (catalog, other_route) = crate::provider_route::ProviderCatalog::from_provider(
            "other",
            provider,
            "other",
            vec!["other".into()],
        )
        .unwrap();
        let mut live = cfg.clone_with_provider_route(other_route);
        live.provider_catalog = catalog;
        branch.inject_append_failure();

        let error = adopt_branch_route(&live, &mut branch).unwrap_err();
        assert!(error.to_string().contains("rewind aborted"), "{error}");
        let _ = std::fs::remove_dir_all(dir.path());
    }

    fn session_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .collect();
        files.sort();
        files
    }

    /// Every entry the sessions directory holds, staged `.tmp` files included
    /// (Windows lease sidecars are the only entries filtered out).
    fn dir_entries(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| !path.extension().is_some_and(|ext| ext == "lock"))
            .collect();
        files.sort();
        files
    }

    fn rewound(outcome: RewindOutcome) -> Rewound {
        match outcome {
            RewindOutcome::Rewound(rewound) => *rewound,
            RewindOutcome::Cancelled => panic!("the rewind was not cancelled"),
        }
    }

    /// The branch opens with the summary, on disk as in memory, under a new
    /// id; the session it left is untouched.
    #[tokio::test]
    async fn a_summarizing_rewind_opens_the_branch_with_the_summary() {
        let dir = temp_dir("summarize");
        let (cfg, mut history, cut, _seen) = live_session(
            "summarize",
            dir.path(),
            vec![MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "<summary>went iterative</summary>".into(),
            }])],
        );
        let live_path = history.rollout_path().unwrap().to_path_buf();
        let live_before = std::fs::read_to_string(&live_path).unwrap();

        let rewound = rewound(
            rewind(
                &cfg,
                &mut history,
                cut,
                AbandonedBranch::Summarize,
                &ui(),
                &CancellationToken::new(),
            )
            .await
            .unwrap(),
        );

        assert_ne!(rewound.cfg.session_id, cfg.session_id);
        assert_eq!(rewound.notes, Vec::<String>::new());
        let [first, answer, summary] = rewound.history.messages() else {
            panic!(
                "the first turn and the summary: {:?}",
                rewound.history.messages()
            )
        };
        assert_eq!([first.clone(), answer.clone()], first_turn().as_slice());
        assert_eq!(summary.injected, Some(Injected::BranchSummary));
        let ContentBlock::Text { text } = &summary.content[0] else {
            panic!("the summary is text")
        };
        assert!(
            text.starts_with(&format!("{BRANCH_SUMMARY_PREFIX}went iterative\n\n")),
            "{text}"
        );
        assert!(text.contains("\n- src/parser.rs"), "{text}");
        let branch_path = rewound.history.rollout_path().unwrap();
        assert_eq!(
            branch_path,
            session_path(dir.path(), &rewound.cfg.session_id).as_path()
        );
        assert_eq!(
            crate::rollout::load_session_snapshot(branch_path)
                .unwrap()
                .messages,
            rewound.history.messages()
        );
        assert_eq!(std::fs::read_to_string(&live_path).unwrap(), live_before);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// The rewind is what the user asked for: a summary that fails does not
    /// stop it, and the note says where the dropped turns still are.
    #[tokio::test]
    async fn a_failed_summary_still_rewinds() {
        let dir = temp_dir("failed");
        let (cfg, mut history, cut, _seen) = live_session(
            "failed",
            dir.path(),
            vec![MockTurn::Failure(ProviderFailure::protocol("refused"))],
        );
        let live_path = history.rollout_path().unwrap().to_path_buf();

        let rewound = rewound(
            rewind(
                &cfg,
                &mut history,
                cut,
                AbandonedBranch::Summarize,
                &ui(),
                &CancellationToken::new(),
            )
            .await
            .unwrap(),
        );

        assert_eq!(rewound.history.messages(), first_turn());
        assert_eq!(
            rewound.notes,
            [format!(
                "rewind: the rewound-away turns could not be summarized (compaction request \
                 failed: provider protocol error: refused); they are still in {}",
                live_path.display()
            )]
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// Cancelling mid-summary takes the whole rewind back: same session, same
    /// History, and no branch file left behind.
    #[tokio::test]
    async fn cancelling_the_summary_cancels_the_rewind() {
        let dir = temp_dir("cancel");
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let (_release, release) = tokio::sync::oneshot::channel();
        let (cfg, mut history, cut, _seen) = live_session(
            "cancel",
            dir.path(),
            vec![MockTurn::Gate {
                started,
                release,
                blocks: Vec::new(),
            }],
        );
        let messages = history.messages().to_vec();
        let live_path = history.rollout_path().unwrap().to_path_buf();
        let files = session_files(dir.path());
        let cancel = CancellationToken::new();
        let notes = Arc::new(NoteUi::default());
        let ui: Arc<dyn Ui> = notes.clone();

        let (outcome, ()) = tokio::join!(
            rewind(
                &cfg,
                &mut history,
                cut,
                AbandonedBranch::Summarize,
                &ui,
                &cancel,
            ),
            async {
                started_rx.await.unwrap();
                cancel.cancel();
            }
        );

        assert!(matches!(outcome.unwrap(), RewindOutcome::Cancelled));
        assert_eq!(history.messages(), messages);
        assert_eq!(history.rollout_path(), Some(live_path.as_path()));
        assert_eq!(session_files(dir.path()), files);
        assert!(cfg.scheduler.list().is_ok(), "the live session still runs");
        let captured = notes.0.lock().unwrap();
        assert!(
            captured.is_empty(),
            "nothing failed to write, so there is nothing to warn about: {captured:?}"
        );
        drop(captured);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// `replace_session` failing after the fork succeeded is the other exit the
    /// guard has to cover: `fresh_session` binds the successor scheduler, and a
    /// store that cannot be read fails that bind.
    #[tokio::test]
    async fn a_rewind_that_cannot_replace_the_session_leaves_no_branch() {
        let dir = temp_dir("replace-failure");
        let (mut cfg, mut history, cut, _seen) =
            live_session("replace-failure", dir.path(), Vec::new());
        let before = session_files(dir.path());
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"x").unwrap();
        cfg.scheduler = crate::scheduler::Scheduler::persistent(
            Arc::new(crate::inbox::Inbox::default()),
            crate::scheduler::DurableStore::new(
                blocker.join("scheduled_tasks.json"),
                "test".into(),
            ),
            cfg.scheduler.timezone(),
        );

        let outcome = rewind(
            &cfg,
            &mut history,
            cut,
            AbandonedBranch::Drop,
            &ui(),
            &CancellationToken::new(),
        )
        .await;
        assert!(outcome.is_err(), "the successor scheduler cannot bind");
        assert_eq!(session_files(dir.path()), before, "the fork file is gone");
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// Cancelling a rewind drops the staged fork; if another file now occupies
    /// the temp path, that file must survive the drop.
    #[tokio::test]
    async fn cancelling_a_rewind_does_not_delete_a_file_at_the_staged_path() {
        let dir = temp_dir("cancel-replaced-temp");
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let (_release, release_rx) = tokio::sync::oneshot::channel();
        let (cfg, mut history, cut, _seen) = live_session(
            "cancel-replaced-temp",
            dir.path(),
            vec![MockTurn::Gate {
                started,
                release: release_rx,
                blocks: Vec::new(),
            }],
        );
        let cancel = CancellationToken::new();
        let ui = ui();
        let cancel_for_task = cancel.clone();
        let mut replacement = None;

        let (outcome, ()) = tokio::join!(
            rewind(
                &cfg,
                &mut history,
                cut,
                AbandonedBranch::Summarize,
                &ui,
                &cancel,
            ),
            async {
                started_rx.await.unwrap();
                let staged = dir_entries(dir.path())
                    .into_iter()
                    .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("tmp"))
                    .expect("a staged fork temp file is present during the summary");
                let moved = dir.path().join("moved-during-cancel.tmp");
                std::fs::rename(&staged, &moved).unwrap();
                std::fs::write(&staged, b"innocent replacement").unwrap();
                replacement = Some(staged);
                cancel_for_task.cancel();
            }
        );

        assert!(matches!(outcome.unwrap(), RewindOutcome::Cancelled));
        let replacement = replacement.expect("replacement was written");
        assert_eq!(
            std::fs::read(&replacement).unwrap(),
            b"innocent replacement"
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A publish that fails must not have already retired the old session: its
    /// scheduler is still alive, the prepared successor is dropped, and the
    /// staged temp file is gone (no `.jsonl` or `.tmp` left behind).
    #[tokio::test]
    async fn a_failed_branch_publish_leaves_the_old_session_running() {
        let dir = temp_dir("publish-failure");
        let (cfg, mut history, cut, _seen) =
            live_session("publish-failure", dir.path(), Vec::new());
        let messages = history.messages().to_vec();
        let entries = dir_entries(dir.path());
        let cancel = CancellationToken::new();
        let ui = ui();

        let outcome = rewind_with_publish(
            &cfg,
            &mut history,
            cut,
            AbandonedBranch::Drop,
            &ui,
            &cancel,
            |_| {},
            |fork| {
                drop(fork);
                Err(std::io::Error::other("injected publish failure"))
            },
        )
        .await;

        let error = match outcome {
            Ok(_) => panic!("a failed publish must fail the rewind"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("cannot publish"), "{error:#}");
        assert!(
            format!("{error:#}").contains("injected publish failure"),
            "{error:#}"
        );
        assert_eq!(history.messages(), messages);
        assert_eq!(dir_entries(dir.path()), entries);
        assert!(cfg.scheduler.list().is_ok(), "the live session still runs");
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// The real read-only-directory failure path: the branch write still
    /// succeeds through its open handle, publication fails, the staged file's
    /// contents are cleared when it cannot be unlinked, and the old session
    /// stays alive.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_only_publish_failure_leaves_no_complete_staged_branch() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = temp_dir("read-only-publish");
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let (cfg, mut history, cut, _seen) = live_session(
            "read-only-publish",
            dir.path(),
            vec![MockTurn::Gate {
                started,
                release: release_rx,
                blocks: vec![AssistantBlock::Text {
                    text: "<summary>went iterative</summary>".into(),
                }],
            }],
        );
        let live_path = history.rollout_path().unwrap().to_path_buf();
        let messages = history.messages().to_vec();
        let files = session_files(dir.path());
        let cancel = CancellationToken::new();
        let ui = ui();

        let (outcome, ()) = tokio::join!(
            rewind(
                &cfg,
                &mut history,
                cut,
                AbandonedBranch::Summarize,
                &ui,
                &cancel,
            ),
            async {
                started_rx.await.unwrap();
                std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555))
                    .unwrap();
                release.send(()).unwrap();
            }
        );
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

        let error = match outcome {
            Ok(_) => panic!("publishing into a read-only directory must fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("cannot publish"), "{error:#}");
        assert_eq!(history.messages(), messages);
        assert_eq!(session_files(dir.path()), files);
        assert!(cfg.scheduler.list().is_ok(), "the live session still runs");
        let leftovers: Vec<PathBuf> = dir_entries(dir.path())
            .into_iter()
            .filter(|path| *path != live_path)
            .collect();
        assert_eq!(leftovers.len(), 1, "{leftovers:?}");
        assert_eq!(
            leftovers[0].extension().and_then(|ext| ext.to_str()),
            Some("tmp")
        );
        assert_eq!(
            std::fs::metadata(&leftovers[0]).unwrap().len(),
            0,
            "an undeletable temp file must not keep the staged transcript"
        );
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A memory-only branch has no transcript to resume from; its scheduler
    /// must not accept durable jobs that would become unreachable orphans.
    #[tokio::test]
    async fn a_memory_only_rewind_branch_cannot_create_durable_jobs() {
        let dir = temp_dir("memory-only-scheduler");
        let (mut cfg, mut history, cut, _seen) = live_session(
            "memory-only-scheduler",
            dir.path(),
            vec![MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "<summary>went iterative</summary>".into(),
            }])],
        );
        let timezone = cfg.scheduler.timezone();
        let store_path = dir.path().join("scheduled_tasks.json");
        cfg.scheduler = crate::scheduler::Scheduler::persistent(
            Arc::clone(&cfg.inbox),
            crate::scheduler::DurableStore::new(store_path.clone(), "test".into()),
            timezone,
        );
        cfg.scheduler.bind_owner(LIVE_ID).unwrap();

        let outcome = rewind_with_publish(
            &cfg,
            &mut history,
            cut,
            AbandonedBranch::Summarize,
            &ui(),
            &CancellationToken::new(),
            |branch| branch.inject_append_failure(),
            |_| panic!("a memory-only branch must not be published"),
        )
        .await
        .unwrap();
        let rewound = rewound(outcome);
        assert!(rewound.history.rollout_path().is_none());
        assert!(
            rewound
                .notes
                .iter()
                .any(|note| note.contains("running in memory only")),
            "{:?}",
            rewound.notes
        );
        let error = rewound
            .cfg
            .scheduler
            .create("0 9 * * *", "stand-up", true, /*durable*/ true, None)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("durable scheduler storage is unavailable"),
            "{error:#}"
        );
        assert!(
            rewound
                .cfg
                .scheduler
                .create("0 9 * * *", "later", true, /*durable*/ false, None)
                .is_ok()
        );
        // `/clear` writes a real transcript, so the new session can use the
        // retained durable store again.
        let cleared = crate::commands::start_fresh_session(&rewound.cfg, &ui())
            .await
            .unwrap();
        assert!(cleared.history.rollout_path().is_some());
        cleared
            .cfg
            .scheduler
            .create(
                "0 10 * * *",
                "stand-up after clear",
                true,
                /*durable*/ true,
                None,
            )
            .unwrap();
        drop(cleared);
        drop(rewound);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A branch whose write failed no longer holds its writer (and lease);
    /// publishing it would expose the file under an id this process is still
    /// using only in memory.
    #[test]
    fn a_branch_that_lost_its_lease_is_not_published() {
        let dir = temp_dir("branch-no-lease");
        let cfg = TestConfig::new("branch-no-lease")
            .dirs(dir.path())
            .build()
            .test_clone();
        let source = session_path(dir.path(), "20260101-000001");
        let mut seed = History::new(dir.path().to_path_buf());
        seed.attach_rollout(
            Rollout::new_with_initial_route(source.clone(), &cfg.provider_route).unwrap(),
        );
        seed.record(Message::user_text("one"));
        drop(seed);

        let (staged, read) =
            stage_fork_for_writing(&source, None, dir.path(), /*source_is_live*/ false).unwrap();
        let destination = staged.destination().to_path_buf();
        let resumed = read.recover_for_writing().unwrap();
        let mut branch = History::new(dir.path().to_path_buf());
        branch.attach_rollout(resumed.rollout);
        branch.record(Message::user_text("recorded"));
        branch.inject_append_failure();
        branch.record(Message::user_text("lost"));
        assert!(branch.rollout_path().is_none());

        publish_branch(&branch, staged, |_| {
            panic!("a branch without a lease must not be published")
        })
        .unwrap();
        assert!(!destination.exists());
        assert_eq!(dir_entries(dir.path()), vec![source]);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// A failed rewind leaves the user on the old session, so a write that
    /// session already lost has to be said now: the turn loop would only say it
    /// at the next boundary, which the user may never reach.
    #[tokio::test]
    async fn a_failed_rewind_reports_a_lost_old_session_write() {
        let dir = temp_dir("rewind-failed-warning");
        let (cfg, mut history, cut, _) =
            live_session("rewind-failed-warning", dir.path(), Vec::new());
        history.inject_append_failure();
        history.record(Message::user_text("this write is lost"));
        assert!(history.rollout_path().is_none());
        let notes = Arc::new(NoteUi::default());
        let ui: Arc<dyn Ui> = notes.clone();

        let error = match rewind(
            &cfg,
            &mut history,
            cut,
            AbandonedBranch::Drop,
            &ui,
            &CancellationToken::new(),
        )
        .await
        {
            Ok(_) => panic!("expected the rewind to refuse"),
            Err(error) => error,
        };
        // The session is no longer being saved, so there is nothing to rewind.
        assert!(error.to_string().contains("not being saved"), "{error}");
        let notes = notes.0.lock().unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("session persistence failed"), "{notes:?}");
        drop(notes);
        assert!(history.take_persistence_failure().is_none());
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// Rewinding without a summary sends nothing and adds nothing.
    #[tokio::test]
    async fn a_plain_rewind_sends_no_request() {
        let dir = temp_dir("drop");
        let (cfg, mut history, cut, seen) = live_session("drop", dir.path(), Vec::new());

        let rewound = rewound(
            rewind(
                &cfg,
                &mut history,
                cut,
                AbandonedBranch::Drop,
                &ui(),
                &CancellationToken::new(),
            )
            .await
            .unwrap(),
        );

        assert_eq!(rewound.history.messages(), first_turn());
        assert_eq!(rewound.notes, Vec::<String>::new());
        assert!(seen.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// Fork the live session's file at a cut, derive the sessions dir from the
    /// rollout path, and hand back the branch's id and truncated messages
    /// (which `rebase` then installs). The branch stays invisible until it is
    /// published.
    #[test]
    fn fork_here_branches_the_live_session_at_a_cut() {
        let dir = temp_dir("forkhere");
        let session = dir.path().join("session.jsonl");
        let mut history = History::new(dir.path().to_path_buf());
        history.attach_rollout(Rollout::new(session.clone()));
        history.record(Message::user_text("one"));
        history.record(text("done"));
        history.record(Message::user_text("two"));
        history.record(text("bye"));

        // Route receipt + two messages keeps the first turn only.
        let (id, resumed, staged) = fork_here(&history, 3).unwrap();
        assert_ne!(id, "session");
        assert!(!session_path(dir.path(), &id).exists());
        assert_eq!(
            resumed.messages(),
            vec![Message::user_text("one"), text("done")]
        );
        staged.publish().unwrap();
        assert!(session_path(dir.path(), &id).exists());
    }
}
