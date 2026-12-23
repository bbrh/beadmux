//! Errors of the beads integration.

use std::time::Duration;

use crate::model::{BeadId, BeadStatus};

/// An error from a [`crate::BeadsClient`].
///
/// The type is `Clone`, so one result can go to many callers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BeadsError {
    /// The `bd` program was not found.
    #[error("`{program}` was not found. Install beads (bd) and put it on the PATH")]
    NotInstalled {
        /// The program name or path that was tried.
        program: String,
    },
    /// `bd` found no workspace.
    #[error("no beads workspace found: {message}")]
    NoWorkspace {
        /// The message from `bd`.
        message: String,
    },
    /// `bd` knows no bead with this id.
    #[error("bead {0} not found")]
    NotFound(BeadId),
    /// `bd` did not finish in time. `bdm` stopped the process.
    #[error("`bd {command}` did not finish in {}s", timeout.as_secs_f32())]
    Timeout {
        /// The `bd` arguments, joined with spaces.
        command: String,
        /// The time limit.
        timeout: Duration,
    },
    /// `bd` failed with a database lock error, also after all retries.
    #[error("`bd {command}` failed because the database is locked: {message}")]
    Locked {
        /// The `bd` arguments, joined with spaces.
        command: String,
        /// The error message from `bd`.
        message: String,
    },
    /// `bd` exited with a code that is not zero.
    #[error("`bd {command}` failed{}: {message}", code.map(|c| format!(" with exit code {c}")).unwrap_or_default())]
    Failed {
        /// The `bd` arguments, joined with spaces.
        command: String,
        /// The exit code. `None` when a signal stopped the process.
        code: Option<i32>,
        /// A short message, from the JSON error or from stderr.
        message: String,
        /// The full stderr text.
        stderr: String,
    },
    /// The output of `bd` is not the expected JSON.
    #[error(
        "cannot read the output of `bd {command}`: {error}. The output starts with: {excerpt:?}"
    )]
    Parse {
        /// The `bd` arguments, joined with spaces.
        command: String,
        /// The parse error.
        error: String,
        /// The start of the output.
        excerpt: String,
    },
    /// `bd` could not start, or its output could not be read.
    #[error("cannot run `bd {command}`: {message}")]
    Io {
        /// The `bd` arguments, joined with spaces.
        command: String,
        /// The system error.
        message: String,
    },
    /// The client stopped and accepts no more requests.
    #[error("the beads client stopped")]
    Closed,
    /// [`crate::BeadsClient::set_status`] does not set this status. No `bd`
    /// process ran.
    #[error("bdm cannot set the status `{}` with `bd update`", .0.as_str())]
    StatusNotAllowed(BeadStatus),
    /// [`crate::BeadsClient::create`] refuses the fields of the new bead. No
    /// `bd` process ran.
    #[error("bdm cannot create the bead: {0}")]
    InvalidNewBead(String),
    /// [`crate::BeadsClient::edit`] refuses the changes. No `bd` process ran.
    #[error("bdm cannot change the bead: {0}")]
    InvalidEdit(String),
    /// `bd serve` refused a request of [`crate::HttpClient`].
    #[error("bd serve answered `{request}` with HTTP {status}: {message}")]
    Http {
        /// The method and the path, for example `POST /v0/beads/issues`.
        request: String,
        /// The HTTP status.
        status: u16,
        /// The error code of `bd serve`, for example `already_claimed`.
        code: String,
        /// The message of `bd serve`.
        message: String,
    },
    /// A write of more than one bead failed for some of the beads. The other
    /// beads of the write have the change.
    #[error("{} of {total} beads did not change: {}", failed.len(), failed_text(failed))]
    SomeFailed {
        /// The number of beads of the write.
        total: usize,
        /// Each bead that did not change, with the error text.
        failed: Vec<(BeadId, String)>,
    },
    /// The `bd serve` at this address cannot be the backend of `bdm`.
    #[error("bd serve at {addr}: {message}")]
    Server {
        /// The address of `bd serve`.
        addr: String,
        /// The problem.
        message: String,
    },
    /// The beads backend of this client does not have the operation. The
    /// client changed nothing.
    #[error("this beads backend cannot {0}")]
    Unsupported(String),
}

/// The failed beads of [`BeadsError::SomeFailed`] on one line.
fn failed_text(failed: &[(BeadId, String)]) -> String {
    let parts: Vec<String> = failed
        .iter()
        .map(|(id, error)| format!("{id}: {error}"))
        .collect();
    parts.join("; ")
}

impl BeadsError {
    /// Returns true when a later retry can succeed: a timeout or a lock error.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Timeout { .. } | Self::Locked { .. })
    }
}
