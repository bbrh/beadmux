//! The requests of the start window (ARCHITECTURE 9.5) for a workflow, for one
//! step and for a coordinated run. The executor makes the plan first, and only
//! the yes of the operator to that plan starts work.

use beadmux_core::start::{Consent, Preview, Request as Work};

/// When the work starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    Now,
    /// The queue starts it when an agent slot is free (ARCHITECTURE 8.30).
    Queue,
}

/// What the operator chose in the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub work: Work,
    pub timing: Timing,
}

/// A request to the executor. `id` is the number of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Makes the plan. It starts nothing.
    Preview { id: u64, order: Box<Order> },
    /// Starts the plan `seen`, or adds it to the queue. A plan that is not the
    /// same now starts nothing.
    Start {
        id: u64,
        order: Box<Order>,
        seen: Box<Preview>,
        /// The yes of the operator to `seen`.
        consent: Box<Consent>,
    },
}

/// A message from the executor.
#[derive(Debug, Clone)]
pub enum Event {
    Previewed {
        id: u64,
        result: Result<Box<Preview>, String>,
    },
    /// The text for the operator, or why nothing started.
    Started {
        id: u64,
        result: Result<String, String>,
        /// The coordinated run that started.
        run: Option<String>,
    },
}
