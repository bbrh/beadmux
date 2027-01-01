//! What a voyage tells the operator (ARCHITECTURE 8.42). The TUI, the CLI and
//! the summary for `bdm-bridge` use the same values. This module only reads.

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;

use super::control::HoldKind;
use super::question::Place;
use super::runner::{Attempt, Outcome, State, Voyage};
use super::{CourseError, CourseStore, Fact, FailureKind, Navpoint, Result};
use crate::decisions::one_line;
use crate::finish::At;

/// The version of the JSON of [`Summary`].
pub const SUMMARY_VERSION: u32 = 1;
/// The most voyages in a [`Summary`].
pub const SUMMARY_MAX: usize = 20;
/// The longest text of a [`Status`] in a [`Summary`], in characters.
const SUMMARY_TEXT: usize = 200;

/// The state of a voyage in one word.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// `bdm` or an agent does the work. A wait for CI or for a slot is here
    /// too.
    Running,
    /// The voyage goes on only after the operator did something ([`Need`]).
    Waiting,
    /// All steps passed.
    Completed,
    Failed,
    HandedOff,
}

/// What a waiting voyage needs from the operator.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Need {
    /// An agent session shows a dialog of its provider. The session already
    /// waits for the operator, so it is not a second issue.
    Dialog,
    /// A question. With [`Status::decision`], it is in the decision inbox.
    Decision,
    /// The result of the last operation is not certain.
    Inspect,
    /// The operator paused the voyage.
    Paused,
}

impl Need {
    /// True when the operator did not choose the wait.
    pub fn is_attention(self) -> bool {
        self != Self::Paused
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dialog => "dialog in the session",
            Self::Decision => "needs a decision",
            Self::Inspect => "needs an inspection",
            Self::Paused => "paused",
        }
    }
}

/// The status of a voyage.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Status {
    pub id: String,
    pub course: String,
    /// The bead, or before the import the key of the Linear issue.
    pub issue: Option<String>,
    pub simulation: bool,
    pub phase: Phase,
    pub need: Option<Need>,
    /// The name of the present navpoint.
    pub navpoint: String,
    /// The place of the present navpoint, from 1.
    pub step: usize,
    pub steps: usize,
    pub attempt: u32,
    /// Why the voyage waits or stopped, or what the present attempt corrects.
    pub reason: Option<String>,
    /// The next action, of the operator or of `bdm`.
    pub next: String,
    /// The agent session of the last attempt that had one.
    pub session: Option<String>,
    /// The record in the decision inbox.
    pub decision: Option<String>,
    /// Each step that changes the code passed. The voyage can still have
    /// checks and a pull request to do.
    pub implementation_finished: bool,
    /// The reference of the last test result, also of a failure.
    pub tests: Option<String>,
    pub ci: Option<String>,
    pub pull_request: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl Status {
    /// The state for the operator, for example `needs a decision`.
    pub fn label(&self) -> &'static str {
        match (self.need, self.phase) {
            (Some(need), _) => need.label(),
            (None, Phase::Running) => "running",
            (None, Phase::Waiting) => "waiting",
            (None, Phase::Completed) => "finished",
            (None, Phase::Failed) => "failed",
            (None, Phase::HandedOff) => "handed off",
        }
    }

    /// The difference between a finished implementation and a finished
    /// voyage. `None`: neither is there.
    pub fn milestone(&self) -> Option<String> {
        if self.phase == Phase::Completed {
            return Some(match &self.pull_request {
                Some(pr) => format!("The voyage is finished. Its pull request is {pr}."),
                None => "The voyage is finished.".to_owned(),
            });
        }
        let left = (self.steps + 1).saturating_sub(self.step);
        let noun = if left == 1 { "step" } else { "steps" };
        self.implementation_finished.then(|| {
            format!("The implementation is finished. The voyage is not: {left} {noun} left.")
        })
    }
}

/// The state of one step.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepState {
    Done,
    Current,
    /// It ran before, and it runs again after a return.
    Again,
    Ahead,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Step {
    pub id: String,
    pub name: String,
    pub state: StepState,
    pub attempts: u32,
}

/// The result of an attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Open,
    Waiting,
    Dialog,
    Passed,
    Defect,
    Trouble,
    Held,
    Rejected,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "no result yet",
            Self::Waiting => "waiting",
            Self::Dialog => "dialog",
            Self::Passed => "passed",
            Self::Defect => "defect",
            Self::Trouble => "trouble",
            Self::Held => "held",
            Self::Rejected => "rejected",
        }
    }

    fn is_failure(self) -> bool {
        matches!(
            self,
            Self::Defect | Self::Trouble | Self::Held | Self::Rejected
        )
    }
}

/// One attempt with its result and what followed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Past {
    pub navpoint: String,
    pub name: String,
    pub number: u32,
    pub verdict: Verdict,
    /// What failed, or what the attempt waits for.
    pub text: Option<String>,
    pub evidence: Vec<String>,
    pub session: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// The step that followed a failure, for example `returned to Implement`.
    pub then: Option<String>,
}

impl Voyage {
    fn name_of(&self, id: &str) -> String {
        let step = self.step(id);
        step.map_or(id, |step| step.def.name.as_str()).to_owned()
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.course().navpoints.iter().position(|s| s.id == id)
    }

    fn need(&self) -> Option<Need> {
        let p = &self.progress;
        match p.state {
            State::Decision => Some(Need::Decision),
            State::Interrupted => Some(Need::Inspect),
            State::Paused => Some(Need::Paused),
            State::Waiting => {
                let last = p.attempts.last().filter(|_| p.outstanding.is_some())?;
                matches!(last.outcome, Some(Outcome::Dialog(_))).then_some(Need::Dialog)
            }
            _ => None,
        }
    }

    /// The failure that the present attempt corrects.
    fn corrects(&self) -> Option<String> {
        let p = &self.progress;
        let is_present = |a: &&Attempt| p.outstanding == Some(a.operation);
        let last = p.attempts.iter().rev().find(|a| !is_present(a))?;
        let (verdict, text) = verdict(last);
        (p.is_active() && verdict.is_failure()).then(|| {
            let text = text.unwrap_or_default();
            format!("after {}: {text}", self.name_of(&last.navpoint))
        })
    }

    /// What stays with the operator after the last step. No voyage merges.
    fn remains(&self) -> Option<String> {
        let p = &self.progress;
        let fact = |fact| p.facts.get(&fact).map(String::as_str);
        let at = match p.simulation {
            true => At::Simulation,
            false => At::of_course(self.course(), fact(Fact::Target)),
        };
        let pull = fact(Fact::PullRequest).or_else(|| fact(Fact::DraftPullRequest));
        at.remains(p.branch.as_deref(), pull)
    }

    fn next_action(&self, need: Option<Need>, session: Option<&str>) -> String {
        let p = &self.progress;
        let name = self.name_of(&p.current);
        let question = p.question.as_ref();
        match (p.state, need) {
            (_, Some(Need::Dialog)) => {
                format!(
                    "answer the dialog in the session {}",
                    session.unwrap_or("?")
                )
            }
            (_, Some(Need::Decision)) => match question.map(|q| (&q.place, &q.answer)) {
                Some((Place::Inbox(record), None)) => {
                    format!("answer {record} in the decision inbox, then resume")
                }
                Some((_, None)) => "answer the question of the voyage".to_owned(),
                _ => "resume the voyage".to_owned(),
            },
            (_, Some(Need::Inspect)) => {
                "inspect the last operation, then resume or take over".to_owned()
            }
            (_, Some(Need::Paused)) => format!("resume at {name}"),
            (State::Completed, _) => self.remains().unwrap_or_else(|| "nothing".to_owned()),
            (State::Failed, _) => {
                let last = p.attempts.last().map(verdict);
                if last.is_some_and(|(verdict, _)| verdict.is_failure()) {
                    format!("retry {name}, or start a new voyage")
                } else {
                    "start a new voyage".to_owned()
                }
            }
            (State::HandedOff, _) => "you have the remaining work".to_owned(),
            _ => match self.hold.as_ref().map(|hold| hold.kind) {
                Some(HoldKind::Pause) => format!("{name} ends, then the voyage pauses"),
                Some(HoldKind::HandOff) => format!("{name} ends, then you have the work"),
                None => format!("{name} runs"),
            },
        }
    }

    pub fn status(&self) -> Status {
        let p = &self.progress;
        let steps = &self.course().navpoints;
        let at = self.position(&p.current).unwrap_or_default();
        let need = self.need();
        let gives = |step: &Navpoint, fact: Fact| {
            step.def.action().is_some_and(|a| a.gives.contains(&fact))
        };
        let worker = steps.iter().rposition(|step| gives(step, Fact::Commit));
        let is_completed = p.state == State::Completed;
        let session = p.attempts.iter().rev().find_map(|a| a.session.clone());
        let fact = |fact: Fact| p.facts.get(&fact).cloned();
        let evidence = |fact: Fact| {
            let mut attempts = p.attempts.iter().rev();
            let last = attempts.find(|a| self.step(&a.navpoint).is_some_and(|s| gives(s, fact)))?;
            last.evidence.first().cloned()
        };
        Status {
            id: self.start.id.clone(),
            course: self.course().name.clone(),
            issue: fact(Fact::Bead).or_else(|| fact(Fact::LinearIssue)),
            simulation: p.simulation,
            phase: match p.state {
                State::Completed => Phase::Completed,
                State::Failed => Phase::Failed,
                State::HandedOff => Phase::HandedOff,
                _ if need.is_some() => Phase::Waiting,
                _ => Phase::Running,
            },
            need,
            navpoint: self.name_of(&p.current),
            step: at + 1,
            steps: steps.len(),
            attempt: p.attempt,
            reason: match (&p.reason, need, &self.hold) {
                (_, Some(Need::Paused), Some(hold)) => Some(match &hold.reason {
                    Some(reason) => format!("paused by {}: {reason}", hold.by),
                    None => format!("paused by {}", hold.by),
                }),
                (Some(reason), ..) => Some(reason.clone()),
                (None, Some(Need::Decision), _) => p.question.as_ref().map(|q| q.text.clone()),
                (None, ..) => self.corrects(),
            },
            next: self.next_action(need, session.as_deref()),
            session,
            decision: p.question.as_ref().and_then(|q| match &q.place {
                Place::Inbox(record) => Some(record.clone()),
                Place::Pending | Place::Voyage => None,
            }),
            implementation_finished: worker.is_some_and(|worker| is_completed || worker < at),
            tests: fact(Fact::Tests).or_else(|| evidence(Fact::Tests)),
            ci: fact(Fact::Ci).or_else(|| evidence(Fact::Ci)),
            pull_request: fact(Fact::PullRequest).or_else(|| fact(Fact::DraftPullRequest)),
            updated_at: p.updated_at,
        }
    }

    /// The steps in their order.
    pub fn steps(&self) -> Vec<Step> {
        let p = &self.progress;
        let current = self.position(&p.current).unwrap_or_default();
        let steps = self.course().navpoints.iter().enumerate();
        steps
            .map(|(at, step)| {
                let ran = p.attempts.iter().filter(|a| a.navpoint == step.id);
                let attempts = u32::try_from(ran.count()).unwrap_or(u32::MAX);
                let state = if p.state == State::Completed || at < current {
                    StepState::Done
                } else if at == current {
                    StepState::Current
                } else if attempts > 0 {
                    StepState::Again
                } else {
                    StepState::Ahead
                };
                Step {
                    id: step.id.clone(),
                    name: step.def.name.clone(),
                    state,
                    attempts,
                }
            })
            .collect()
    }

    /// The attempts, the oldest first.
    pub fn past(&self) -> Vec<Past> {
        let p = &self.progress;
        let attempts = p.attempts.iter().enumerate();
        attempts
            .map(|(at, attempt)| {
                let (verdict, text) = verdict(attempt);
                let following = match p.attempts.get(at + 1) {
                    Some(next) => Some(next.navpoint.as_str()),
                    // The runner selected the step, and it did not start.
                    None if p.is_active() || p.state == State::Paused => Some(p.current.as_str()),
                    None => None,
                };
                let then = following
                    .filter(|_| verdict.is_failure() && p.outstanding != Some(attempt.operation));
                Past {
                    navpoint: attempt.navpoint.clone(),
                    name: self.name_of(&attempt.navpoint),
                    number: attempt.number,
                    verdict,
                    text,
                    evidence: attempt.evidence.clone(),
                    session: attempt.session.clone(),
                    started_at: attempt.started_at,
                    finished_at: attempt.finished_at,
                    then: then.map(|next| {
                        let is_earlier = self.position(next) < self.position(&attempt.navpoint);
                        match next == attempt.navpoint {
                            true => "tried again".to_owned(),
                            false if is_earlier => format!("returned to {}", self.name_of(next)),
                            false => format!("continued at {}", self.name_of(next)),
                        }
                    }),
                }
            })
            .collect()
    }
}

fn verdict(attempt: &Attempt) -> (Verdict, Option<String>) {
    match &attempt.outcome {
        None => (Verdict::Open, None),
        Some(Outcome::Passed(_)) => (Verdict::Passed, None),
        Some(Outcome::Waiting(why)) => (Verdict::Waiting, Some(why.clone())),
        Some(Outcome::Dialog(session)) => (Verdict::Dialog, Some(session.clone())),
        Some(Outcome::Failed(FailureKind::Defect, why)) => (Verdict::Defect, Some(why.clone())),
        Some(Outcome::Failed(FailureKind::Trouble, why)) => (Verdict::Trouble, Some(why.clone())),
        Some(Outcome::Held(why)) => (Verdict::Held, Some(why.clone())),
        Some(Outcome::Rejected(why)) => (Verdict::Rejected, Some(why.clone())),
    }
}

/// The voyages of a project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fleet {
    /// The newest first.
    pub voyages: Vec<Voyage>,
    /// The records that this `bdm` cannot read.
    pub unreadable: usize,
}

/// The voyages of a project for `bdm-bridge`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Summary {
    pub version: u32,
    /// The running and the waiting voyages. Those that need the operator are
    /// first.
    pub voyages: Vec<Status>,
    /// The running and waiting voyages that are not in the list.
    pub more: usize,
    /// The voyages that completed in the last 24 hours.
    pub finished: usize,
    /// The voyages that failed in the last 24 hours.
    pub failed: usize,
    pub unreadable: usize,
}

impl Fleet {
    pub fn summary(&self, now: DateTime<Utc>) -> Summary {
        let mut open = Vec::new();
        let (mut finished, mut failed) = (0, 0);
        for mut status in self.voyages.iter().map(Voyage::status) {
            let is_recent = now - status.updated_at < TimeDelta::hours(24);
            match status.phase {
                Phase::Completed => finished += usize::from(is_recent),
                Phase::Failed => failed += usize::from(is_recent),
                Phase::HandedOff => {}
                Phase::Running | Phase::Waiting => {
                    let texts = [&mut status.course, &mut status.navpoint, &mut status.next];
                    for text in texts.into_iter().chain(&mut status.reason) {
                        *text = one_line(text).chars().take(SUMMARY_TEXT).collect();
                    }
                    open.push(status);
                }
            }
        }
        // The sort is stable, so the newest stays first in each group.
        open.sort_by_key(|status| match status.need {
            Some(need) if need.is_attention() => 0,
            Some(_) => 1,
            None => 2,
        });
        let more = open.len().saturating_sub(SUMMARY_MAX);
        open.truncate(SUMMARY_MAX);
        Summary {
            version: SUMMARY_VERSION,
            voyages: open,
            more,
            finished,
            failed,
            unreadable: self.unreadable,
        }
    }
}

impl CourseStore {
    /// Reads the record of each voyage, with its id. A start that stopped
    /// before its first record is not a voyage.
    pub(crate) fn readings(&self) -> Result<Vec<(String, Result<Voyage>)>> {
        let ids = self.voyage_ids()?.into_iter();
        let readings = ids.map(|id| {
            let voyage = self.status(&id);
            (id, voyage)
        });
        let is_voyage = |read: &Result<Voyage>| !matches!(read, Err(CourseError::UnknownVoyage(_)));
        Ok(readings.filter(|(_, read)| is_voyage(read)).collect())
    }

    /// Reads all voyages. One bad record does not hide the others.
    pub fn fleet(&self) -> Result<Fleet> {
        let mut fleet = Fleet::default();
        for (id, voyage) in self.readings()? {
            match voyage {
                Ok(voyage) => fleet.voyages.push(voyage),
                Err(error) => {
                    tracing::debug!(id, %error, "cannot read the voyage");
                    fleet.unreadable += 1;
                }
            }
        }
        let key = |voyage: &Voyage| (voyage.start.started_at, voyage.start.id.clone());
        fleet.voyages.sort_by_key(|v| std::cmp::Reverse(key(v)));
        Ok(fleet)
    }
}
