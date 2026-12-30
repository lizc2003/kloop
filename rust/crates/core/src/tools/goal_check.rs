//! Running a `/goal` check (plan 334): the same gate and the same foreground
//! run a model `bash` call gets, with the exit status handed back as a value.

use std::future::Future;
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
use crate::permissions::Approver;
use crate::permissions::ConfirmRequest;
use crate::permissions::Decision;
use crate::permissions::Refusal;

/// How much of the end of the check's output a continuation message carries.
const OUTPUT_TAIL_CHARS: usize = 8_000;

const CONSENT_NOTICE: &str = "/goal check: kloop runs this command again after every turn. Allowing it once covers those runs until the goal ends.";

/// What the user already allowed for one goal's check. Each goal has its own
/// and its command never changes, so an answer can only ever cover that exact
/// command. Answers are matched on what they grant: a sandbox prompt about
/// another directory is a new question, one about the same directory with
/// different evidence is not. The gate above the prompt — deny rules, sensitive
/// paths — still judges every run.
#[derive(Default)]
pub(crate) struct CheckConsent {
    allowed: Mutex<Vec<Granted>>,
}

#[derive(PartialEq, Eq)]
struct Granted {
    /// Names the kind of question and, for a hazard, which one.
    description: String,
    grant: Option<String>,
}

struct ConsentApprover {
    consent: Arc<CheckConsent>,
    user: Arc<dyn Approver>,
}

impl Approver for ConsentApprover {
    fn confirm(
        &self,
        mut request: ConfirmRequest,
    ) -> Pin<Box<dyn Future<Output = Decision> + Send + '_>> {
        Box::pin(async move {
            let granted = Granted {
                description: request.description.clone(),
                grant: request.grant.clone(),
            };
            if self.consent.allowed.lock().unwrap().contains(&granted) {
                return Decision::Allow(crate::permissions::ApprovalScope::Once);
            }
            request.notice = Some(match request.notice.take() {
                Some(notice) => format!("{notice}\n{CONSENT_NOTICE}"),
                None => CONSENT_NOTICE.to_string(),
            });
            let decision = self.user.confirm(request).await;
            if matches!(decision, Decision::Allow(_)) {
                self.consent.allowed.lock().unwrap().push(granted);
            }
            decision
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
    workspace.permissions = Arc::new(
        workspace
            .permissions
            .with_approver(|user| Arc::new(ConsentApprover { consent, user })),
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
    use crate::permissions::ApprovalScope;

    struct Script(Mutex<Vec<Decision>>);

    impl Approver for Script {
        fn confirm(
            &self,
            _request: ConfirmRequest,
        ) -> Pin<Box<dyn Future<Output = Decision> + Send + '_>> {
            Box::pin(async move { self.0.lock().unwrap().remove(0) })
        }
    }

    /// The evidence in a sandbox prompt differs between runs of one command; the
    /// directory it asks for is what was answered.
    #[tokio::test]
    async fn an_answer_covers_the_same_grant_whatever_the_evidence() {
        let once = Decision::Allow(ApprovalScope::Once);
        let user = Arc::new(Script(Mutex::new(vec![once, once, Decision::Deny, once])));
        let approver = ConsentApprover {
            consent: Arc::default(),
            user: user.clone(),
        };
        let mut left = Vec::new();
        for (description, grant, evidence) in [
            ("sandbox", Some("write /a"), "file-write-create"),
            ("sandbox", Some("write /a"), "file-write-data"),
            ("sandbox", Some("write /b"), "file-write-create"),
            ("full access", None, "unclassified"),
            ("full access", None, "unclassified"),
            ("full access", None, "unclassified"),
        ] {
            let request = ConfirmRequest {
                description: description.into(),
                grant: grant.map(str::to_string),
                notice: Some(evidence.into()),
                ..Default::default()
            };
            approver.confirm(request).await;
            left.push(user.0.lock().unwrap().len());
        }
        // Asked: /a, not /a again, /b, full access (No), again, then covered.
        assert_eq!(left, [3, 3, 2, 1, 0, 0]);
    }
}
