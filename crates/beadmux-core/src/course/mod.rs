//! The course model: the actions, the navpoints, the courses and the project
//! library (ARCHITECTURE 8.39).
//!
//! The CLI, the TUI and the runner use the same types and the same checks.
//! The runner delegates actions to a guest adapter.
//!
//! - [`catalog`]: the fixed list of the actions.
//! - [`model`]: a course and its navpoints.
//! - [`check`]: the checks of a course and of a start.
//! - [`examples`]: the courses that `bdm` has.
//! - [`runner`]: the driver of a voyage and its record.
//! - [`control`]: the commands of the operator on a voyage.
//! - [`plan`]: the change of the remaining steps of a paused voyage.
//! - [`status`]: what a voyage tells the operator.
//! - [`intake`]: the actions Import from Linear and Read bead.
//! - [`question`]: the questions of a voyage.
//! - [`worker`]: the adapter of the navpoint Implement.
//! - [`verify`]: the adapter of Verify completeness and Run tests, and the
//!   evidence for one commit.
//! - [`publish`]: the permission of a voyage, and the adapter of the push and the
//!   pull request.
//! - [`ci`]: the adapter of Check CI, and the evidence of the CI.
//! - [`dispatch`]: the way from an action to its real adapter.
//! - [`store`]: the library and the snapshots of a project.

pub mod catalog;
pub mod check;
pub mod ci;
pub mod control;
pub mod dispatch;
pub mod examples;
pub mod intake;
pub mod model;
pub mod plan;
pub mod publish;
pub mod question;
pub mod runner;
pub mod status;
pub mod store;
pub mod verify;
pub mod worker;

pub use catalog::{Action, ActionKind, Effect, Executor, Fact, Role};
pub use check::{CheckedStart, Environment, FailureKind, Problem, StartInputs};
pub use model::{
    AgentChoice, CiOrder, Course, Exhausted, FailureRules, Navpoint, NavpointDef, Response, Route,
    Settings,
};
pub use store::{CourseStore, Library, RecentCourse, StartSnapshot, new_voyage_id};

use crate::delegate::DelegateError;

/// An error of the course library or of a start.
#[derive(Debug, thiserror::Error)]
pub enum CourseError {
    /// A record cannot be read or written, or the caller cannot do the change.
    #[error(transparent)]
    Record(#[from] DelegateError),
    /// The definition or the start is not valid. `bdm` wrote nothing.
    #[error("{what} is not valid: {}", join(problems))]
    Invalid {
        /// For example `the workflow "Local"`.
        what: String,
        /// All problems, in the order of the navpoints.
        problems: Vec<Problem>,
    },
    /// Another entry has the name. `bdm` wrote nothing.
    #[error("the name {0:?} is in use: choose another name")]
    NameTaken(String),
    /// The entry is not the one that the caller saw. `bdm` wrote nothing.
    #[error("{0:?} changed or is gone since you opened it: load it again")]
    Changed(String),
    /// The text is not the id of a voyage.
    #[error("invalid voyage id {0:?}")]
    InvalidVoyageId(String),
    /// For example, a newer `bdm` wrote the record.
    #[error("this bdm does not know the action {0}")]
    Unavailable(String),
    /// A simulation has no permission to publish.
    #[error("a simulation cannot publish")]
    Publication,
    /// The operator gave no permission for this voyage.
    #[error(
        "the workflow writes to a remote service, and the operator did not permit this run to \
         publish"
    )]
    NotPermitted,
    /// The permission does not fit the start.
    #[error("the permission to publish is not valid: {0}")]
    Permission(String),
    #[error("a voyage needs exactly one bead or Linear issue")]
    Issue,
    #[error("{issue} is in use by {owner}")]
    Owned { issue: String, owner: String },
    #[error("another process runs {0}")]
    Busy(String),
    /// The voyage does not accept the command now. `bdm` wrote nothing.
    #[error("cannot {step} {id}: {reason}")]
    Refused {
        id: String,
        step: &'static str,
        reason: String,
    },
    /// The new steps do more outside the machine than the old ones, and the
    /// operator did not permit it. `bdm` wrote nothing.
    #[error("the change needs your permission: {}", plan::scope_text(.0))]
    Scope(Vec<plan::ScopeChange>),
    /// The inbox did not do its part.
    #[error(transparent)]
    Decision(#[from] crate::decisions::DecisionError),
    #[error("invalid voyage record: {0}")]
    InvalidRecord(String),
    #[error("the guest cannot run this workflow: {0}")]
    Guest(#[from] crate::CoreError),
    /// The project has no snapshot with this id.
    #[error("no voyage {0} in this project")]
    UnknownVoyage(String),
    /// A queued run starts one time.
    #[error("the run {0} started already")]
    Started(String),
}

/// The result of a course operation.
pub type Result<T, E = CourseError> = std::result::Result<T, E>;

fn join(problems: &[Problem]) -> String {
    let texts: Vec<String> = problems.iter().map(ToString::to_string).collect();
    texts.join("; ")
}

#[cfg(test)]
mod tests;
