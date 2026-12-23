//! The decision inbox: questions that need the judgment of the operator
//! (ARCHITECTURE 8.22).
//!
//! One question is one decision record: a bead of the type `decision` with
//! the label `bdm-decision`. It is never the bead of the work, so an answer
//! cannot close the work. The record blocks the beads that wait for the
//! answer with `blocks` dependencies, and `bd ready` shows the other work.
//!
//! The module works alone. A run reference and a session reference are
//! opaque strings, and both are optional. The module does not start or
//! control a session: it sends no keys and has no timer. Only the operator
//! answers a dialog of an agent, in the session.

mod backend;
mod error;
#[cfg(any(test, feature = "fake"))]
pub mod memory;
mod record;
mod service;
pub mod sessions;
#[cfg(test)]
mod tests;
mod text;

pub use backend::Backend;
pub use error::{DecisionError, ErrorClass};
pub use record::{
    Answer, Closure, ClosureKind, Counts, Data, DecisionOption, Deferral, Delivery,
    DeliveryOutcome, DeliveryState, HUMAN_LABEL, ISSUE_TYPE, Kind, LABEL, METADATA_KEY,
    RECENT_DAYS, Record, Resolution, StaleReason, State, VERSION, counts, describe, is_record,
    scope_of,
};
pub use service::{
    Answered, Asked, BLOCK_CHARS, BlockedBead, Choice, Decisions, Flag, Inspection, LINE_CHARS,
    MAX_BLOCKED, MAX_EVIDENCE, MAX_OPTIONS, Question, Receiver, Reply, TITLE_CHARS, flags,
};
pub use text::{clean_block, clean_line, escape_json, one_line, printable};
