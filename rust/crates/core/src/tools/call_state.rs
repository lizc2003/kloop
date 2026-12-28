//! How one tool call ends: whether it may start, whether a cancellation drops
//! it or waits for it, and which result the model gets.
//!
//! Pure decisions, no IO and no waiting. `dispatch` reports what happened and
//! does what it is told; the tests below walk every order those reports can
//! arrive in, against this same code.

/// Why a call never reached its executor. The text is the call's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum NotRun {
    /// It does not say that calling again is safe: someone interrupted on
    /// purpose, and whether the call is still wanted is for the next message
    /// to decide.
    Interrupted,
    /// The user's stop came first: the call never started, or its approval was
    /// still waiting when another one was answered No.
    Stopped,
}

pub(super) const NOT_RUN_INTERRUPTED: &str =
    "Not run: the turn was interrupted before this call ran.";
pub(super) const NOT_RUN_STOPPED: &str = "Not run: the user stopped the turn before this call ran.";

impl std::fmt::Display for NotRun {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Interrupted => NOT_RUN_INTERRUPTED,
            Self::Stopped => NOT_RUN_STOPPED,
        })
    }
}

impl std::error::Error for NotRun {}

/// The turn's two tokens as they read at the moment of asking.
#[derive(Clone, Copy, Debug)]
pub(super) struct Signals {
    pub(super) cancelled: bool,
    pub(super) stopped: bool,
}

impl Signals {
    /// Whether a call that has not started may go on.
    pub(super) fn check(self) -> Result<(), NotRun> {
        if self.cancelled {
            Err(NotRun::Interrupted)
        } else if self.stopped {
            Err(NotRun::Stopped)
        } else {
            Ok(())
        }
    }
}

/// What a cancellation may do to the call's future.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Hold {
    /// Drop it.
    None,
    /// Wait while the executor runs: it watches the token and has a process
    /// tree to clean up first.
    Executor,
    /// Wait for the result, post-tool hook included: it reports something that
    /// can no longer be undone, or carries the only handle to a live process.
    Result,
}

/// Who won the race between a cancellation and a commit on another thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommitRace {
    CancelWon,
    CommitWon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnCancel {
    Drop,
    Settle,
}

/// How the call's future ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Ending {
    /// Dropped by a cancellation.
    Dropped,
    Succeeded,
    Failed,
    /// Failed because the tool noticed its token was cancelled.
    Interrupted,
}

/// Which result the model gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Verdict {
    /// The one the call produced.
    Own,
    NotRun(NotRun),
    /// Cut short, with nothing to check and nothing lost by asking again.
    Interrupted,
    MayHaveTakenEffect,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Progress {
    NotStarted,
    Started { may_have_effects: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct CallState {
    progress: Progress,
    hold: Hold,
    expired: bool,
}

impl CallState {
    pub(super) fn new() -> Self {
        Self {
            progress: Progress::NotStarted,
            hold: Hold::None,
            expired: false,
        }
    }

    /// Every gate has passed and the executor is next. This is where "started"
    /// begins: a refusal here means the executor must not be called.
    pub(super) fn start(
        &mut self,
        signals: Signals,
        may_have_effects: bool,
        hold: Hold,
    ) -> Result<(), NotRun> {
        signals.check()?;
        self.progress = Progress::Started { may_have_effects };
        self.hold = hold;
        Ok(())
    }

    /// The call's result can no longer be replaced.
    pub(super) fn committed(&mut self) {
        self.hold = Hold::Result;
    }

    /// The executor is done; only the post-tool hook is left.
    pub(super) fn executed(&mut self) {
        if self.hold == Hold::Executor {
            self.hold = Hold::None;
        }
    }

    /// The call's own budget ran out. Its token is cancelled next, and this is
    /// what keeps that from being read as the turn's cancellation.
    pub(super) fn expire(&mut self) {
        self.expired = true;
    }

    pub(super) fn on_cancel(&self, race: CommitRace) -> OnCancel {
        if self.expired || self.hold != Hold::None || race == CommitRace::CommitWon {
            OnCancel::Settle
        } else {
            OnCancel::Drop
        }
    }

    pub(super) fn verdict(&self, ending: Ending) -> Verdict {
        match ending {
            // A tool that was told to stop and still finished did the work.
            Ending::Succeeded => Verdict::Own,
            Ending::Failed | Ending::Interrupted | Ending::Dropped if self.expired => {
                Verdict::TimedOut
            }
            Ending::Failed => Verdict::Own,
            Ending::Interrupted | Ending::Dropped => match self.progress {
                Progress::NotStarted => Verdict::NotRun(NotRun::Interrupted),
                Progress::Started {
                    may_have_effects: false,
                } => Verdict::Interrupted,
                Progress::Started {
                    may_have_effects: true,
                } => Verdict::MayHaveTakenEffect,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::collections::VecDeque;

    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Tool {
        Reader,
        /// Writes or calls out, and may go on doing so after its future is
        /// dropped.
        Writer,
        ReadOnlyShell,
        Shell,
        LocalSend,
        Memory,
    }

    const TOOLS: [Tool; 6] = [
        Tool::Reader,
        Tool::Writer,
        Tool::ReadOnlyShell,
        Tool::Shell,
        Tool::LocalSend,
        Tool::Memory,
    ];

    impl Tool {
        fn may_have_effects(self) -> bool {
            !matches!(self, Self::Reader | Self::ReadOnlyShell)
        }

        fn is_shell(self) -> bool {
            matches!(self, Self::ReadOnlyShell | Self::Shell)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Event {
        /// The turn is interrupted; dispatch has not looked yet.
        Cancel,
        /// Dispatch sees the call's token cancelled.
        NoticeCancel,
        /// Another call is answered No.
        Stop,
        /// The call gets its turn in the batch.
        Open,
        Approve,
        Refuse,
        /// A signal reaches an approval that is still waiting.
        Withdraw,
        RequestStart,
        /// The side effect happens.
        Land,
        /// The executor returns.
        Return(Ending),
        /// A foreground shell returns a receipt for the process it left running.
        HandOff,
        Expire,
        /// The executor did not stop in the time allowed after the budget.
        GraceOver,
        HookDone,
    }

    const EVENTS: [Event; 16] = [
        Event::Cancel,
        Event::NoticeCancel,
        Event::Stop,
        Event::Open,
        Event::Approve,
        Event::Refuse,
        Event::Withdraw,
        Event::RequestStart,
        Event::Land,
        Event::Return(Ending::Succeeded),
        Event::Return(Ending::Failed),
        Event::Return(Ending::Interrupted),
        Event::HandOff,
        Event::Expire,
        Event::GraceOver,
        Event::HookDone,
    ];

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Stage {
        Queued,
        /// Hooks and the approval wait.
        Gated,
        /// Approved, with awaits still to go before the executor.
        Approved,
        Executing,
        PostHook,
        Done,
    }

    /// What really happened, kept apart from the state under test. The rules
    /// read only this.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
    struct Facts {
        cancelled: bool,
        stopped: bool,
        expired: bool,
        started: bool,
        landed: bool,
        /// The effect that landed, or the process handed off, is one whose
        /// result must reach the model.
        irrevocable: bool,
        /// What the executor returned, if it did.
        returned: Option<Ending>,
        /// The call's future was dropped, and at which stage.
        dropped_at: Option<Stage>,
        results: Vec<Verdict>,
    }

    /// One call as `dispatch` drives it: the async wiring is imitated, every
    /// decision comes from the real [`CallState`].
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct World {
        tool: Tool,
        call: CallState,
        stage: Stage,
        /// Dispatch saw the cancellation and is waiting for the call.
        settling: bool,
        /// The executor outlives the future it ran in.
        abandoned: bool,
        /// The memory gate went to the cancellation: nothing may be committed.
        commit_barred: bool,
        facts: Facts,
    }

    impl World {
        fn new(tool: Tool) -> Self {
            Self {
                tool,
                call: CallState::new(),
                stage: Stage::Queued,
                settling: false,
                abandoned: false,
                commit_barred: false,
                facts: Facts::default(),
            }
        }

        /// The call's own token, which the budget cancels too.
        fn token_cancelled(&self) -> bool {
            self.facts.cancelled || self.facts.expired
        }

        fn signals(&self) -> Signals {
            Signals {
                cancelled: self.token_cancelled(),
                stopped: self.facts.stopped,
            }
        }

        fn possible(&self, event: Event) -> bool {
            let open = !matches!(self.stage, Stage::Queued | Stage::Done);
            match event {
                Event::Cancel => self.stage != Stage::Done && !self.facts.cancelled,
                Event::NoticeCancel => open && self.token_cancelled() && !self.settling,
                Event::Stop => self.stage != Stage::Done && !self.facts.stopped,
                Event::Open => self.stage == Stage::Queued,
                Event::Approve | Event::Refuse => self.stage == Stage::Gated,
                Event::Withdraw => {
                    self.stage == Stage::Gated && (self.facts.stopped || self.token_cancelled())
                }
                Event::RequestStart => self.stage == Stage::Approved,
                Event::Land => {
                    (self.stage == Stage::Executing || self.abandoned)
                        && self.tool.may_have_effects()
                        && !self.facts.landed
                        && !self.commit_barred
                }
                Event::Return(Ending::Interrupted) => {
                    self.stage == Stage::Executing && self.token_cancelled()
                }
                Event::Return(_) => self.stage == Stage::Executing,
                Event::HandOff => self.stage == Stage::Executing && self.tool.is_shell(),
                Event::Expire => self.stage == Stage::Executing && !self.facts.expired,
                Event::GraceOver => self.stage == Stage::Executing && self.facts.expired,
                Event::HookDone => self.stage == Stage::PostHook,
            }
        }

        fn apply(&mut self, event: Event) {
            match event {
                Event::Cancel => self.facts.cancelled = true,
                Event::NoticeCancel => {
                    let race = if self.tool == Tool::Memory && self.facts.landed {
                        CommitRace::CommitWon
                    } else {
                        self.commit_barred = self.tool == Tool::Memory;
                        CommitRace::CancelWon
                    };
                    match self.call.on_cancel(race) {
                        OnCancel::Settle => self.settling = true,
                        OnCancel::Drop => {
                            self.facts.dropped_at = Some(self.stage);
                            self.abandoned = self.stage == Stage::Executing;
                            self.finish(Ending::Dropped);
                        }
                    }
                }
                Event::Stop => self.facts.stopped = true,
                Event::Open => match self.signals().check() {
                    Ok(()) => self.stage = Stage::Gated,
                    Err(not_run) => self.report(Verdict::NotRun(not_run)),
                },
                Event::Approve => self.stage = Stage::Approved,
                Event::Refuse => self.finish(Ending::Failed),
                Event::Withdraw => {
                    if let Err(not_run) = self.signals().check() {
                        self.refuse_to_run(not_run);
                    }
                }
                Event::RequestStart => {
                    let hold = if self.tool.is_shell() {
                        Hold::Executor
                    } else {
                        Hold::None
                    };
                    let signals = self.signals();
                    match self.call.start(signals, self.tool.may_have_effects(), hold) {
                        Ok(()) => {
                            self.facts.started = true;
                            self.stage = Stage::Executing;
                        }
                        Err(not_run) => self.refuse_to_run(not_run),
                    }
                }
                Event::Land => {
                    self.facts.landed = true;
                    match self.tool {
                        Tool::LocalSend => {
                            self.facts.irrevocable = true;
                            self.call.committed();
                        }
                        // Dispatch learns of this one from the gate alone.
                        Tool::Memory => self.facts.irrevocable = true,
                        Tool::Reader | Tool::Writer | Tool::ReadOnlyShell | Tool::Shell => {}
                    }
                }
                Event::Return(ending) => self.returned(ending),
                Event::HandOff => {
                    self.facts.irrevocable = true;
                    self.call.committed();
                    self.returned(Ending::Succeeded);
                }
                Event::Expire => {
                    self.facts.expired = true;
                    self.call.expire();
                }
                Event::GraceOver => {
                    self.abandoned = true;
                    self.call.executed();
                    self.stage = Stage::PostHook;
                }
                // Nothing came back when the grace ran out, which dispatch
                // turns into a failure of its own.
                Event::HookDone => self.finish(self.facts.returned.unwrap_or(Ending::Failed)),
            }
        }

        fn returned(&mut self, ending: Ending) {
            self.facts.returned = Some(ending);
            self.call.executed();
            self.stage = Stage::PostHook;
        }

        /// A `NotRun` travels as an ordinary failure whose text is the result.
        fn refuse_to_run(&mut self, not_run: NotRun) {
            let verdict = match self.call.verdict(Ending::Failed) {
                Verdict::Own => Verdict::NotRun(not_run),
                other => other,
            };
            self.report(verdict);
        }

        fn finish(&mut self, ending: Ending) {
            let verdict = self.call.verdict(ending);
            self.report(verdict);
        }

        fn report(&mut self, verdict: Verdict) {
            self.facts.results.push(verdict);
            self.stage = Stage::Done;
        }
    }

    /// The rules, against the facts alone. `event` led from `before` to `after`.
    fn broken_rule(
        tool: Tool,
        event: Event,
        before: &Facts,
        after: &Facts,
    ) -> Option<&'static str> {
        if after.results.len() > 1 {
            return Some("a call hands back one result");
        }
        if event == Event::RequestStart && after.started && (before.cancelled || before.stopped) {
            return Some("nothing starts after a cancellation or a stop");
        }
        if after.dropped_at == Some(Stage::Executing) && tool.is_shell() {
            return Some("a running shell cleans up its process tree first");
        }
        let result = *after.results.first()?;
        // Checked after the result too: an abandoned executor may land late.
        if after.landed && matches!(result, Verdict::NotRun(_) | Verdict::Interrupted) {
            return Some("a call that took effect is not reported as harmless");
        }
        if after.started && matches!(result, Verdict::NotRun(_)) {
            return Some("a call that started is not reported as not run");
        }
        // The rest is judged once, on what was known when the result was made.
        if !before.results.is_empty() {
            return None;
        }
        if after.started && !after.cancelled && !after.expired && result != Verdict::Own {
            return Some("a stop leaves a running call alone");
        }
        if after.irrevocable && after.dropped_at.is_some() {
            return Some("a commit is never dropped");
        }
        if after.expired && after.dropped_at.is_some() {
            return Some("a call out of budget gets its grace to settle in");
        }
        if after.dropped_at.is_some() && result == Verdict::Own {
            return Some("a dropped call has no result of its own to hand back");
        }
        if after.expired && after.returned != Some(Ending::Succeeded) && result != Verdict::TimedOut
        {
            return Some("a call that failed after its budget ran out says so");
        }
        // Plan 332's exception: a cancellation during the post-tool hook drops
        // a result that nothing irrevocable depends on.
        let dropped_in_hook = after.dropped_at == Some(Stage::PostHook);
        match after.returned {
            Some(Ending::Succeeded) if result != Verdict::Own && !dropped_in_hook => {
                return Some("a successful result is kept");
            }
            Some(Ending::Failed)
                if result != Verdict::Own && !after.expired && !dropped_in_hook =>
            {
                return Some("a failure of the call's own is kept");
            }
            Some(Ending::Interrupted) if result == Verdict::Own => {
                return Some("a call cut short says how far it got");
            }
            _ => {}
        }
        let supported = match result {
            Verdict::Own => true,
            // With both in, the cancellation is the one to report.
            Verdict::NotRun(NotRun::Stopped) => after.stopped && !after.cancelled,
            Verdict::NotRun(NotRun::Interrupted) => after.cancelled,
            Verdict::Interrupted => after.started && after.cancelled,
            Verdict::MayHaveTakenEffect => {
                after.started && after.cancelled && tool.may_have_effects()
            }
            Verdict::TimedOut => after.expired,
        };
        (!supported).then_some("a result names a reason that happened")
    }

    /// Every order of events for one call of each kind, breadth first, so a
    /// failure prints a shortest list of events that leads to it.
    #[test]
    fn every_order_of_events_ends_in_one_true_result() {
        let mut reached = HashSet::new();
        let mut verdicts = HashSet::new();
        for tool in TOOLS {
            let start = World::new(tool);
            reached.insert(start.clone());
            let mut pending = VecDeque::from([(start, Vec::new())]);
            while let Some((world, path)) = pending.pop_front() {
                let mut ended = true;
                for event in EVENTS {
                    if !world.possible(event) {
                        continue;
                    }
                    ended = false;
                    let mut next = world.clone();
                    next.apply(event);
                    let mut path = path.clone();
                    path.push(event);
                    if let Some(rule) = broken_rule(tool, event, &world.facts, &next.facts) {
                        panic!("{rule}\n{tool:?}: {path:?}\n{next:#?}");
                    }
                    verdicts.extend(next.facts.results.iter().copied());
                    if reached.insert(next.clone()) {
                        pending.push_back((next, path));
                    }
                }
                assert!(
                    !ended || world.facts.results.len() == 1,
                    "ended without a result\n{tool:?}: {path:?}\n{world:#?}"
                );
            }
        }
        assert!(reached.len() > TOOLS.len(), "{} states", reached.len());
        assert_eq!(
            verdicts,
            HashSet::from([
                Verdict::Own,
                Verdict::NotRun(NotRun::Interrupted),
                Verdict::NotRun(NotRun::Stopped),
                Verdict::Interrupted,
                Verdict::MayHaveTakenEffect,
                Verdict::TimedOut,
            ])
        );
    }
}
