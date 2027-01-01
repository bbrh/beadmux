//! The commands of the operator on a voyage: pause, resume, retry, answer and
//! take over. A command never launches an action. The hold is in its own
//! file, because the driver owns the progress record while it runs.
//!
//! The lock order is the selection lock, the control lock, the driver lock. A
//! driver has its lock already, so a command never waits long for it.

use std::time::Duration;

use beadmux_beads::BeadsError;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::question::{self, Cause, Choice, Place, Reply, Revision};
use super::runner::{Actions, Outcome, Progress, Runner, State, Voyage};
use super::{CourseError, CourseStore, Fact, Result};
use crate::Flock;
use crate::decisions::{self, Backend, DecisionError};
use crate::delegate::StepCaller;
use crate::delegate::run::{lock, read_versioned, write_record};
use crate::engine::{self, Command};

const VERSION: u32 = 1;
const CONTROL: &str = "control.json";
const LOCK: &str = "control.lock";
/// A driver that wrote its last state ends in this time.
const EXIT_TRIES: u32 = 40;
const EXIT_WAIT: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldKind {
    /// No new launch until a resume.
    Pause,
    /// No new launch. The operator has the remaining work.
    HandOff,
}

/// The request of the operator to a voyage.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub kind: HoldKind,
    pub by: String,
    pub at: DateTime<Utc>,
    pub reason: Option<String>,
}

impl Hold {
    pub(super) fn is_hand_off(&self) -> bool {
        self.kind == HoldKind::HandOff
    }
}

/// What a voyage with this request can do.
pub(super) fn control_of(hold: Option<&Hold>) -> engine::Control {
    match hold.map(|hold| hold.kind) {
        None => engine::Control::Active,
        Some(HoldKind::Pause) => engine::Control::Paused,
        Some(HoldKind::HandOff) => engine::Control::HandedOff,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    version: u32,
    hold: Option<Hold>,
}

/// The result of a command that lets a voyage continue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Woken {
    pub voyage: Voyage,
    /// The caller must start a driver. False: the driver still runs.
    pub needs_driver: bool,
}

/// The input of [`Runner::answer`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Decided {
    /// The question that the operator saw.
    pub question: Uuid,
    pub choice: Choice,
    pub text: Option<String>,
}

pub(super) fn refused(id: &str, step: &'static str, reason: impl Into<String>) -> CourseError {
    CourseError::Refused {
        id: id.into(),
        step,
        reason: reason.into(),
    }
}

impl CourseStore {
    pub(super) fn hold(&self, id: &str) -> Result<Option<Hold>> {
        let path = self.voyage_dir(id)?.join(CONTROL);
        let control: Option<Control> = read_versioned(&path, VERSION)?;
        Ok(control.and_then(|control| control.hold))
    }

    fn set_hold(&self, id: &str, hold: Option<Hold>) -> Result<()> {
        let path = self.voyage_dir(id)?.join(CONTROL);
        let version = VERSION;
        Ok(write_record(&path, &Control { version, hold })?)
    }

    pub(super) fn lock_control(&self, id: &str) -> Result<Flock> {
        Ok(lock(&self.voyage_dir(id)?.join(LOCK))?)
    }

    fn load_progress(&self, id: &str) -> Result<Progress> {
        self.progress(id)?
            .ok_or_else(|| CourseError::UnknownVoyage(id.into()))
    }

    /// The driver lock and the record. `None`: a driver runs or starts. A
    /// driver that wrote its last state gets a short time to end.
    pub(super) fn stopped(&self, id: &str) -> Result<Option<(Flock, Progress)>> {
        for _ in 0..EXIT_TRIES {
            if let Some(driver) = self.own(id)? {
                let mut progress = self.load_progress(id)?;
                if progress.is_starting() {
                    return Ok(None);
                }
                if progress.is_active() {
                    progress.interrupt("guest driver stopped");
                }
                return Ok(Some((driver, progress)));
            }
            if self.load_progress(id)?.is_active() {
                return Ok(None);
            }
            std::thread::sleep(EXIT_WAIT);
        }
        Err(CourseError::Busy(id.into()))
    }
}

impl<B: Backend> Runner<'_, B> {
    /// Prevents each new launch. An action that runs continues, and the
    /// voyage keeps its result. After the return, the record has the intent
    /// of each launch that can still have an effect.
    pub async fn pause(
        &self,
        caller: &StepCaller,
        id: &str,
        operator: String,
        reason: Option<String>,
    ) -> Result<Voyage> {
        caller.check_operator("pause a course")?;
        let id = id.to_owned();
        self.store
            .run(move |store| {
                store.status(&id)?;
                let _control = store.lock_control(&id)?;
                let voyage = store.status(&id)?;
                let p = &voyage.progress;
                if p.state == State::Paused {
                    return Ok(voyage);
                }
                let control = control_of(voyage.hold.as_ref());
                if control.apply(Command::Pause).is_err()
                    || !(p.is_active() || p.state == State::Decision)
                {
                    return Err(refused(&id, "pause", format!("its state is {}", p.state)));
                }
                if voyage.hold.is_none() {
                    store.set_hold(&id, Some(hold(HoldKind::Pause, operator, reason)))?;
                }
                store.status(&id)
            })
            .await
    }

    /// Hands the remaining work to the operator. `bdm` stops no session and
    /// removes no branch and no worktree. The warning tells that the question
    /// of the voyage is still in the inbox.
    pub async fn take_over(
        &self,
        caller: &StepCaller,
        id: &str,
        operator: String,
        reason: Option<String>,
    ) -> Result<(Voyage, Option<String>)> {
        caller.check_operator("take a course over")?;
        let key = id.to_owned();
        let voyage = self
            .store
            .run(move |store| {
                store.status(&key)?;
                let _control = store.lock_control(&key)?;
                let voyage = store.status(&key)?;
                let state = voyage.progress.state;
                if state.is_final() {
                    return Err(refused(&key, "take over", format!("its state is {state}")));
                }
                if control_of(voyage.hold.as_ref()).is_open() {
                    store.set_hold(&key, Some(hold(HoldKind::HandOff, operator, reason)))?;
                }
                // A driver that runs does this at its next step. A driver
                // that starts finds the hold.
                match store.stopped(&key) {
                    Ok(Some((_driver, mut progress))) if !progress.state.is_final() => {
                        progress.hand_off();
                        progress.updated_at = Utc::now();
                        store.save(&progress)?;
                    }
                    Ok(_) | Err(CourseError::Busy(_)) => {}
                    Err(error) => return Err(error),
                }
                store.status(&key)
            })
            .await?;
        let mut warning = None;
        if let (Some(inbox), Some(question)) = (&self.inbox, &voyage.progress.question) {
            let reason = "The operator took the voyage over.";
            match question::withdraw(inbox, id, question, reason).await {
                Ok(()) | Err(DecisionError::AlreadyAnswered { .. }) => {}
                Err(error) => warning = Some(format!("cannot close the question: {error}")),
            }
        }
        Ok((voyage, warning))
    }

    /// Ends a pause, takes the answer of the inbox or reconciles an
    /// interrupted operation. The new driver does the last two.
    pub async fn resume(&self, caller: &StepCaller, id: &str) -> Result<Woken> {
        const STEP: &str = "resume";
        caller.check_operator("resume a course")?;
        let voyage = self.read(id).await?;
        if let Some(question) = &voyage.progress.question {
            match (&question.place, &self.inbox) {
                (Place::Inbox(record), Some(inbox)) => {
                    match inbox.get(&record.as_str().into()).await {
                        Ok(record)
                            if matches!(
                                record.state(),
                                decisions::State::Open | decisions::State::Deferred
                            ) =>
                        {
                            return Err(DecisionError::NotAnswered {
                                state: record.state(),
                                id: record.id,
                            }
                            .into());
                        }
                        // The driver asks again on the voyage.
                        Ok(_)
                        | Err(DecisionError::NotARecord(_))
                        | Err(DecisionError::Beads(BeadsError::NotFound(_))) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                (Place::Voyage, _) if question.answer.is_none() => {
                    let reason = format!("answer the question {} first", question.id);
                    return Err(refused(id, STEP, reason));
                }
                _ => {}
            }
        }
        self.wake(&voyage, STEP, true, |progress| {
            match (progress.state, &progress.question) {
                (State::Paused | State::Interrupted, _) | (State::Decision, Some(_)) => Ok(()),
                (state, _) => Err(format!("its state is {state}")),
            }
        })
        .await
    }

    /// Runs the last action again after a failure. An operation without a
    /// certain result is not a failure: a resume reconciles it.
    pub async fn retry(
        &self,
        caller: &StepCaller,
        id: &str,
        navpoint: &str,
        operator: String,
        actions: &mut impl Actions,
    ) -> Result<Woken> {
        const STEP: &str = "retry";
        caller.check_operator("retry an action of a course")?;
        let voyage = self.read(id).await?;
        let navpoint = navpoint.to_owned();
        let seen = voyage.progress.attempts.len();
        let check = move |progress: &Progress| {
            let failed = progress.attempts.last().is_some_and(|last| {
                last.navpoint == navpoint
                    && matches!(
                        last.outcome,
                        Some(Outcome::Failed(..) | Outcome::Rejected(_) | Outcome::Held(_))
                    )
            });
            if !failed || progress.outstanding.is_some() || progress.attempts.len() != seen {
                return Err(format!("{navpoint} is not the action that failed last"));
            }
            match progress.state {
                State::Failed | State::Decision | State::Interrupted => Ok(()),
                state => Err(format!("its state is {state}")),
            }
        };
        check(&voyage.progress).map_err(|reason| refused(id, STEP, reason))?;
        let reply = reply(&voyage, Choice::Retry, None, operator, actions).await?;
        if let (Some(inbox), Some(question)) = (&self.inbox, &voyage.progress.question) {
            let reason = "The operator retried the action.";
            question::withdraw(inbox, id, question, reason).await?;
        }
        self.wake(&voyage, STEP, false, move |progress| {
            check(progress)?;
            if progress.question.is_none() {
                let text = progress.reason.clone().unwrap_or_default();
                progress.ask(Cause::Exhausted, &text, reply.revision.clone());
            }
            if let Some(question) = &mut progress.question {
                question.place = Place::Voyage;
                question.answer = Some(reply);
            }
            Ok(())
        })
        .await
    }

    /// Answers a question that is on the voyage. The id of an old question
    /// changes nothing.
    pub async fn answer(
        &self,
        caller: &StepCaller,
        id: &str,
        decided: Decided,
        operator: String,
        actions: &mut impl Actions,
    ) -> Result<Woken> {
        caller.check_operator("answer a question of a course")?;
        let voyage = self.read(id).await?;
        let Decided {
            question,
            choice,
            text,
        } = decided;
        let reply = reply(&voyage, choice, text, operator, actions).await?;
        let check = move |progress: &Progress| {
            let open = progress
                .question
                .as_ref()
                .filter(|open| open.id == question && open.answer.is_none())
                .ok_or_else(|| format!("{question} is not its open question"))?;
            match &open.place {
                Place::Inbox(record) => Err(format!(
                    "the question is in the inbox: bdm decisions answer {record}"
                )),
                Place::Pending | Place::Voyage => Ok(()),
            }
        };
        check(&voyage.progress).map_err(|reason| refused(id, "answer", reason))?;
        // A driver that stopped after it asked did not store the record.
        if let (Some(inbox), Some(question)) = (&self.inbox, &voyage.progress.question) {
            let reason = "The operator answered on the voyage.";
            question::withdraw(inbox, id, question, reason).await?;
        }
        self.wake(&voyage, "answer", false, move |progress| {
            check(progress)?;
            if let Some(question) = &mut progress.question {
                question.answer = Some(reply);
            }
            Ok(())
        })
        .await
    }

    async fn read(&self, id: &str) -> Result<Voyage> {
        let id = id.to_owned();
        self.store.run(move |store| store.status(&id)).await
    }

    /// Changes a stopped voyage so that one new driver can continue it. A
    /// voyage that released its issue must get it again first. Only a resume
    /// ends the pause.
    async fn wake(
        &self,
        seen: &Voyage,
        step: &'static str,
        ends_pause: bool,
        change: impl FnOnce(&mut Progress) -> Result<(), String> + Send + 'static,
    ) -> Result<Woken> {
        let bead = seen.progress.facts.get(&Fact::Bead).cloned();
        let sessions: Vec<String> = seen
            .progress
            .attempts
            .iter()
            .filter_map(|attempt| attempt.session.clone())
            .collect();
        let owned = seen.progress.owns_issue();
        let selection = match owned {
            true => None,
            false => Some(self.reserve(bead.as_deref(), &sessions).await?),
        };
        let id = seen.start.id.clone();
        self.store
            .run(move |store| {
                let _selection = selection;
                let _control = store.lock_control(&id)?;
                let current = store.hold(&id)?;
                let control = control_of(current.as_ref());
                if control.apply(Command::Resume).is_err() {
                    return Err(refused(&id, step, "the operator took it over"));
                }
                let Some((driver, mut progress)) = store.stopped(&id)? else {
                    if !ends_pause || current.is_none() {
                        return Err(CourseError::Busy(id));
                    }
                    store.set_hold(&id, None)?;
                    return Ok(Woken {
                        voyage: store.status(&id)?,
                        needs_driver: false,
                    });
                };
                change(&mut progress).map_err(|reason| refused(&id, step, reason))?;
                if !owned {
                    let (fact, issue) = progress.subject()?;
                    store.check_owner(fact, &issue, Some(&id))?;
                }
                progress.resume();
                progress.updated_at = Utc::now();
                store.save(&progress)?;
                if ends_pause {
                    store.set_hold(&id, None)?;
                }
                drop(driver);
                Ok(Woken {
                    voyage: store.status(&id)?,
                    needs_driver: true,
                })
            })
            .await
    }
}

fn hold(kind: HoldKind, by: String, reason: Option<String>) -> Hold {
    Hold {
        kind,
        by,
        at: Utc::now(),
        reason,
    }
}

async fn reply(
    voyage: &Voyage,
    choice: Choice,
    text: Option<String>,
    by: String,
    actions: &mut impl Actions,
) -> Result<Reply> {
    let revision: Revision = actions
        .revision(voyage)
        .await
        .map_err(|why| refused(&voyage.start.id, "answer", why))?;
    Ok(Reply {
        choice,
        text,
        by,
        at: Utc::now(),
        revision,
    })
}
