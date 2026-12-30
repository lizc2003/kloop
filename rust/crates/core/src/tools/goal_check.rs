//! Running a `/goal` check (plan 334): the same gate and the same foreground
//! run a model `bash` call gets, with the exit status handed back as a value.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::ToolCtx;
use super::bash;
use super::dispatch::Interrupted;
use super::unless_stopped;
use crate::agent::Ui;
use crate::config::Config;
use crate::event::Event;
use crate::permissions::ApprovalScope;
use crate::permissions::Approver;
use crate::permissions::ConfirmRequest;
use crate::permissions::Decision;
use crate::permissions::Refusal;
use crate::permissions::SandboxGrants;

/// How much of the end of the check's output a continuation message carries.
const OUTPUT_TAIL_CHARS: usize = 8_000;

const CONSENT_NOTICE: &str = "/goal check: kloop runs this command again after every turn. Allowing it once covers those runs until the goal ends.";

const ASK_RULE_NOTICE: &str = "/goal check: kloop runs this command again after every turn, and asks every time because an ask rule covers it.";

/// What the user already allowed for one goal's check. Each goal has its own
/// and its command never changes, so an answer can only ever cover that exact
/// command. Answers are matched on what they grant: a sandbox prompt about
/// another directory is a new question, one about the same directory with
/// different evidence is not. In another directory the same text can run another
/// script, so an answer holds only where it was given; a worktree's id would not
/// do, as a session can move within one. The gate above the prompt — deny rules, sensitive
/// paths — still judges every run, and an ask rule still asks on every run.
#[derive(Default)]
pub(crate) struct CheckConsent {
    allowed: Mutex<Vec<Granted>>,
}

#[derive(PartialEq, Eq)]
struct Granted {
    cwd: PathBuf,
    /// Names the kind of question and, for a hazard, which one.
    description: String,
    grant: Option<SandboxGrants>,
}

struct ConsentApprover {
    cwd: PathBuf,
    consent: Arc<CheckConsent>,
    user: Arc<dyn Approver>,
}

impl Approver for ConsentApprover {
    fn confirm(
        &self,
        mut request: ConfirmRequest,
    ) -> Pin<Box<dyn Future<Output = Decision> + Send + '_>> {
        Box::pin(async move {
            let mut tell = |text: &str| {
                request.notice = Some(match request.notice.take() {
                    Some(notice) => format!("{notice}\n{text}"),
                    None => text.to_string(),
                });
            };
            if request.always_ask {
                tell(ASK_RULE_NOTICE);
                return self.user.confirm(request).await;
            }
            // Directories are listed in the order the kernel reported them, which
            // differs between runs of one command.
            let mut grant = request.grant.clone();
            if let Some(grant) = &mut grant {
                grant.writable.sort();
            }
            let granted = Granted {
                cwd: self.cwd.clone(),
                description: request.description.clone(),
                grant,
            };
            if self.consent.allowed.lock().unwrap().contains(&granted) {
                return Decision::Allow(ApprovalScope::Once);
            }
            tell(CONSENT_NOTICE);
            // Once already lasts as long as the goal. A wider answer would
            // outlive it, so none is offered.
            request.approval_scopes = vec![ApprovalScope::Once];
            request.remember_rules = None;
            match self.user.confirm(request).await {
                Decision::Allow(ApprovalScope::Once) => {
                    self.consent.allowed.lock().unwrap().push(granted);
                    Decision::Allow(ApprovalScope::Once)
                }
                // Not on offer. The gate would take it: it compares with the
                // scopes it offered before this narrowed them.
                Decision::Allow(ApprovalScope::WorkspaceSession | ApprovalScope::Project) => {
                    Decision::Deny
                }
                refused @ (Decision::Deny | Decision::Stop) => refused,
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckStatus {
    Exit(i32),
    Signal,
    TimedOut,
}

impl std::fmt::Display for CheckStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exit(code) => write!(f, "exit status {code}"),
            Self::Signal => f.write_str("killed by a signal"),
            Self::TimedOut => write!(f, "timed out after {}s", bash::MAX_TIMEOUT_MS / 1000),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GoalCheck {
    /// Exit status 0, with nothing refused by the sandbox on the way.
    Passed,
    Failed {
        status: CheckStatus,
        output: String,
    },
    /// The command was refused or never got a fair run, so its result says
    /// nothing about the goal.
    Unavailable(String),
    Interrupted,
}

/// Run `command` once in the session's current workspace. Like a `/name` `!cmd`
/// this happens outside any turn: no tool row, no hooks, no approval record.
pub(crate) async fn run_goal_check(
    cfg: &Arc<Config>,
    command: &str,
    consent: Arc<CheckConsent>,
    ui: &dyn Ui,
    cancel: &CancellationToken,
) -> GoalCheck {
    let ctx = ToolCtx::harness(Arc::clone(cfg), cancel.clone());
    let mut workspace = cfg.effective_workspace();
    let cwd = workspace.cwd.clone();
    workspace.permissions = Arc::new(
        workspace
            .permissions
            .with_approver(|user| Arc::new(ConsentApprover { cwd, consent, user })),
    );
    let input = json!({ "command": command });
    let facts = super::analyze_shell_call("bash", &input);
    let asking = workspace.permissions.check_call_with_resolved_path(
        "bash",
        &input,
        None,
        None,
        ctx.depth,
        bash::execution_context("bash", &workspace, cfg),
        facts.as_deref(),
    );
    let verdict = match unless_stopped(&ctx, asking).await {
        Ok(Some(Ok(verdict))) => verdict,
        Ok(Some(Err(Refusal::Denied(reason)))) => return GoalCheck::Unavailable(reason),
        Ok(Some(Err(Refusal::Stopped)) | None) => {
            return GoalCheck::Unavailable("you did not allow it".into());
        }
        Err(_) => return GoalCheck::Interrupted,
    };
    if let Some(notice) = &verdict.notice {
        ui.emit(&Event::Note(notice.message.clone()));
    }
    let run = bash::run_foreground_bash(
        command,
        None,
        Some(bash::MAX_TIMEOUT_MS),
        bash::sandbox_for(&verdict, &workspace),
        &ctx,
        &workspace,
        &verdict,
        facts.as_deref(),
        bash::OnForegroundTimeout::Kill,
    )
    .await;
    match run {
        Ok(run) if run.sandbox_blocked => GoalCheck::Unavailable(format!(
            "the sandbox blocked part of it\n{}",
            run.output.tail(OUTPUT_TAIL_CHARS)
        )),
        Ok(run) if run.success => GoalCheck::Passed,
        Ok(run) => GoalCheck::Failed {
            status: run
                .output
                .code()
                .map_or(CheckStatus::Signal, CheckStatus::Exit),
            output: run.output.tail(OUTPUT_TAIL_CHARS),
        },
        Err(error) => match error.downcast::<bash::TimedOut>() {
            Ok(timed_out) => GoalCheck::Failed {
                status: CheckStatus::TimedOut,
                output: timed_out.tail(OUTPUT_TAIL_CHARS),
            },
            Err(error) if error.is::<Interrupted>() => GoalCheck::Interrupted,
            Err(error) => GoalCheck::Unavailable(format!("{error:#}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Script(Mutex<Vec<Decision>>);

    impl Approver for Script {
        fn confirm(
            &self,
            request: ConfirmRequest,
        ) -> Pin<Box<dyn Future<Output = Decision> + Send + '_>> {
            assert_eq!(
                (request.approval_scopes, request.remember_rules),
                (vec![ApprovalScope::Once], None)
            );
            Box::pin(async move { self.0.lock().unwrap().remove(0) })
        }
    }

    /// The evidence in a sandbox prompt differs between runs of one command; the
    /// directory it asks for is what was answered.
    #[tokio::test]
    async fn an_answer_covers_the_same_grant_whatever_the_evidence() {
        let write = |dirs: &[&str]| {
            Some(SandboxGrants {
                network: false,
                writable: dirs.iter().map(PathBuf::from).collect(),
            })
        };
        let once = Decision::Allow(ApprovalScope::Once);
        let user = Arc::new(Script(Mutex::new(vec![
            once,
            once,
            once,
            Decision::Deny,
            once,
        ])));
        let approver = ConsentApprover {
            cwd: "/".into(),
            consent: Arc::default(),
            user: user.clone(),
        };
        let mut left = Vec::new();
        for (description, grant, evidence) in [
            ("sandbox", write(&["/a, /b"]), "file-write-create"),
            ("sandbox", write(&["/a, /b"]), "file-write-data"),
            ("sandbox", write(&["/a", "/b"]), "file-write-create"),
            ("sandbox", write(&["/b", "/a"]), "file-write-create"),
            ("sandbox", write(&["/b"]), "file-write-create"),
            ("full access", None, "unclassified"),
            ("full access", None, "unclassified"),
            ("full access", None, "unclassified"),
        ] {
            let request = ConfirmRequest {
                description: description.into(),
                grant,
                notice: Some(evidence.into()),
                ..Default::default()
            };
            approver.confirm(request).await;
            left.push(user.0.lock().unwrap().len());
        }
        // Asked: one directory with a comma in its name, not that one again, two
        // directories that read the same, not those in another order, /b, full
        // access (No), again, then covered.
        assert_eq!(left, [4, 4, 3, 3, 2, 1, 0, 0]);
    }

    /// A server client can send any decision, whatever it was offered.
    #[tokio::test]
    async fn an_answer_wider_than_offered_is_refused_and_not_kept() {
        let wide = [ApprovalScope::Project, ApprovalScope::WorkspaceSession];
        let approver = ConsentApprover {
            cwd: "/".into(),
            consent: Arc::default(),
            user: Arc::new(Script(Mutex::new(wide.map(Decision::Allow).to_vec()))),
        };
        let request = ConfirmRequest {
            approval_scopes: vec![ApprovalScope::Once, ApprovalScope::Project],
            remember_rules: Some(vec!["bash(sh *)".into()]),
            ..Default::default()
        };
        for _ in wide {
            assert_eq!(approver.confirm(request.clone()).await, Decision::Deny);
        }
    }
}
