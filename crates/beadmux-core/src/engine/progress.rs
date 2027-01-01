//! The record of a run and its transitions. The record changes only with the
//! functions of this file. They do no I/O: the driver
//! ([`Runner`](crate::course::runner::Runner)) writes the record before and
//! after each effect.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Report, next_attempt};
use crate::course::check::is_value;
use crate::course::plan::PlanChange;
use crate::course::question::{Cause, Choice, Place, Question, Reply, Revision};
use crate::course::{
    Action, Course, CourseError, Exhausted, Fact, FailureKind, Navpoint, Response, Result,
    StartInputs, StartSnapshot,
};
use crate::worktree;

/// Version 2 has the question, the decisions and the sessions. Version 3 has
/// [`Outcome::Held`]. Version 4 has the changes of the steps.
pub const PROGRESS_VERSION: u32 = 4;
/// A new driver has this time to take its lock.
const START_GRACE: TimeDelta = TimeDelta::seconds(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Starting,
    /// A new driver continues the voyage.
    Resuming,
    Running,
    Waiting,
    /// The operator paused the voyage before the next launch.
    Paused,
    Failed,
    Decision,
    Interrupted,
    /// The operator has the remaining work. This state is final.
    HandedOff,
    Completed,
}

impl State {
    /// The run ended. Nothing starts a step again, except a retry of the
    /// operator after a failure.
    pub fn is_final(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::HandedOff)
    }
}

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Starting => "starting",
            Self::Resuming => "resuming",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Decision => "decision",
            Self::Interrupted => "interrupted",
            Self::HandedOff => "handed-off",
            Self::Completed => "completed",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Next {
    Launch,
    Poll,
    Inspect,
    Ask,
    Stop,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Outcome {
    Passed(StartInputs),
    Failed(FailureKind, String),
    Waiting(String),
    /// The agent session with this name shows a dialog of its provider. Only
    /// the operator answers it, in the session.
    Dialog(String),
    /// Only the operator can continue, whatever the failure rules tell. For
    /// example, the worker is gone or its branch changed.
    Held(String),
    /// The action had a result for an old issue or an old commit. Only the
    /// runner gives this outcome.
    Rejected(String),
}

impl Outcome {
    pub(crate) fn is_wait(&self) -> bool {
        matches!(self, Self::Waiting(_) | Self::Dialog(_))
    }
}

/// The first write is the intent. Polls keep the operation id and deadline.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub navpoint: String,
    pub number: u32,
    pub started_at: DateTime<Utc>,
    pub deadline: DateTime<Utc>,
    pub operation: Uuid,
    pub outcome: Option<Outcome>,
    pub evidence: Vec<String>,
    pub finished_at: Option<DateTime<Utc>>,
    /// The agent session of the operation.
    #[serde(default)]
    pub session: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    pub version: u32,
    pub id: String,
    pub operator: String,
    pub branch: Option<String>,
    pub simulation: bool,
    pub limits_minutes: BTreeMap<String, u32>,
    pub state: State,
    pub current: String,
    pub attempt: u32,
    pub next: Next,
    pub reason: Option<String>,
    pub outstanding: Option<Uuid>,
    pub updated_at: DateTime<Utc>,
    pub facts: StartInputs,
    pub attempts: Vec<Attempt>,
    /// The fingerprint of the bead that the completed work is for.
    #[serde(default)]
    pub issue: Option<String>,
    /// The open question.
    #[serde(default)]
    pub question: Option<Question>,
    /// The questions with an applied answer, the oldest first. The text of
    /// the last one is a note for the next attempt.
    #[serde(default)]
    pub decisions: Vec<Question>,
    /// The changes of the remaining steps, the oldest first. The last one has
    /// the present course ([`Voyage::course`](crate::course::runner::Voyage::course)).
    #[serde(default)]
    pub plans: Vec<PlanChange>,
}

/// How an attempt starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Entry {
    /// A new operation.
    New,
    /// The recorded operation, which had no effect.
    Again,
    /// The recorded operation runs.
    Poll,
}

impl Progress {
    /// The record of a new run. The run keeps the id of `start` to its end.
    pub(crate) fn start(start: &StartSnapshot, operator: String, simulation: bool) -> Result<Self> {
        let first = start.course.navpoints.first();
        let first = first.ok_or_else(|| CourseError::InvalidRecord(start.id.clone()))?;
        let bead = start.inputs.get(&Fact::Bead);
        Ok(Self {
            version: PROGRESS_VERSION,
            id: start.id.clone(),
            operator,
            branch: bead.map(|id| worktree::default_branch(id)),
            simulation,
            limits_minutes: limits(&start.course),
            state: State::Starting,
            current: first.id.clone(),
            attempt: 1,
            next: Next::Launch,
            reason: None,
            outstanding: None,
            updated_at: start.started_at,
            facts: start.inputs.clone(),
            attempts: Vec::new(),
            issue: None,
            question: None,
            decisions: Vec::new(),
            plans: Vec::new(),
        })
    }

    /// The record of a new run has no work.
    pub(crate) fn is_new(&self, start: &StartSnapshot) -> bool {
        let first = start.course.navpoints.first();
        self.attempt == 1
            && first.is_some_and(|step| step.id == self.current)
            && self.attempts.is_empty()
            && self.outstanding.is_none()
            && self.facts == start.inputs
    }

    pub(crate) fn needs_driver(&self) -> bool {
        self.is_active() && !self.is_starting()
    }

    /// A driver can still come up.
    pub(crate) fn is_starting(&self) -> bool {
        matches!(self.state, State::Starting | State::Resuming)
            && Utc::now() - self.updated_at < START_GRACE
    }

    /// The record tells that a driver runs or starts.
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            State::Starting | State::Resuming | State::Running | State::Waiting
        )
    }

    /// The bead or the Linear issue of the voyage.
    pub(crate) fn subject(&self) -> Result<(Fact, String)> {
        [Fact::Bead, Fact::LinearIssue]
            .into_iter()
            .find_map(|fact| Some((fact, self.facts.get(&fact)?.clone())))
            .ok_or_else(|| CourseError::InvalidRecord(self.id.clone()))
    }

    pub(crate) fn owns_issue(&self) -> bool {
        match self.state {
            State::Interrupted => !self.simulation,
            state => !state.is_final(),
        }
    }

    /// The outstanding operation stays in the record without a result.
    pub(crate) fn hand_off(&mut self) {
        self.state = State::HandedOff;
        self.next = Next::Stop;
        self.reason = Some("the operator has the remaining work".into());
    }

    pub(crate) fn interrupt(&mut self, reason: &str) {
        self.state = State::Interrupted;
        self.next = Next::Inspect;
        self.reason = Some(reason.into());
    }

    /// Stops before a launch.
    pub(crate) fn pause(&mut self) {
        self.state = State::Paused;
        self.reason = Some("paused by the operator".into());
    }

    /// One new driver can continue the run.
    pub(crate) fn resume(&mut self) {
        self.state = State::Resuming;
    }

    /// The run waits. Its attempt stays the same.
    pub(crate) fn wait(&mut self, reason: String) {
        self.state = State::Waiting;
        self.reason = Some(reason);
    }

    /// The record with the intent of the next attempt. The driver writes it
    /// before the effect.
    pub(crate) fn begin(&self, entry: Entry, limit: TimeDelta) -> Self {
        let mut next = self.clone();
        let now = Utc::now();
        if entry == Entry::New {
            let operation = Uuid::new_v4();
            next.attempts.push(Attempt {
                navpoint: next.current.clone(),
                number: next.attempt,
                operation,
                started_at: now,
                deadline: now + limit,
                outcome: None,
                evidence: Vec::new(),
                finished_at: None,
                session: None,
            });
            next.outstanding = Some(operation);
        } else {
            next.extend(limit);
        }
        next.next = Next::Poll;
        next.state = State::Running;
        next.reason = None;
        next.updated_at = now;
        next
    }

    /// Gives the present attempt its complete time again.
    pub(crate) fn extend(&mut self, limit: TimeDelta) {
        if let Some(attempt) = self.attempts.last_mut() {
            attempt.deadline = Utc::now() + limit;
        }
    }

    /// Stores what `report` tells about the outstanding operation. Returns
    /// its outcome, when the action can have this outcome.
    pub(crate) fn take(&mut self, action: &Action, report: Report) -> Result<Outcome> {
        let attempt = self
            .attempts
            .last_mut()
            .filter(|attempt| Some(attempt.operation) == self.outstanding)
            .ok_or_else(|| CourseError::InvalidRecord(self.id.clone()))?;
        for reference in report.evidence {
            if !attempt.evidence.contains(&reference) {
                attempt.evidence.push(reference);
            }
        }
        attempt.session = report.session.or(attempt.session.take());
        let outcome = match report.outcome {
            Outcome::Passed(values)
                if values.len() != action.gives.len()
                    || values.iter().any(|(&fact, value)| {
                        !action.gives.contains(&fact) || !is_value(fact, value)
                    }) =>
            {
                Outcome::Failed(FailureKind::Trouble, "invalid action outputs".into())
            }
            Outcome::Rejected(_) => {
                Outcome::Failed(FailureKind::Trouble, "invalid action outcome".into())
            }
            outcome => outcome,
        };
        let wait = match &outcome {
            Outcome::Waiting(reason) => reason.clone(),
            Outcome::Dialog(session) => {
                attempt.session = Some(session.clone());
                format!(
                    "the session {session} shows a dialog. Answer it with: bdm attach {session}"
                )
            }
            _ => return Ok(outcome),
        };
        attempt.outcome = Some(outcome.clone());
        self.wait(wait);
        Ok(outcome)
    }

    /// Stores the outcome of the outstanding operation. An outcome for an old
    /// issue or an old commit is rejected. Until [`Progress::conclude`], a
    /// resume can use the outcome again.
    pub(crate) fn judge(
        &mut self,
        action: &Action,
        mut outcome: Outcome,
        now: &Revision,
    ) -> Outcome {
        let mut expected = self.revision();
        if action.gives.contains(&Fact::Commit) {
            expected.commit = match &outcome {
                Outcome::Passed(values) => values.get(&Fact::Commit).cloned(),
                _ => None,
            };
        }
        if let Some(why) = expected.moved(now) {
            outcome = Outcome::Rejected(format!("{why} during the action"));
        }
        if let Some(attempt) = self.attempts.last_mut() {
            attempt.outcome = Some(outcome.clone());
        }
        outcome
    }

    /// Ends the outstanding operation with `outcome` and selects what
    /// follows: the next step, a retry, a return, a question or the end. One
    /// write stores all of it.
    pub(crate) fn conclude(
        &mut self,
        steps: &[Navpoint],
        action: &Action,
        outcome: Outcome,
        now: Revision,
    ) -> Result<()> {
        let invalid = || CourseError::InvalidRecord(self.id.clone());
        let index = steps.iter().position(|step| step.id == self.current);
        let index = index.ok_or_else(invalid)?;
        if outcome.is_wait() {
            return Err(invalid());
        }
        if let Some(attempt) = self.attempts.last_mut() {
            attempt.finished_at = Some(Utc::now());
        }
        self.outstanding = None;
        let before = self.facts.keys().copied().collect();
        let after = match outcome {
            Outcome::Passed(values) => {
                if let Some(bead) = values.get(&Fact::Bead) {
                    self.branch = Some(worktree::default_branch(bead));
                }
                self.facts.extend(values);
                if let Some(step) = steps.get(index + 1) {
                    self.select(&step.id);
                } else {
                    self.state = State::Completed;
                    self.next = Next::Stop;
                }
                action.after_success(&before)
            }
            Outcome::Failed(kind, reason) => {
                self.failure(&steps[index], kind, &reason, now);
                action.after_failure(&before)
            }
            Outcome::Rejected(why) => {
                self.ask(Cause::Changed, &why, now);
                action.after_failure(&before)
            }
            Outcome::Held(why) => {
                self.ask(Cause::Held, &why, now);
                action.after_failure(&before)
            }
            Outcome::Waiting(_) | Outcome::Dialog(_) => before,
        };
        self.facts.retain(|fact, _| after.contains(fact));
        Ok(())
    }

    /// Compares the bead and the branch with the completed work before a
    /// launch. False: the run asks.
    pub(crate) fn admit(&mut self, now: Revision) -> bool {
        if let Some(why) = self.revision().moved(&now) {
            let text = format!("{why} before the action");
            // A recorded intent had no effect, so it ends here.
            if self.outstanding.take().is_some()
                && let Some(attempt) = self.attempts.last_mut()
            {
                attempt.outcome = Some(Outcome::Rejected(text.clone()));
                attempt.finished_at = Some(Utc::now());
            }
            self.ask(Cause::Changed, &text, now);
            return false;
        }
        self.issue = now.issue.or(self.issue.take());
        true
    }

    /// Stores the new steps of a paused run. An operation without a result
    /// keeps its step. Else the run continues at the step `at`.
    pub(crate) fn revise(&mut self, change: PlanChange, at: usize) {
        self.limits_minutes = limits(&change.course);
        if self.outstanding.is_none()
            && let Some(next) = change.course.navpoints.get(at)
        {
            self.select(&next.id);
            self.state = State::Paused;
        }
        self.updated_at = change.at;
        self.plans.push(change);
    }

    fn select(&mut self, id: &str) {
        self.current = id.into();
        self.attempt = 1 + self.attempts.iter().filter(|a| a.navpoint == id).count() as u32;
        self.next = Next::Launch;
        self.state = State::Running;
    }

    /// What the next result must be for.
    fn revision(&self) -> Revision {
        Revision {
            issue: self.issue.clone(),
            commit: self.facts.get(&Fact::Commit).cloned(),
        }
    }

    /// Stops with a question for the operator.
    pub(crate) fn ask(&mut self, cause: Cause, text: &str, revision: Revision) {
        let last = self
            .attempts
            .last()
            .filter(|a| a.navpoint == self.current && a.number == self.attempt);
        self.question = Some(Question {
            id: Uuid::new_v4(),
            cause,
            navpoint: self.current.clone(),
            attempt: last.map(|a| a.number),
            operation: last.map(|a| a.operation),
            text: text.into(),
            evidence: last.map(|a| a.evidence.clone()).unwrap_or_default(),
            revision,
            asked_at: Utc::now(),
            place: Place::Pending,
            answer: None,
        });
        self.state = State::Decision;
        self.next = Next::Ask;
        self.reason = Some(text.into());
    }

    /// Applies the answer. `now` is the revision that the operator decided
    /// on. The completed work stays, but a judgment on an old issue or an old
    /// commit does not.
    pub(crate) fn answer(
        &mut self,
        steps: &[Navpoint],
        reply: Reply,
        now: &Revision,
    ) -> Result<()> {
        let Some(mut question) = self.question.take() else {
            return Err(CourseError::InvalidRecord(self.id.clone()));
        };
        let choice = reply.choice;
        question.answer = Some(reply);
        self.decisions.push(question);
        match choice {
            Choice::TakeOver => self.hand_off(),
            Choice::Stop => {
                self.state = State::Failed;
                self.next = Next::Stop;
                self.reason = Some("the operator ended the voyage".into());
            }
            Choice::Retry => {
                let old = self.revision();
                let gives = |fact: Fact| {
                    move |step: &Navpoint| {
                        step.def.action().is_some_and(|a| a.gives.contains(&fact))
                    }
                };
                let mut target = steps
                    .iter()
                    .position(|step| step.id == self.current)
                    .ok_or_else(|| CourseError::InvalidRecord(self.id.clone()))?;
                let differs =
                    |a: &Option<String>, b: &Option<String>| a.is_some() && b.is_some() && a != b;
                if differs(&old.commit, &now.commit) {
                    self.facts
                        .retain(|&f, _| f != Fact::Commit && !f.depends_on(Fact::Commit));
                    if let Some(at) = steps.iter().position(gives(Fact::Commit)) {
                        target = target.min(at);
                    }
                }
                if differs(&old.issue, &now.issue) {
                    self.facts
                        .retain(|f, _| !matches!(f, Fact::Requirements | Fact::Completeness));
                    let first = steps.iter().position(|step| !gives(Fact::Bead)(step));
                    target = target.min(first.unwrap_or_default());
                }
                self.issue = now.issue.clone().or(old.issue);
                self.reason = None;
                self.select(&steps[target].id);
            }
        }
        Ok(())
    }

    fn failure(&mut self, step: &Navpoint, kind: FailureKind, reason: &str, revision: Revision) {
        let rules = &step.on_failure;
        let response = match kind {
            FailureKind::Trouble => &rules.trouble,
            FailureKind::Defect => &rules.defect,
        };
        self.reason = Some(reason.into());
        let unclear = step
            .def
            .action()
            .is_some_and(|action| action.gives.contains(&Fact::Requirements));
        let mut cause = match kind {
            FailureKind::Trouble => Cause::Exhausted,
            FailureKind::Defect if unclear => Cause::Unclear,
            FailureKind::Defect => Cause::Dispute,
        };
        let ask = match response {
            Response::Ask => true,
            Response::Stop => false,
            Response::Retry { times } | Response::ReturnTo { times, .. } => {
                let failures = self
                    .attempts
                    .iter()
                    .filter(|a| {
                        a.navpoint == step.id
                            && matches!(a.outcome, Some(Outcome::Failed(k, _)) if k == kind)
                    })
                    .count() as u32;
                // The first attempt is not a retry.
                let allowed = times.unwrap_or_default().saturating_add(1);
                if next_attempt(failures, allowed).is_some() {
                    self.select(match response {
                        Response::ReturnTo { navpoint, .. } => navpoint,
                        _ => &step.id,
                    });
                    return;
                }
                self.reason = Some(format!("{kind} budget exhausted: {reason}"));
                cause = Cause::Exhausted;
                rules.exhausted == Exhausted::Ask
            }
        };
        if ask {
            let text = self.reason.clone().unwrap_or_default();
            self.ask(cause, &text, revision);
        } else {
            (self.state, self.next) = (State::Failed, Next::Stop);
        }
    }
}

/// The time limit of each step.
fn limits(course: &Course) -> BTreeMap<String, u32> {
    let steps = course.navpoints.iter();
    steps
        .filter_map(|step| Some((step.id.clone(), step.time_limit()?)))
        .collect()
}
