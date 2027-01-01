//! The work of a coordinated run on one bead: its states, its attempts and
//! each transition of them. The record of the run (`run.json`) has one
//! [`BeadEntry`] for each bead. The steps of the coordinator and the recovery
//! do the I/O, and only the functions of this file change an entry.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::delegate::{Route, SessionIdentity};
use crate::routing::Profile;

/// The state of one bead in a run. A bead of the scope without an entry is
/// not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadState {
    /// The run claimed the bead and started a worker. The bead keeps this
    /// state until a verify, also when the worker is idle or exited.
    Running,
    /// The coordinator checked the result and the tests, and the facts of
    /// `bdm` agree. Only this state counts as success.
    Verified,
    /// A launch or a check failed. A retry is possible below the limit of
    /// attempts.
    Failed,
    /// The bead needs the operator: the attempts are spent, or the
    /// coordinator is not sure.
    Escalated,
    /// The operator took the bead over. The run does not touch it again, but
    /// the operator can verify it for the proposal of a deliver run.
    Manual,
}

impl BeadState {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Escalated => "escalated",
            Self::Manual => "manual",
        }
    }

    /// The one test before a step changes a bead.
    pub fn permits(self, step: BeadStep) -> bool {
        match step {
            BeadStep::Verify => self == Self::Running,
            BeadStep::Retry => matches!(self, Self::Running | Self::Failed),
            BeadStep::Escalate | BeadStep::Recover => {
                !matches!(self, Self::Verified | Self::Manual)
            }
            BeadStep::TakeOver => self != Self::Verified,
            BeadStep::Fix => self != Self::Manual,
            BeadStep::VerifyTakeover => self == Self::Manual,
        }
    }
}

/// A step that changes the state of a bead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeadStep {
    /// Record the check of the coordinator.
    Verify,
    /// Send a follow-up prompt.
    Retry,
    /// Give the bead to the operator with a reason.
    Escalate,
    /// The operator takes the bead. A second takeover changes nothing.
    TakeOver,
    /// Start again, adopt or settle after an interruption.
    Recover,
    /// Change a bead of a proposal, which is verified at the start.
    Fix,
    /// Record the check of the operator.
    VerifyTakeover,
}

/// How an attempt gives work to a worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptKind {
    /// The start of a new worker session.
    Start,
    /// A follow-up prompt to a worker session.
    Retry,
}

/// The last step of an attempt that the record knows. The run writes an
/// intent before each external action, and the completion after it. After a
/// crash, an intent shows an action that was possibly done. An intent is
/// never success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptPhase {
    /// Intent: the run claims the bead.
    Claiming,
    /// The run claimed the bead. No launch started.
    Claimed,
    /// Intent: the run launches the worker.
    Launching,
    /// The worker started.
    Launched,
    /// Intent: the run sends the follow-up prompt.
    Prompting,
    /// The worker got the follow-up prompt.
    Prompted,
    /// The attempt ended with an error before the worker got its work.
    Failed,
}

impl AttemptPhase {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claiming => "claiming",
            Self::Claimed => "claimed",
            Self::Launching => "launching",
            Self::Launched => "launched",
            Self::Prompting => "prompting",
            Self::Prompted => "prompted",
            Self::Failed => "failed",
        }
    }

    /// Returns true for an intent: the external action was possibly done.
    pub fn is_intent(self) -> bool {
        matches!(self, Self::Claiming | Self::Launching | Self::Prompting)
    }

    /// Returns true when the step that made the attempt did not come to its
    /// end: an intent, or a claim without a launch.
    pub fn is_open(self) -> bool {
        self.is_intent() || self == Self::Claimed
    }
}

/// The outcome of a check of the coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    /// The check passed, and the facts of `bdm` agreed.
    Passed,
    /// The check failed.
    Failed,
}

/// The check of the result of one attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptCheck {
    /// The outcome.
    pub outcome: CheckOutcome,
    /// The time of the check.
    pub at: DateTime<Utc>,
}

/// One attempt of a run on a bead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// The number of the attempt, from 1. An attempt that did not count
    /// ([`BeadEntry::attempts`]) gives its number to the next one.
    pub number: u8,
    /// How the attempt gives work to the worker.
    pub kind: AttemptKind,
    /// The last step that the record knows.
    pub phase: AttemptPhase,
    /// The time of `phase` from the clock of the machine. In the phase
    /// [`AttemptPhase::Launching`], a worker of this attempt starts after
    /// this time.
    pub phase_at: DateTime<Utc>,
    /// The worker session. `None` until the launch worked.
    #[serde(default)]
    pub session: Option<SessionIdentity>,
    /// The worktree of the worker.
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The branch of the worker.
    #[serde(default)]
    pub branch: Option<String>,
    /// The head of the worktree at the start of the attempt. An attempt that
    /// starts a worker again in its worktree has the commit where the work on
    /// the bead started. In the phase [`AttemptPhase::Launching`], it is the
    /// commit of the start point. `None`: not known, or, in that phase, a
    /// start at the base.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// The head of the worktree at the check. `None`: no check, or not
    /// known.
    #[serde(default)]
    pub result_commit: Option<String>,
    /// The check of the result. `None`: no check.
    #[serde(default)]
    pub check: Option<AttemptCheck>,
    /// The choice of the worker in a routed run. In another run, the file does
    /// not have the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
}

impl Attempt {
    /// An attempt without a session in the phase `phase`.
    pub fn new(number: u8, kind: AttemptKind, phase: AttemptPhase, at: DateTime<Utc>) -> Self {
        Self {
            number,
            kind,
            phase,
            phase_at: at,
            session: None,
            worktree: None,
            branch: None,
            base_commit: None,
            result_commit: None,
            check: None,
            route: None,
        }
    }

    /// Goes to the phase `phase` at the time `at`.
    pub fn enter(&mut self, phase: AttemptPhase, at: DateTime<Utc>) {
        self.phase = phase;
        self.phase_at = at;
    }
}

/// A worker that started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    /// The session of the worker.
    pub session: SessionIdentity,
    /// The worktree of the worker.
    pub worktree: Option<PathBuf>,
    /// The branch of the worktree.
    pub branch: Option<String>,
    /// The head commit of the worktree at the start.
    pub base_commit: Option<String>,
    /// The agent, the model and the effort in the session record. `None`: the
    /// choice of the request.
    pub choice: Option<Profile>,
}

/// The decision of the operator that the branch of a manual bead does not hold
/// the beads that depend on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchRelease {
    /// The head of the branch at the release. The release is only for this
    /// head: a later commit holds again.
    pub commit: String,
    /// The time of the release.
    pub at: DateTime<Utc>,
}

/// What a run knows about one bead that it touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadEntry {
    /// The state of the bead in the run.
    pub state: BeadState,
    /// The number of starts and retries that count for the limit of
    /// attempts. An attempt counts from the intent of its launch or of its
    /// prompt.
    pub attempts: u8,
    /// The name of the worker session of the last attempt. `None` when no
    /// launch worked. [`BeadEntry::identity`] gives its identity.
    #[serde(default)]
    pub session: Option<String>,
    /// The names of the worker sessions of all attempts, the oldest first.
    #[serde(default)]
    pub sessions: Vec<String>,
    /// The attempts, the oldest first. The attempts that a `bdm` with the
    /// record version 1 made are not in the list.
    #[serde(default)]
    pub history: Vec<Attempt>,
    /// The worktree of the worker.
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The branch of the worker.
    #[serde(default)]
    pub branch: Option<String>,
    /// The commit of the branch at the verify. A dependent worker starts
    /// from it.
    #[serde(default)]
    pub commit: Option<String>,
    /// The reason of a failure or of an escalation, or the note of a
    /// verify. The text can come from an agent: it is untrusted.
    #[serde(default)]
    pub note: Option<String>,
    /// The release of the branch of a manual bead. `None`: no release. Then
    /// the file does not have the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<BranchRelease>,
    /// The time of the last change of the entry.
    pub updated_at: DateTime<Utc>,
}

impl BeadEntry {
    /// An entry in `state` without an attempt and without a session.
    pub fn new(state: BeadState, now: DateTime<Utc>) -> Self {
        Self {
            state,
            attempts: 0,
            session: None,
            sessions: Vec::new(),
            history: Vec::new(),
            worktree: None,
            branch: None,
            commit: None,
            note: None,
            released: None,
            updated_at: now,
        }
    }

    /// The identity of the worker session [`BeadEntry::session`]: unknown
    /// when no attempt recorded it.
    pub fn identity(&self) -> Option<SessionIdentity> {
        let name = self.session.as_deref()?;
        let recorded = self
            .history
            .iter()
            .rev()
            .filter_map(|attempt| attempt.session.as_ref())
            .find(|session| session.name == name);
        Some(
            recorded
                .cloned()
                .unwrap_or_else(|| SessionIdentity::unknown(name)),
        )
    }

    /// The choice of the worker session [`BeadEntry::session`]. `None` also in
    /// a run that is not routed.
    pub fn route(&self) -> Option<&Route> {
        let name = self.session.as_deref()?;
        let of_worker = |attempt: &&Attempt| {
            let session = attempt.session.as_ref();
            session.is_some_and(|session| session.name == name)
        };
        self.history.iter().rev().find(of_worker)?.route.as_ref()
    }

    /// The last attempt when its step did not come to its end
    /// ([`AttemptPhase::is_open`]).
    pub fn open_attempt(&self) -> Option<&Attempt> {
        self.history
            .last()
            .filter(|attempt| attempt.phase.is_open())
    }

    /// The last attempt that gave work to a worker.
    pub fn last_work(&self) -> Option<&Attempt> {
        let mut attempts = self.history.iter().rev();
        attempts.find(|attempt| attempt.phase != AttemptPhase::Failed)
    }

    /// What the record proves about the verified commit.
    pub fn evidence(&self) -> Evidence {
        if self.history.is_empty() {
            return Evidence::NotRecorded;
        }
        let is_passed = self.last_work().is_some_and(|attempt| {
            let check = attempt.check.as_ref();
            check.is_some_and(|check| check.outcome == CheckOutcome::Passed)
                && attempt.result_commit.is_some()
                && attempt.result_commit == self.commit
        });
        match is_passed {
            true => Evidence::Passed,
            false => Evidence::Missing,
        }
    }

    /// Intent: the claim of the bead for the attempt `number`. The claim does
    /// not count.
    pub fn claim(
        &mut self,
        number: u8,
        route: Option<Route>,
        warning: Option<String>,
        at: DateTime<Utc>,
    ) {
        self.state = BeadState::Running;
        self.note = warning;
        self.history.push(Attempt {
            route,
            ..Attempt::new(number, AttemptKind::Start, AttemptPhase::Claiming, at)
        });
    }

    /// The run has the claim.
    pub fn claimed(&mut self, at: DateTime<Utc>) {
        self.enter(AttemptPhase::Claimed, at);
    }

    /// `bd` does not tell if the run has the claim, so the intent stays.
    pub fn claim_unknown(&mut self, note: String) {
        self.state = BeadState::Running;
        self.note = Some(note);
    }

    /// Intent: the launch of the claimed bead at the commit `base`. The attempt
    /// counts from now.
    pub fn launch(&mut self, number: u8, base: Option<String>, at: DateTime<Utc>) {
        self.attempts = number;
        self.session = None;
        self.commit = None;
        self.enter(AttemptPhase::Launching, at);
        if let Some(attempt) = self.history.last_mut() {
            attempt.base_commit = base;
        }
    }

    /// Intent: the start of a new worker in the worktree of this entry, with
    /// the recorded choice. `base` is the commit where the work started.
    pub fn launch_again(&mut self, number: u8, base: String, at: DateTime<Utc>) {
        let attempt = Attempt {
            worktree: self.worktree.clone(),
            branch: self.branch.clone(),
            base_commit: Some(base),
            route: self.route().cloned(),
            ..Attempt::new(number, AttemptKind::Start, AttemptPhase::Launching, at)
        };
        self.begin(number, attempt);
    }

    /// The worker of the last attempt started, or the operator adopted it.
    pub fn launched(&mut self, worker: Launched, at: DateTime<Utc>) {
        self.set_session(&worker.session);
        self.worktree.clone_from(&worker.worktree);
        self.branch.clone_from(&worker.branch);
        if let Some(attempt) = self.history.last_mut() {
            attempt.enter(AttemptPhase::Launched, at);
            attempt.session = Some(worker.session);
            attempt.worktree = worker.worktree;
            attempt.branch = worker.branch;
            attempt.base_commit = worker.base_commit;
            // An adopted session keeps what it has.
            if let (Some(route), Some(choice)) = (&mut attempt.route, worker.choice)
                && route.choice != choice
            {
                route.choice = choice;
                route.reason = "the operator adopted a session with another choice".to_owned();
            }
        }
    }

    /// The launch gave no worker. The attempt `number` counts.
    pub fn launch_failed(&mut self, number: u8, note: String, at: DateTime<Utc>) {
        self.attempts = number;
        self.session = None;
        self.fail(note, at);
    }

    /// The start in the old worktree gave no worker. `session` is the new
    /// session, when one started and then ended: it has the worktree now.
    pub fn launch_again_failed(
        &mut self,
        note: String,
        session: Option<SessionIdentity>,
        at: DateTime<Utc>,
    ) {
        self.fail(note, at);
        self.replace_session(session);
    }

    /// The run cannot start the bead without the operator. The attempt does
    /// not count.
    pub fn hold(&mut self, note: String, at: DateTime<Utc>) {
        self.escalate(note);
        self.enter(AttemptPhase::Failed, at);
    }

    /// Intent: the follow-up prompt for `session`, whose worktree is at the
    /// commit `head`.
    pub fn prompt(
        &mut self,
        number: u8,
        session: SessionIdentity,
        head: Option<String>,
        at: DateTime<Utc>,
    ) {
        let attempt = Attempt {
            session: Some(session),
            worktree: self.worktree.clone(),
            branch: self.branch.clone(),
            base_commit: head,
            // The prompt goes to the same session.
            route: self.route().cloned(),
            ..Attempt::new(number, AttemptKind::Retry, AttemptPhase::Prompting, at)
        };
        self.begin(number, attempt);
    }

    /// The worker got the prompt.
    pub fn prompted(&mut self, at: DateTime<Utc>) {
        self.enter(AttemptPhase::Prompted, at);
    }

    /// The worker got no prompt, so the entry has the values of `before`. The
    /// prompt can be in the input of the agent, so the attempt stays in the
    /// history.
    pub fn prompt_failed(&mut self, before: &Self, at: DateTime<Utc>) {
        self.state = before.state;
        self.attempts = before.attempts;
        self.note.clone_from(&before.note);
        self.enter(AttemptPhase::Failed, at);
    }

    /// The worker of a proposal gets a fix. It is one more attempt.
    pub fn fix(&mut self, number: u8) {
        self.state = BeadState::Running;
        self.attempts = number;
        self.note = None;
    }

    /// The result passed the check at `commit`.
    pub fn verified(&mut self, commit: String, note: Option<String>) {
        self.state = BeadState::Verified;
        self.commit = Some(commit);
        self.note = note;
    }

    /// The result did not pass the check.
    pub fn rejected(&mut self, note: Option<String>) {
        self.state = BeadState::Failed;
        self.note = note;
    }

    /// Stores the check of the last work at the commit `head`. `session` is
    /// the identity of the worker now.
    pub fn checked(
        &mut self,
        outcome: CheckOutcome,
        head: Option<String>,
        session: Option<SessionIdentity>,
        at: DateTime<Utc>,
    ) {
        // A failed attempt has no result.
        let mut attempts = self.history.iter_mut().rev();
        let Some(attempt) = attempts.find(|a| a.phase != AttemptPhase::Failed) else {
            return;
        };
        attempt.check = Some(AttemptCheck { outcome, at });
        attempt.result_commit = head;
        // Some agents give their session id after the start.
        if session.is_some() {
            attempt.session = session;
        }
    }

    /// The bead needs the operator.
    pub fn escalate(&mut self, note: String) {
        self.state = BeadState::Escalated;
        self.note = Some(note);
    }

    /// The operator has the bead. The session, the worktree and the attempts
    /// stay.
    pub fn take_over(&mut self) {
        self.state = BeadState::Manual;
        self.note = None;
    }

    /// Applies the decision about an interrupted step. `stopped` is the
    /// session of a start that the run does not use as its worker.
    pub fn settle(
        &mut self,
        settlement: Settlement,
        stopped: Option<SessionIdentity>,
        at: DateTime<Utc>,
    ) {
        self.state = settlement.state;
        self.note = settlement.note;
        if self.open_attempt().is_none() {
            return;
        }
        if settlement.is_prompted {
            // A result counts only when it is newer than the prompt, so the
            // time of the intent stays.
            if let Some(attempt) = self.history.last_mut() {
                attempt.phase = AttemptPhase::Prompted;
            }
        } else {
            self.enter(AttemptPhase::Failed, at);
        }
        self.replace_session(stopped);
    }

    fn begin(&mut self, number: u8, attempt: Attempt) {
        self.state = BeadState::Running;
        self.attempts = number;
        self.note = None;
        self.history.push(attempt);
    }

    fn fail(&mut self, note: String, at: DateTime<Utc>) {
        self.state = BeadState::Failed;
        self.note = Some(note);
        self.enter(AttemptPhase::Failed, at);
    }

    fn enter(&mut self, phase: AttemptPhase, at: DateTime<Utc>) {
        if let Some(attempt) = self.history.last_mut() {
            attempt.enter(phase, at);
        }
    }

    fn set_session(&mut self, session: &SessionIdentity) {
        self.session = Some(session.name.clone());
        self.sessions.push(session.name.clone());
    }

    fn replace_session(&mut self, session: Option<SessionIdentity>) {
        let Some(session) = session else { return };
        self.set_session(&session);
        if let Some(attempt) = self.history.last_mut() {
            attempt.session = Some(session);
        }
    }
}

/// The check of the coordinator behind a verified commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The last work passed the check at exactly this commit.
    Passed,
    /// The record has no attempts: a `bdm` with the record version 1 wrote the
    /// entry.
    NotRecorded,
    /// The attempts do not have a passed check of this commit.
    Missing,
}

/// Who has the bead in `bd` after an interrupted step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim<'a> {
    /// The bead is open and nobody has it.
    Free,
    /// The claimant of the run has the bead in progress. `is_unchanged`: the
    /// bead has no change after the last step of the run.
    Claimant { is_unchanged: bool },
    /// Another case, with the status of the bead.
    Other { status: &'a str },
}

/// The clear state of a bead after an interrupted step or an abandoned claim.
/// A doubt always gives the bead to the operator and keeps the claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    pub state: BeadState,
    /// The run releases its claim before it stores the state.
    pub release: bool,
    /// The reason of the state.
    pub note: Option<String>,
    /// The worker possibly has the interrupted prompt.
    is_prompted: bool,
}

impl Settlement {
    /// A prompt counts as sent.
    pub fn of_prompt() -> Self {
        Self {
            state: BeadState::Running,
            release: false,
            note: None,
            is_prompted: true,
        }
    }

    /// A start that stopped in the phase `phase` and has no worker.
    pub fn of_start(
        entry: &BeadEntry,
        phase: AttemptPhase,
        claim: Claim<'_>,
        claimant: &str,
    ) -> Self {
        if entry.session.is_some() {
            return Self::failed(
                "The restart of the worker stopped before its end. The worktree, the branch and \
                 the claim stay.",
                false,
            );
        }
        match claim {
            Claim::Free => Self::failed(
                "The start stopped before its end. The run has no claim.",
                false,
            ),
            Claim::Other { status } => Self::escalated(format!(
                "The start stopped before its end, and the bead has the status {status} now."
            )),
            Claim::Claimant { .. } if phase == AttemptPhase::Claiming => Self::escalated(format!(
                "The start stopped during the claim. {claimant} has the bead, and bdm cannot \
                 prove that the run claimed it. The claim stays."
            )),
            Claim::Claimant {
                is_unchanged: false,
            } => Self::escalated(
                "The start stopped before its end, and the bead changed in bd after it. The \
                 claim stays."
                    .to_owned(),
            ),
            Claim::Claimant { is_unchanged: true } => Self::failed(
                "The start stopped before its end. The run released its claim.",
                true,
            ),
        }
    }

    /// A claim without a worker and without an open step.
    pub fn of_claim(entry: &BeadEntry, claim: Claim<'_>, claimant: &str) -> Self {
        let is_failed_start = entry.history.last().is_some_and(|attempt| {
            attempt.kind == AttemptKind::Start && attempt.phase == AttemptPhase::Failed
        });
        if is_failed_start && claim == (Claim::Claimant { is_unchanged: true }) {
            Self::failed("The run released the claim of a failed launch.", true)
        } else {
            Self::escalated(format!(
                "{claimant} has the bead without a worker, and bdm cannot prove that the run \
                 claimed it. The claim stays."
            ))
        }
    }

    /// An interrupted step on a bead that `assignee` has now.
    pub fn of_other(entry: &BeadEntry, assignee: &str) -> Self {
        let open = entry.open_attempt();
        Self {
            is_prompted: open.is_some_and(|attempt| attempt.phase == AttemptPhase::Prompting),
            ..Self::escalated(format!(
                "A step of the run stopped before its end, and {assignee} has the bead now."
            ))
        }
    }

    /// An escalated bead stays with the operator, with its note and its claim.
    pub fn after(self, entry: &BeadEntry) -> Self {
        if entry.state != BeadState::Escalated {
            return self;
        }
        Self {
            state: BeadState::Escalated,
            release: false,
            note: entry.note.clone().or(self.note),
            ..self
        }
    }

    fn failed(note: &str, release: bool) -> Self {
        Self {
            state: BeadState::Failed,
            release,
            note: Some(note.to_owned()),
            is_prompted: false,
        }
    }

    fn escalated(note: String) -> Self {
        Self {
            state: BeadState::Escalated,
            release: false,
            note: Some(note),
            is_prompted: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, minute, 0).unwrap()
    }

    fn worker() -> Launched {
        Launched {
            session: SessionIdentity::unknown("bdm-x"),
            worktree: Some(PathBuf::from("/tree")),
            branch: Some("bead/x".to_owned()),
            base_commit: Some("b".repeat(40)),
            choice: None,
        }
    }

    #[test]
    fn each_state_permits_only_its_steps() {
        use BeadState::{Escalated, Failed, Manual, Running, Verified};
        let table: [(BeadStep, &[BeadState]); 7] = [
            (BeadStep::Verify, &[Running]),
            (BeadStep::Retry, &[Running, Failed]),
            (BeadStep::Escalate, &[Running, Failed, Escalated]),
            (BeadStep::Recover, &[Running, Failed, Escalated]),
            (BeadStep::TakeOver, &[Running, Failed, Escalated, Manual]),
            (BeadStep::Fix, &[Running, Verified, Failed, Escalated]),
            (BeadStep::VerifyTakeover, &[Manual]),
        ];
        for (step, permitted) in table {
            for state in [Running, Verified, Failed, Escalated, Manual] {
                let expected = permitted.contains(&state);
                assert_eq!(state.permits(step), expected, "{step:?} {state:?}");
            }
        }
    }

    #[test]
    fn a_bead_goes_from_its_claim_to_a_checked_result() {
        let mut entry = BeadEntry::new(BeadState::Running, at(0));
        entry.claim(1, None, Some("a warning".to_owned()), at(1));
        // The claim is an intent, and it does not count.
        assert!(entry.open_attempt().is_some());
        assert_eq!(entry.attempts, 0);
        entry.claimed(at(2));
        entry.launch(1, Some("b".repeat(40)), at(3));
        assert!(entry.open_attempt().is_some());
        entry.launched(worker(), at(4));
        assert!(entry.open_attempt().is_none());
        assert_eq!(
            (entry.attempts, entry.session.as_deref()),
            (1, Some("bdm-x"))
        );

        // A prompt that the worker did not get changes no value.
        let before = entry.clone();
        entry.prompt(2, SessionIdentity::unknown("bdm-x"), None, at(5));
        entry.prompt_failed(&before, at(6));
        assert_eq!((entry.attempts, entry.state), (1, BeadState::Running));
        assert_eq!(entry.note.as_deref(), Some("a warning"));
        assert_eq!(entry.last_work().unwrap().number, 1);

        let commit = "c".repeat(40);
        assert_eq!(entry.evidence(), Evidence::Missing);
        entry.checked(CheckOutcome::Passed, Some(commit.clone()), None, at(7));
        entry.verified(commit, None);
        assert_eq!(entry.evidence(), Evidence::Passed);
        entry.commit = Some("d".repeat(40));
        assert_eq!(entry.evidence(), Evidence::Missing);
    }

    #[test]
    fn a_doubt_after_an_interruption_keeps_the_claim() {
        let mut entry = BeadEntry::new(BeadState::Running, at(0));
        entry.claim(1, None, None, at(1));
        let settle = |phase, claim| Settlement::of_start(&entry, phase, claim, "Alice");
        let same = Claim::Claimant { is_unchanged: true };
        let changed = Claim::Claimant {
            is_unchanged: false,
        };
        let other = Claim::Other { status: "closed" };
        let (claiming, launching) = (AttemptPhase::Claiming, AttemptPhase::Launching);
        for (phase, claim, state, release) in [
            (claiming, Claim::Free, BeadState::Failed, false),
            (claiming, same, BeadState::Escalated, false),
            (launching, same, BeadState::Failed, true),
            (launching, changed, BeadState::Escalated, false),
            (launching, other, BeadState::Escalated, false),
        ] {
            let found = settle(phase, claim);
            assert_eq!((found.state, found.release), (state, release), "{claim:?}");
        }
        // An escalated bead stays with the operator.
        let settlement = settle(launching, same);
        entry.escalate("help".to_owned());
        let kept = settlement.after(&entry);
        assert_eq!((kept.state, kept.release), (BeadState::Escalated, false));
        entry.settle(kept, None, at(2));
        assert_eq!(entry.note.as_deref(), Some("help"));
        assert!(entry.open_attempt().is_none());
    }
}
