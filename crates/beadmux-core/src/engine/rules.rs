//! Which commands of the operator a run with steps accepts now, and why not.
//! The command itself and the list of the possible actions
//! ([`crate::runs::control`]) ask these functions, so they always agree. They
//! tell nothing about the caller: each command also checks who sends it.

use super::{Attempt, Command, Control, Outcome, Progress, State};
use crate::course::question::{Place, Question};

/// The [`Progress::mark`] of a run without an attempt.
const NO_ATTEMPT: &str = "none";

impl Progress {
    /// The identity of the last attempt. A command with the mark of an older
    /// attempt changes nothing.
    pub fn mark(&self) -> String {
        let last = self.attempts.last();
        last.map_or_else(|| NO_ATTEMPT.to_owned(), |a| a.operation.to_string())
    }

    /// Refuses a command that the operator gave for another attempt.
    /// `None`: the command does not name an attempt.
    pub fn check_mark(&self, seen: Option<&str>) -> Result<(), String> {
        match seen {
            Some(seen) if seen != self.mark() => {
                Err("the command is for another attempt. Look at the run again".to_owned())
            }
            _ => Ok(()),
        }
    }

    /// The question that the operator answers on the run itself. A question
    /// in the decision inbox has its answer there.
    pub fn own_question(&self) -> Option<&Question> {
        let question = self.question.as_ref()?;
        let is_here = !matches!(question.place, Place::Inbox(_));
        (self.state == State::Decision && is_here && question.answer.is_none()).then_some(question)
    }

    /// The attempt that a retry can run again.
    pub fn failed(&self) -> Option<&Attempt> {
        let last = self.attempts.last()?;
        let is_failure = matches!(
            last.outcome,
            Some(Outcome::Failed(..) | Outcome::Rejected(_) | Outcome::Held(_))
        );
        (is_failure && self.outstanding.is_none()).then_some(last)
    }

    /// A pause prevents each new launch. The action that runs continues.
    pub fn check_pause(&self, control: Control) -> Result<(), String> {
        let can_launch = self.is_active() || self.state == State::Decision;
        match control.apply(Command::Pause) {
            Ok(_) if can_launch => Ok(()),
            _ => Err(self.is_in_state()),
        }
    }

    /// The operator takes the remaining work. This ends the automation and
    /// stops no agent.
    pub fn check_take_over(&self) -> Result<(), String> {
        match self.state.is_final() {
            true => Err(self.is_in_state()),
            false => Ok(()),
        }
    }

    /// A resume ends a pause, takes an answer or reconciles an operation
    /// without a certain result. It never answers a question.
    pub fn check_resume(&self, control: Control) -> Result<(), String> {
        let question = self.question.as_ref();
        if question.is_some_and(|q| q.place == Place::Voyage && q.answer.is_none()) {
            return Err("answer its open question first".to_owned());
        }
        match self.state {
            _ if control == Control::HandedOff => Err("the operator took it over".to_owned()),
            State::Paused | State::Interrupted => Ok(()),
            State::Decision if self.question.is_some() => Ok(()),
            // The pause did not stop the driver yet.
            _ if self.is_active() && control == Control::Paused => Ok(()),
            _ => Err(self.is_in_state()),
        }
    }

    /// A retry runs the action of `navpoint` again, when it is the one that
    /// failed last. An operation without a certain result is not a failure:
    /// a resume reconciles it.
    pub fn check_retry(&self, navpoint: &str) -> Result<(), String> {
        if self.failed().is_none_or(|last| last.navpoint != navpoint) {
            return Err(format!("{navpoint} is not the action that failed last"));
        }
        match self.state {
            State::Failed | State::Decision | State::Interrupted => Ok(()),
            _ => Err(self.is_in_state()),
        }
    }

    fn is_in_state(&self) -> String {
        format!("its state is {}", self.state)
    }
}
