//! The run engine (ARCHITECTURE 8.48): the one owner of the decisions that
//! each run needs. A run does its steps one time. An action alone is a run
//! with one step, so it uses the same functions.
//!
//! - [`bead`]: the states and the attempts of each bead of a coordinated run.
//! - [`control`]: pause, resume and handoff, and the test before each launch.
//! - [`attempt`]: the attempt limit, and what follows after an interruption.
//! - [`owner`]: the lock of the one process that drives a run.
//! - [`progress`]: the record of a run with its steps, and the transitions.
//! - [`rules`]: which commands of the operator that record accepts now.
//!
//! The engine starts nothing and writes no file. The driver
//! ([`Runner`](crate::course::runner::Runner)) runs the steps of a voyage
//! with it. The steps of a coordinated run
//! ([`Steps`](crate::delegate::Steps)) use the other parts on their own record.

pub mod attempt;
pub mod bead;
pub mod control;
pub mod owner;
pub mod progress;
pub mod rules;

pub use attempt::{Found, Observed, Recovery, Report, is_full, next_attempt};
pub use control::{Command, Control, Stop};
pub use progress::{Attempt, Entry, Next, Outcome, PROGRESS_VERSION, Progress, State};

#[cfg(test)]
mod tests;
