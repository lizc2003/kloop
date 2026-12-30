//! The session driver: one place that owns a session's `Config`, `History` and
//! provider state, and turns one front-end input into one state transition.
//!
//! Front-ends keep what is theirs — the event loop, the cancellation token, the
//! shape of their turn bracket (the TUI's `TurnEnded`, the server's
//! `turn/completed`, the headless NDJSON stream) and the rendering. What they
//! do not keep is a second copy of the rules: what gets staged, what a slash
//! command or a skill expansion turns into, when an idle inbox owes a delivery
//! turn, and how a session is torn down. Those live here, so the four front-ends
//! cannot drift apart on the parts a test can compare.
//!
//! A turn is a staged input. Anything that ends before the model produced
//! anything — the user's Esc, a provider that never answered — leaves the
//! session exactly as it was, and the input comes back on [`TurnReport`] for
//! the front-end that has somewhere to put it.

use std::sync::Arc;

use kloop_protocol::ActiveProviderRoute;
use kloop_protocol::ContentBlock;
use kloop_protocol::Message;
use kloop_protocol::ReasoningContinuity;
use kloop_protocol::RoutePickerStage;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::agent::EndReason;
use crate::agent::TurnOutcome;
use crate::agent::Ui;
use crate::agent::run_turn;
use crate::agent::run_turn_with_input;
use crate::commands;
use crate::config::Config;
use crate::event::Event;
use crate::event::GoalEnd;
use crate::event::GoalUpdate;
use crate::event::PausedBy;
use crate::goal::Finding;
use crate::goal::Goal;
use crate::goal::GoalAction;
use crate::goal::GoalSpec;
use crate::goal::Judgement;
use crate::goal::ask_model;
use crate::history::History;
use crate::history::ProviderSwitchError;
use crate::provider_route::EffortRequest;
use crate::provider_route::SessionProviderState;
use crate::provider_route::SwitchError;
use crate::provider_route::SwitchOutcome;
use crate::rewind::AbandonedBranch;
use crate::rewind::RewindOutcome;
use crate::tools::CheckConsent;
use crate::tools::CheckStatus;
use crate::tools::GoalCheck;
use crate::tools::run_goal_check;

/// One thing a front-end asks the session to do. The front-end's own message
/// types map onto this: a submitted line, a parked slash command, a delivery
/// turn the idle inbox owes.
#[derive(Debug)]
pub enum Input {
    /// The user's text (and images). Staged, never recorded up front: an
    /// interrupt before the model produces anything takes the whole turn back.
    Message {
        text: String,
        images: Vec<ContentBlock>,
    },
    /// A `/…` line. The command may produce output, ask for a new session,
    /// change the route, or expand a skill into a turn.
    Command { line: String },
    /// A delivery turn: the pending inbox items are the input, and there is no
    /// new text to stage. An empty inbox means the turn was already raced.
    Wake,
}

/// What one dispatch did, in the terms a front-end reports it.
#[derive(Debug)]
pub enum Report {
    /// A turn ran. `None` when a wake found the inbox already drained.
    Turn(Option<TurnReport>),
    Command(CommandReport),
}

#[derive(Debug)]
pub struct TurnReport {
    pub outcome: TurnOutcome,
    /// The input, when an interrupt before the model produced anything took the
    /// whole turn back. The front-end owns where it goes (a composer, a
    /// discarded client turn, or nowhere at all).
    pub returned: Option<Message>,
    /// Whether the agent loop ran. A cancelled command expansion reports an
    /// aborted turn without entering it, so the inbox it did not drain still
    /// owes a re-announcement.
    pub entered_loop: bool,
}

#[derive(Debug)]
pub struct CommandReport {
    pub output: String,
    /// `/exit`: the interactive front-ends quit. The server refuses instead.
    pub quit: bool,
    /// `/clear`: the front-end decides whether it may switch and then calls
    /// [`SessionDriver::start_fresh_session`]. The command itself has not
    /// touched the session.
    pub new_session: bool,
    /// The driver already rebuilt its `Config`; the front-end only has to
    /// refresh its display of the route.
    pub route_changed: bool,
    pub open_picker: Option<RoutePickerStage>,
    /// A skill expanded into a prompt and this turn ran it.
    pub turn: Option<TurnReport>,
}

/// The idle provider transaction's answer (`thread/provider/switch`).
#[derive(Debug)]
pub struct SwitchReport {
    pub route: ActiveProviderRoute,
    pub continuity: ReasoningContinuity,
    /// `false` when the switch was a no-op; nothing was shown or persisted.
    pub changed: bool,
}

/// A `/provider …` idle transaction's answer: the text the user sees, and the
/// route when the command changed it.
#[derive(Debug)]
pub struct ProviderCommandReport {
    pub output: String,
    pub route: Option<ActiveProviderRoute>,
}

/// The session `/clear` switched to, with the lines retiring the old one left
/// for the front-end to show.
pub struct FreshSessionReport {
    pub session_id: String,
    pub report: Vec<String>,
}

/// A rewind onto a fork cut: the branch's messages, and what leaving the old
/// branch behind has to say.
pub enum RewindReport {
    Rewound {
        session_id: String,
        report: Vec<String>,
        notes: Vec<String>,
        messages: Vec<Message>,
    },
    /// Cancelled while summarizing; the session is as it was.
    Cancelled,
}

impl Report {
    /// Whether this operation entered the agent loop, whose round boundaries
    /// drain the inbox. A command does not; a skill expansion does.
    pub fn drained_inbox(&self) -> bool {
        match self {
            Self::Turn(Some(turn)) => turn.entered_loop,
            Self::Turn(None) => false,
            Self::Command(command) => command.turn.as_ref().is_some_and(|turn| turn.entered_loop),
        }
    }

    /// The reason the operation ended, as the front-end's bracket reports it.
    /// A wake that found nothing still has to clear the busy state.
    pub fn reason(&self) -> EndReason {
        match self {
            Self::Turn(Some(turn)) => turn.outcome.reason.clone(),
            Self::Turn(None) => EndReason::Completed,
            Self::Command(command) => command
                .turn
                .as_ref()
                .map_or(EndReason::Completed, |turn| turn.outcome.reason.clone()),
        }
    }
}

/// The token every task in a session is bounded by, plus the shutdown report:
/// one shape for the four front-ends and `/clear`.
#[derive(Debug)]
pub struct ShutdownReport {
    /// Detached work still running when the shutdown began.
    pub running: usize,
    /// Work that missed the bounded reap deadline.
    pub missed: usize,
    /// The kept-worktree note, when the session left a tree behind.
    pub worktree: Option<String>,
}

pub struct SessionDriver {
    cfg: Arc<Config>,
    history: History,
    provider: Arc<SessionProviderState>,
    /// `--image` blocks, which ride the first user message. Taken once.
    launch_images: Vec<ContentBlock>,
    /// Inbox activity as this driver has seen it: lets it tell "a command left
    /// the queue alone" from "a model turn already drained this batch".
    activity: watch::Receiver<u64>,
    /// The session's one `/goal`, active or paused.
    goal: Option<Goal>,
}

/// What a `/goal` line comes to once the driver has carried it out.
enum GoalReply {
    Output(String),
    /// The goal is set; its text is the first turn's input.
    Start(String),
    /// Interrupted before anything was set.
    Cancelled,
}

impl SessionDriver {
    /// Take the session's state. The route timeline the history carries is the
    /// source of truth; a history with no rollout yet (a test, or an ephemeral
    /// session) starts from the Config's route.
    pub fn new(
        cfg: Arc<Config>,
        mut history: History,
        launch_images: Vec<ContentBlock>,
    ) -> Result<Self, SwitchError> {
        let provider = provider_state_for(&cfg, &history)?;
        let activity = cfg.inbox.subscribe_activity();
        let goal = history
            .take_saved_goal()
            .map(|(record, judged)| Goal::restored(record, judged));
        Ok(Self {
            cfg,
            history,
            provider,
            launch_images,
            activity,
            goal,
        })
    }

    pub fn cfg(&self) -> &Arc<Config> {
        &self.cfg
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    /// Where the session's goal stands, for a front-end that starts on a
    /// reopened session. Later changes arrive as [`Event::GoalUpdated`].
    pub fn goal(&self) -> Option<GoalUpdate> {
        self.goal.as_ref().map(Goal::update)
    }

    /// What to tell the user of a reopened session about the goal it still has.
    pub fn restored_goal_note(&self) -> Option<String> {
        self.goal.as_ref().and_then(Goal::restored_note)
    }

    /// Hand the front end a write failure the driver is still carrying. An idle
    /// transaction answers a front-end request with its own error and returns,
    /// so without this the fact that the session stopped saving would wait for
    /// a turn boundary the user may never reach.
    pub fn report_persistence_warning(&mut self, ui: &dyn Ui) {
        crate::agent::report_persistence_warning(&mut self.history, ui);
    }

    pub fn provider_state(&self) -> &Arc<SessionProviderState> {
        &self.provider
    }

    /// Run one input to completion. The driver records its own activity
    /// baseline first, so [`Self::reannounce_if_owed`] after the call can tell
    /// what arrived while the operation ran.
    pub async fn dispatch(
        &mut self,
        input: Input,
        ui: &Arc<dyn Ui>,
        cancel: &CancellationToken,
    ) -> Report {
        // Anything already pending belongs to the batch this operation starts
        // for (or to a turn that already drained it), not to this operation.
        let _ = self.activity.borrow_and_update();
        let report = match input {
            Input::Message { text, images } => {
                Report::Turn(Some(self.run_message(text, images, ui, cancel).await))
            }
            Input::Command { line } => Report::Command(self.run_command(&line, ui, cancel).await),
            Input::Wake => {
                if self.cfg.inbox.is_empty() {
                    return Report::Turn(None);
                }
                let outcome = run_turn(&self.cfg, &mut self.history, ui, cancel, 0).await;
                Report::Turn(Some(TurnReport {
                    outcome,
                    returned: None,
                    entered_loop: true,
                }))
            }
        };
        // Before the check below: an interrupt pauses the goal, and the turn it
        // had queued must not count as work the idle session still owes.
        self.settle_goal(&report, ui, cancel).await;
        // A delivery turn that was interrupted before its first drain still owns
        // the queue, but dispatch already consumed the activity that started it.
        // Without a fresh signal the idle front-end would never look again.
        if report.reason() == EndReason::Aborted && !self.cfg.inbox.is_empty() {
            self.cfg.inbox.notify_activity();
        }
        report
    }

    /// What the turn that just ended means for the goal: ask whether it is met,
    /// and queue the next turn when it is not. The front-end is still busy
    /// while this runs, so the same key that interrupts a turn interrupts it.
    async fn settle_goal(&mut self, report: &Report, ui: &Arc<dyn Ui>, cancel: &CancellationToken) {
        let turn = match report {
            Report::Turn(turn) => turn.as_ref(),
            Report::Command(command) => command.turn.as_ref(),
        };
        let (Some(turn), Some(goal)) = (turn, self.goal.as_mut()) else {
            return;
        };
        if !goal.is_active() {
            return;
        }
        if let Some((reason, by)) = crate::goal::pause_reason(&turn.outcome.reason) {
            let note = goal.pause(reason, by);
            self.cfg.inbox.withdraw_goal();
            self.goal_changed(ui.as_ref());
            ui.emit(&Event::Note(note));
            return;
        }
        goal.count_turn();
        // Its result starts the next turn on its own, and that one is judged.
        // Background shells do not count: a dev server may never exit. At the
        // limit there is no next turn to leave it to, and an interrupt that came
        // while a post_turn hook ran has to pause the goal, which judging does.
        if self.cfg.background_executions.will_deliver()
            && !goal.at_turn_limit()
            && !cancel.is_cancelled()
        {
            self.goal_changed(ui.as_ref());
            return;
        }
        let used_tools = turn.outcome.used_tools;
        let note = self.judge_goal(used_tools, ui, cancel).await;
        ui.emit(&Event::Note(note));
    }

    /// Find out whether the goal is met and act on it. Returns what to tell the
    /// user.
    async fn judge_goal(
        &mut self,
        used_tools: bool,
        ui: &Arc<dyn Ui>,
        cancel: &CancellationToken,
    ) -> String {
        let goal = self.goal.as_mut().expect("only called with a goal");
        let finding = match goal.check() {
            Some(command) => {
                let consent = goal.consent();
                let check = run_goal_check(&self.cfg, command, consent, ui.as_ref(), cancel).await;
                Finding::from_check(command, check)
            }
            None => Finding::from_model(
                ask_model(&self.cfg, &mut self.history, goal.question(), cancel).await,
            ),
        };
        // An interrupt after the command exited, or after the judge answered,
        // arrives too late to stop either, but no turn may start after it. One
        // that found the goal met still ends it.
        let finding = match finding {
            Finding::NotMet { .. } if cancel.is_cancelled() => {
                Finding::Interrupted("you interrupted it before its next turn")
            }
            finding => finding,
        };
        let shells = self.cfg.background_shells.running_ids();
        self.cfg.inbox.withdraw_goal();
        match goal.settle(finding, used_tools, self.history.mark(), &shells) {
            Judgement::Ended { note, end } => {
                self.goal_ended(end, ui.as_ref());
                note
            }
            Judgement::Paused { note } => {
                self.goal_changed(ui.as_ref());
                note
            }
            Judgement::Continue { note, item } => {
                self.goal_changed(ui.as_ref());
                self.cfg.inbox.push(item);
                note
            }
        }
    }

    /// A failed write is reported here: the turn's own report is behind us, and
    /// after a goal that ended or paused there may never be another one.
    fn save_goal(&mut self, ui: &dyn Ui) {
        let now = self.history.mark();
        self.history
            .record_goal(self.goal.as_ref().map(|goal| goal.record(now)));
        self.report_persistence_warning(ui);
    }

    /// Save the goal as it now stands and tell the front-end.
    fn goal_changed(&mut self, ui: &dyn Ui) {
        self.save_goal(ui);
        if let Some(goal) = &self.goal {
            ui.emit(&Event::GoalUpdated(goal.update()));
        }
    }

    fn goal_ended(&mut self, end: GoalEnd, ui: &dyn Ui) {
        self.goal = None;
        self.save_goal(ui);
        ui.emit(&Event::GoalUpdated(GoalUpdate::Ended(end)));
    }

    async fn run_goal_action(
        &mut self,
        action: GoalAction,
        ui: &Arc<dyn Ui>,
        cancel: &CancellationToken,
    ) -> GoalReply {
        match action {
            GoalAction::Show => GoalReply::Output(match &self.goal {
                Some(goal) => goal.describe(),
                None => format!("no goal is set\n{}", commands::GOAL_USAGE),
            }),
            GoalAction::Clear => GoalReply::Output(match self.goal {
                Some(_) => {
                    self.cfg.inbox.withdraw_goal();
                    self.goal_ended(GoalEnd::Cleared, ui.as_ref());
                    "goal cleared".into()
                }
                None => "no goal is set".into(),
            }),
            // An active goal takes the same path, so this also restarts a stuck
            // one.
            GoalAction::Resume => {
                let Some(goal) = self.goal.as_mut() else {
                    return GoalReply::Output("no goal is set".into());
                };
                goal.restart();
                GoalReply::Output(match goal.check() {
                    // Gives the turn a current result to work from, and notices
                    // a goal the user finished by hand.
                    Some(_) => self.judge_goal(/*used_tools*/ true, ui, cancel).await,
                    // A judge reads the conversation, which says no more now
                    // than when the goal paused.
                    None => {
                        let shells = self.cfg.background_shells.running_ids();
                        self.cfg.inbox.withdraw_goal();
                        self.cfg.inbox.push(goal.resumed(&shells));
                        self.goal_changed(ui.as_ref());
                        "goal resumed".into()
                    }
                })
            }
            GoalAction::Set(spec) => self.set_goal(spec, ui, cancel).await,
        }
    }

    /// Set a goal; one with a check only if that fails right now, because a
    /// check that already passes would call the goal met after the first turn
    /// whatever that turn did. Until then an existing goal stays as it was.
    async fn set_goal(
        &mut self,
        spec: GoalSpec,
        ui: &Arc<dyn Ui>,
        cancel: &CancellationToken,
    ) -> GoalReply {
        let consent = Arc::new(CheckConsent::default());
        let Some(check) = &spec.check else {
            let model = self
                .cfg
                .provider_route
                .primary_attempt()
                .model()
                .to_string();
            return self.start_goal(
                spec,
                consent,
                &format!("a separate request to {model} judges it after every turn"),
                ui,
            );
        };
        let command = crate::goal::note_text(check);
        let check =
            run_goal_check(&self.cfg, check, Arc::clone(&consent), ui.as_ref(), cancel).await;
        let refused = |why: String| GoalReply::Output(format!("goal not set: {why}"));
        let status = match check {
            GoalCheck::Interrupted => return GoalReply::Cancelled,
            GoalCheck::Passed => {
                return refused(format!(
                    "`{command}` already passes, so it cannot tell when the goal is met"
                ));
            }
            GoalCheck::Unavailable(reason) => {
                return refused(format!("`{command}` could not run: {reason}"));
            }
            // The shell's own codes for "found but not executable" and "not found".
            GoalCheck::Failed {
                status: status @ CheckStatus::Exit(126 | 127),
                output,
            } => {
                return refused(format!(
                    "`{command}` is not a command that can run ({status})\n{output}"
                ));
            }
            GoalCheck::Failed { status, output: _ } => status,
        };
        self.start_goal(
            spec,
            consent,
            &format!("`{command}` fails now ({status}) and runs again after every turn"),
            ui,
        )
    }

    fn start_goal(
        &mut self,
        spec: GoalSpec,
        consent: Arc<CheckConsent>,
        how: &str,
        ui: &Arc<dyn Ui>,
    ) -> GoalReply {
        ui.emit(&Event::Note(format!(
            "goal set: {how}. kloop keeps working until it is met; interrupt a turn to pause"
        )));
        self.cfg.inbox.withdraw_goal();
        let objective = spec.objective.clone();
        self.goal = Some(Goal::new(spec, consent, self.history.mark()));
        self.goal_changed(ui.as_ref());
        GoalReply::Start(objective)
    }

    /// Whether an idle front-end should re-announce the inbox after an
    /// operation. A command never drains it, so anything left is work to pick
    /// up. A model turn drains at its round boundaries — re-announcing the very
    /// batch it started for would retry a turn that failed before its first
    /// request forever, so only what arrived during the turn counts as new.
    pub fn reannounce_if_owed(&self, drained: bool) {
        if self.cfg.inbox.is_empty() {
            return;
        }
        let arrived = self.activity.has_changed().unwrap_or(false);
        if drained && !arrived {
            return;
        }
        self.cfg.inbox.notify_activity();
    }

    /// Switch the session's route from an idle transaction. The caller shows
    /// the answer; the Config is already on the new route when this returns.
    pub fn switch_provider(
        &mut self,
        expected_revision: u64,
        provider_id: &str,
        model: Option<&str>,
    ) -> Result<SwitchReport, ProviderSwitchError> {
        let outcome = self.history.switch_provider(
            self.provider.as_ref(),
            expected_revision,
            provider_id,
            model,
            EffortRequest::Inherit,
        )?;
        let changed = matches!(outcome, SwitchOutcome::Changed { .. });
        let route = match outcome {
            SwitchOutcome::NoOp(route) => route.public_route(),
            SwitchOutcome::Changed { route, .. } => {
                self.cfg = Arc::new(self.cfg.clone_with_provider_route(route.clone()));
                route.public_route()
            }
        };
        let continuity = route.continuity;
        Ok(SwitchReport {
            route,
            continuity,
            changed,
        })
    }

    /// `/provider …` on the idle path: no turn, no projected turn, just the
    /// command's bounded answer. Runs the same implementation the TUI and plain
    /// REPL dispatch to, so the argument grammar, the target model's declared
    /// effort check, and the three outcome sentences cannot drift from it.
    pub fn provider_command(&mut self, args: &[&str]) -> ProviderCommandReport {
        let result = commands::run_provider(
            &args.join(" "),
            &mut self.history,
            &self.cfg,
            self.provider.as_ref(),
        );
        if result.route_changed {
            self.cfg = Arc::new(self.cfg.clone_with_provider_route(self.provider.freeze()));
        }
        ProviderCommandReport {
            output: result.output,
            route: result.route_changed.then(|| self.provider.active_route()),
        }
    }

    /// `/clear`: build the new session from the one in hand, then swap it in.
    /// The caller decides whether it may switch at all; this method assumes it
    /// may.
    pub async fn start_fresh_session(
        &mut self,
        ui: &Arc<dyn Ui>,
    ) -> anyhow::Result<FreshSessionReport> {
        let fresh = commands::start_fresh_session(&self.cfg, ui).await?;
        // Build everything that can fail before moving the session: a failure
        // here leaves the driver on the old session rather than half-swapped.
        // (`fresh` drops its own empty file if it never gets adopted.)
        let cfg = Arc::new(fresh.cfg);
        let provider = provider_state_for(&cfg, &fresh.history).map_err(anyhow::Error::new)?;
        let activity = cfg.inbox.subscribe_activity();
        self.history = fresh.history;
        self.cfg = cfg;
        self.provider = provider;
        self.activity = activity;
        // The file left behind keeps its goal, like one that was just quit.
        if self.goal.take().is_some() {
            ui.emit(&Event::GoalUpdated(GoalUpdate::Ended(GoalEnd::Cleared)));
        }
        Ok(FreshSessionReport {
            session_id: self.cfg.session_id.clone(),
            report: fresh.report,
        })
    }

    /// Rewind onto the fork cut at `seq`: the branch is a new session, so the
    /// Config, provider state and inbox subscription all move with it.
    pub async fn rewind(
        &mut self,
        seq: u64,
        abandoned: AbandonedBranch,
        cancel: &CancellationToken,
        ui: &Arc<dyn Ui>,
    ) -> anyhow::Result<RewindReport> {
        let outcome =
            crate::rewind::rewind(&self.cfg, &mut self.history, seq, abandoned, ui, cancel).await?;
        let rewound = match outcome {
            RewindOutcome::Cancelled => return Ok(RewindReport::Cancelled),
            RewindOutcome::Rewound(rewound) => *rewound,
        };
        let crate::rewind::Rewound {
            cfg,
            history,
            provider,
            report,
            mut notes,
        } = rewound;
        let cfg = Arc::new(cfg);
        let activity = cfg.inbox.subscribe_activity();
        let messages = history.messages().to_vec();
        self.history = history;
        self.cfg = cfg;
        self.provider = provider;
        self.activity = activity;
        if let Some(goal) = &mut self.goal {
            goal.rebase(self.history.mark());
            // Either way the branch's own file has to learn of the goal: the
            // lines copied into it carry none.
            if goal.is_active() {
                notes.push(goal.pause("the session was rewound", PausedBy::User));
                self.goal_changed(ui.as_ref());
            } else {
                self.save_goal(ui.as_ref());
            }
        }
        Ok(RewindReport::Rewound {
            session_id: self.cfg.session_id.clone(),
            report,
            notes,
            messages,
        })
    }

    /// Stop everything this session still runs, then leave its worktree.
    pub async fn shutdown(self, ui: &Arc<dyn Ui>) -> ShutdownReport {
        shutdown_session(&self.cfg, ui).await
    }

    async fn run_message(
        &mut self,
        text: String,
        mut images: Vec<ContentBlock>,
        ui: &Arc<dyn Ui>,
        cancel: &CancellationToken,
    ) -> TurnReport {
        images.append(&mut self.launch_images);
        let message = if images.is_empty() {
            Message::user_text(text)
        } else {
            Message::user_with_blocks(text, images)
        };
        let (outcome, returned) =
            run_turn_with_input(&self.cfg, &mut self.history, ui, cancel, 0, message).await;
        TurnReport {
            outcome,
            returned,
            entered_loop: true,
        }
    }

    async fn run_command(
        &mut self,
        line: &str,
        ui: &Arc<dyn Ui>,
        cancel: &CancellationToken,
    ) -> CommandReport {
        let mut result = commands::run_with_provider_state(
            line,
            &mut self.history,
            &self.cfg,
            self.provider.as_ref(),
            ui.as_ref(),
            cancel,
        )
        .await;
        if result.route_changed {
            self.cfg = Arc::new(self.cfg.clone_with_provider_route(self.provider.freeze()));
        }
        if let Some(action) = result.goal.take() {
            match self.run_goal_action(action, ui, cancel).await {
                GoalReply::Output(output) => result.output = output,
                GoalReply::Start(objective) => result.run_turn = Some(objective),
                GoalReply::Cancelled => result.expansion_cancelled = true,
            }
        }
        let turn = match (result.run_turn, result.expansion_cancelled) {
            // Ctrl+C during a slow expansion (an `!cmd` or `@file`) cancels the
            // turn this command would have started. Report the interrupt without
            // running it: entering the turn now would fire the pre-turn hook
            // after the interrupt, and calling it a completed command would hide
            // that nothing ran.
            (prompt, cancelled) if cancelled || (prompt.is_some() && cancel.is_cancelled()) => {
                Some(TurnReport {
                    outcome: TurnOutcome::not_started(EndReason::Aborted),
                    returned: Some(Message::user_text(line)),
                    entered_loop: false,
                })
            }
            (Some(prompt), _) => {
                let mut turn = self.run_message(prompt, Vec::new(), ui, cancel).await;
                // The input that never happened is the user's command line, not
                // the prompt the skill expanded to: a front-end that offers a
                // retry has to get back what the user typed. The `--image` blocks
                // that rode this turn stay on it, so the retry still has them.
                if let Some(returned) = turn.returned.take() {
                    // The non-text blocks are `--image` blocks (a command never
                    // carries composer images). Re-arm them for whichever input
                    // comes next instead of handing them to the composer: a
                    // retried command has no composer text they could ride.
                    let mut images = returned
                        .content
                        .into_iter()
                        .filter(|block| !matches!(block, ContentBlock::Text { .. }))
                        .collect::<Vec<_>>();
                    self.launch_images.append(&mut images);
                    turn.returned = Some(Message::user_text(line));
                }
                Some(turn)
            }
            (None, _) => None,
        };
        CommandReport {
            output: result.output,
            quit: result.quit,
            new_session: result.new_session,
            route_changed: result.route_changed,
            open_picker: result.open_picker,
            turn,
        }
    }
}

pub(crate) fn provider_state_for(
    cfg: &Config,
    history: &History,
) -> Result<Arc<SessionProviderState>, SwitchError> {
    let catalog = Arc::clone(&cfg.provider_catalog);
    if history.provider_routes().is_empty() {
        Ok(Arc::new(SessionProviderState::from_route(
            catalog,
            cfg.provider_route.clone(),
        )))
    } else {
        SessionProviderState::from_timeline(catalog, history.provider_routes()).map(Arc::new)
    }
}

/// Stop everything `cfg` still runs, then leave its worktree. Background work
/// goes first: it may still write through the session, and the worktree must
/// only be retired once nothing can.
pub async fn shutdown_session(cfg: &Config, ui: &Arc<dyn Ui>) -> ShutdownReport {
    let running = cfg.background_executions.running_count() + cfg.background_shells.running_count();
    let missed = cfg.shutdown_background_work(ui).await;
    ShutdownReport {
        running,
        missed,
        worktree: crate::worktree::finish_active(cfg).await,
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod goal_tests;
