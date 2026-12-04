//! The error type of `bdd-core`.

use std::path::PathBuf;

/// An error from `bdd-core`.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A file operation failed.
    #[error("cannot {op} {}: {source}", path.display())]
    Io {
        /// The operation, for example "read" or "rename".
        op: &'static str,
        /// The file or directory.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// A TOML file has a syntax error or a value of the wrong type.
    #[error("invalid TOML in {}: {message}", path.display())]
    Toml {
        /// The file.
        path: PathBuf,
        /// The parser message.
        message: String,
    },
    /// A JSON file has a syntax error or a value of the wrong type.
    #[error("invalid JSON in {}: {source}", path.display())]
    Json {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: serde_json::Error,
    },
    /// The home directory is not known, so the default directories are not known.
    #[error("cannot find the home directory: set BDD_CONFIG_DIR and BDD_DATA_DIR")]
    NoHomeDir,
    /// An agent definition is not valid.
    #[error("invalid agent definition {id:?}: {reason}")]
    InvalidAgentDef {
        /// The agent id, or the file name when the id is not known.
        id: String,
        /// What is wrong.
        reason: String,
    },
    /// No agent definition has this id.
    #[error("unknown agent {0:?}")]
    UnknownAgent(String),
    /// A session name has characters that are not permitted.
    #[error("invalid session name {0:?}")]
    InvalidSessionName(String),
    /// A path is not valid UTF-8, so it cannot go into an argument or into JSON.
    #[error("path is not valid UTF-8: {}", .0.display())]
    NonUtf8Path(PathBuf),
    /// The session store has a version that this program does not know.
    #[error("{} has version {found}, but this bdd knows only version {supported}", path.display())]
    UnsupportedStoreVersion {
        /// The store file.
        path: PathBuf,
        /// The version in the file.
        found: u32,
        /// The version that this program writes.
        supported: u32,
    },
    /// A tmux call failed.
    #[error(transparent)]
    Tmux(#[from] bdd_tmux::TmuxError),
    /// The operation needs an exited session, but the session runs.
    #[error("bead {bead_id} has a running agent session ({name})")]
    SessionLive {
        /// The session name.
        name: String,
        /// The bead id of the session.
        bead_id: String,
    },
    /// No agent session of this workspace has this name.
    #[error("no agent session {0}")]
    UnknownSession(String),
    /// The operation needs a running session, but the session exited.
    #[error("the agent session {0} does not run")]
    SessionNotLive(String),
    /// The record has no agent session id, so a resume is not possible.
    #[error("the agent session {0} has no agent session id, so it cannot resume")]
    NoAgentSessionId(String),
}

/// A result with [`CoreError`] as the default error.
pub type Result<T, E = CoreError> = std::result::Result<T, E>;

/// Returns a function that converts an I/O error into [`CoreError::Io`].
pub(crate) fn io_err(
    op: &'static str,
    path: impl Into<PathBuf>,
) -> impl FnOnce(std::io::Error) -> CoreError {
    let path = path.into();
    move |source| CoreError::Io { op, path, source }
}
