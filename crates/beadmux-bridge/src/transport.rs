//! The interface between the overview and the guests.
//!
//! The only operations are a status request, requests for the resources and
//! for the usage limits of a machine, the interactive `bdm` and an interactive shell. All of them run in
//! the guest, and all but the requests for a machine in the directory of the target.
//! An implementation never runs a project command on the host.

use std::time::Duration;

use async_trait::async_trait;

use crate::config::{GuestDirectory, Machine, Target};

/// The limits of one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusLimits {
    /// The maximum time of the full request.
    pub timeout: Duration,
    /// The maximum size of the output, in bytes.
    pub max_output: usize,
}

impl Default for StatusLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_output: 1024 * 1024,
        }
    }
}

/// The reason why a request has no reply.
///
/// A `reason` is a text of the bridge for the overview. It never contains raw
/// output of the guest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StatusError {
    /// The transport knows that the machine is stopped. The request did not
    /// start the machine.
    #[error("the machine is stopped")]
    Stopped,
    /// There is no connection to the guest, for example because of a missing
    /// tool, a rejected login or a network failure.
    #[error("cannot connect: {reason}")]
    Unavailable { reason: String },
    /// The connection was good, but the command in the guest failed. `code`
    /// is the exit code of `bdm`. It is `None` when `bdm` did not start, when
    /// a signal stopped it or when the code is not known.
    #[error("the command in the guest failed: {reason}")]
    CommandFailed { code: Option<i32>, reason: String },
    #[error("no reply in the time limit")]
    TimedOut,
    #[error("the reply is too large")]
    OutputTooLarge,
}

/// The reply to a status request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReply {
    /// The output of `bdm ls --json`.
    pub agents: Vec<u8>,
    /// The output of `bdm beads --json`, or the reason why it is absent. An
    /// older `bdm` has no such command: the exit code is then 2.
    pub beads: Result<Vec<u8>, StatusError>,
    /// The runs, or the reason why they are absent.
    pub runs: Result<RunsReply, StatusError>,
}

/// What the guest tells about its runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunsReply {
    /// The output of `bdm run summary --json`.
    Runs(Vec<u8>),
    /// The output of `bdm course summary --json` of an older `bdm`.
    Voyages(Vec<u8>),
    /// The `bdm` of the guest has none of the two commands.
    Unsupported,
}

/// The commands for the runs that a status request can use. The caller keeps
/// what an older guest does not know, so that no check asks for it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsFrom {
    /// `bdm run summary`. Only when the guest does not know it,
    /// `bdm course summary`.
    Any,
    /// Only `bdm course summary`.
    Voyages,
    Nothing,
}

/// The source of the usage limits in the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitsFrom {
    /// The values that `bdm` stored. No provider gets a question.
    Store,
    /// `bdm` in the guest first asks Codex, which can take 20 seconds.
    Providers,
}

/// An interactive program in the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestProgram {
    Bdm,
    /// The login shell of the user in the guest.
    Shell,
}

/// The reason why an interactive program did not run to its normal end. The
/// rule for `reason` is the same as in [`StatusError`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// The connection did not start, or it stopped before the program.
    #[error("cannot connect: {reason}")]
    Unavailable { reason: String },
    /// The program did not start in the directory of the target, or `bdm`
    /// failed. The rule for `code` is the same as in [`StatusError`].
    #[error("the command in the guest failed: {reason}")]
    CommandFailed { code: Option<i32>, reason: String },
}

/// A connection to the guests.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Runs `bdm ls --json`, `bdm beads --json` and the command of `runs` in
    /// the directory of `target`, in one connection. After a good first
    /// command, each failure is only in [`StatusReply::beads`] and
    /// [`StatusReply::runs`], also a time limit.
    ///
    /// The request has no terminal and no input, and it asks no question. It
    /// obeys `limits`. To cancel it, drop the future: then no child process
    /// stays on the host.
    async fn status(
        &self,
        target: &Target,
        runs: RunsFrom,
        limits: StatusLimits,
    ) -> Result<StatusReply, StatusError>;

    /// Returns the output of `bdm resources --json` for each of
    /// `directories`, one after the other. An absent directory is no failure:
    /// its sample has no disk. The rules are those of [`Transport::status`].
    async fn resources(
        &self,
        machine: &Machine,
        directories: &[GuestDirectory],
        limits: StatusLimits,
    ) -> Result<Vec<u8>, StatusError>;

    /// Returns the output of `bdm capacity --json`, with the agents that work
    /// from the first of `directories` that exists. The rules are those of
    /// [`Transport::status`].
    async fn capacity(
        &self,
        machine: &Machine,
        directories: &[GuestDirectory],
        from: LimitsFrom,
        limits: StatusLimits,
    ) -> Result<Vec<u8>, StatusError>;

    /// Runs `program` in the directory of `target`. The program owns the
    /// terminal of the host until the future is ready.
    ///
    /// The caller restores the terminal before the call and does not read
    /// input during the call. After the first call, SIGINT and SIGQUIT do not
    /// end the process of the host, because Ctrl-C is for the program.
    ///
    /// The end of a shell is `Ok` for each exit code, because the code is that
    /// of the last command of the operator.
    async fn open(&self, target: &Target, program: GuestProgram) -> Result<(), OpenError>;
}
