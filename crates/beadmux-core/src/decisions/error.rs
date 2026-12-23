//! The errors of the decisions module.

use beadmux_beads::{BeadId, BeadsError};

use super::record::{ClosureKind, StaleReason, State};

/// An error of a [`super::Decisions`] operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecisionError {
    /// A `bd` command failed. An unknown id gives [`BeadsError::NotFound`].
    #[error(transparent)]
    Beads(#[from] BeadsError),
    /// The bead is not a decision record. `bdm` wrote nothing.
    #[error(
        "the bead {0} is not a decision record. bdm changes only decision records, so the bead did not change"
    )]
    NotARecord(BeadId),
    /// The input of the operation is not valid. `bdm` wrote nothing.
    #[error("{0}")]
    Invalid(String),
    /// The record has an answer. `bdm` wrote nothing.
    #[error("the decision {id} has an answer already{}", by_text(by))]
    AlreadyAnswered {
        /// The record.
        id: BeadId,
        /// The `bd` actor of the first answer. Empty: not known.
        by: String,
    },
    /// The record is closed without an answer. `bdm` wrote nothing.
    #[error("the decision {id} is closed ({outcome}) and accepts no answer")]
    Closed {
        /// The record.
        id: BeadId,
        /// Why the record is closed.
        outcome: ClosureKind,
    },
    /// The record has no answer yet.
    #[error("the decision {id} has no answer. Its state is {state}")]
    NotAnswered {
        /// The record.
        id: BeadId,
        /// The state of the record.
        state: State,
    },
    /// A receiver took the answer before. `bdm` wrote nothing.
    #[error("the answer of the decision {id} went to {to} already")]
    AlreadyDelivered {
        /// The record.
        id: BeadId,
        /// The receiver of the first delivery.
        to: String,
    },
    /// The answer is stale. No receiver gets it.
    #[error("the answer of the decision {id} is stale: {reason}")]
    Stale {
        /// The record.
        id: BeadId,
        /// Why the answer is stale.
        reason: StaleReason,
    },
    /// The caller is not the receiver that the record names. `bdm` wrote
    /// nothing.
    #[error("the answer of the decision {id} is for {expected}, not for {actual}")]
    WrongReceiver {
        /// The record.
        id: BeadId,
        /// The receiver that the record names.
        expected: String,
        /// The caller.
        actual: String,
    },
    /// A different actor changed the record each time that `bdm` tried to
    /// change it. `bdm` wrote nothing, so the caller can try again.
    #[error(
        "the decision {0} changed at the same time, and bdm wrote nothing. Run the command again"
    )]
    Conflict(BeadId),
}

fn by_text(by: &str) -> String {
    if by.is_empty() {
        String::new()
    } else {
        format!(" from {by}")
    }
}

/// The class of a [`DecisionError`]. The CLI gives each class an exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// The change was made before, and it is final: a second answer, a
    /// second delivery, or a record that is closed without an answer.
    Done,
    /// The answer is stale, or the caller is not the receiver.
    Stale,
    /// The record has no answer yet.
    NotAnswered,
    /// A different error.
    Failed,
}

impl DecisionError {
    /// The class of the error.
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::AlreadyAnswered { .. } | Self::AlreadyDelivered { .. } | Self::Closed { .. } => {
                ErrorClass::Done
            }
            Self::Stale { .. } | Self::WrongReceiver { .. } => ErrorClass::Stale,
            Self::NotAnswered { .. } => ErrorClass::NotAnswered,
            // A conflict is not final: nothing changed, and a new try can
            // work.
            Self::Beads(_) | Self::NotARecord(_) | Self::Invalid(_) | Self::Conflict(_) => {
                ErrorClass::Failed
            }
        }
    }
}
