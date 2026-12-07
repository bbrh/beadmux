use std::time::Duration;

/// An error from a tmux call.
#[derive(Debug, thiserror::Error)]
pub enum TmuxError {
    /// The tmux binary was not found.
    #[error("tmux is not installed or is not on the PATH")]
    NotInstalled,

    /// No tmux server runs on the socket, or the server has no session.
    /// A server without a session exits when its last client goes.
    #[error("no tmux server runs on the socket")]
    NoServer,

    /// The session does not exist.
    #[error("the tmux session {0} does not exist")]
    NoSession(String),

    /// A session with the same name exists already.
    #[error("the tmux session {0} exists already")]
    DuplicateSession(String),

    /// The caller gave a value that tmux cannot use safely.
    #[error("invalid tmux argument: {0}")]
    InvalidArgument(String),

    /// tmux did not finish in the time limit. The process was killed.
    #[error("tmux {args:?} did not finish in {timeout:?}")]
    Timeout {
        args: Vec<String>,
        timeout: Duration,
    },

    /// tmux exited with an error that has no specific variant.
    #[error("tmux {args:?} failed with status {status:?}: {stderr}")]
    Failed {
        args: Vec<String>,
        status: Option<i32>,
        stderr: String,
    },

    /// tmux gave output that this crate cannot parse.
    #[error("unexpected tmux output: {0}")]
    UnexpectedOutput(String),

    /// The tmux process could not run.
    #[error("cannot run tmux: {0}")]
    Io(#[from] std::io::Error),
}

impl TmuxError {
    /// Returns true when the session or the whole server does not exist.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NoServer | Self::NoSession(_))
    }
}

/// Maps the stderr text of a failed tmux call to a specific error.
pub(crate) fn classify(stderr: &str, session: Option<&str>) -> Option<TmuxError> {
    // tmux 3.3 prints "server exited unexpectedly" for a short time after
    // kill-server.
    if stderr.contains("no server running")
        || stderr.contains("server exited unexpectedly")
        || (stderr.contains("error connecting to")
            && (stderr.contains("No such file or directory")
                || stderr.contains("Connection refused")))
    {
        return Some(TmuxError::NoServer);
    }
    // tmux finds the current session before it reads the -t of a command.
    // A server without a session gives this error for each command with a
    // target, also for `list-panes -a`. The server is in this state after
    // its last session ends, until its last client goes.
    if stderr.contains("no current target") {
        return Some(match session {
            Some(name) => TmuxError::NoSession(name.to_owned()),
            None => TmuxError::NoServer,
        });
    }
    let session = || session.unwrap_or_default().to_owned();
    if stderr.contains("duplicate session") {
        return Some(TmuxError::DuplicateSession(session()));
    }
    if [
        "can't find session",
        "no such session",
        "can't find window",
        "can't find pane",
    ]
    .iter()
    .any(|text| stderr.contains(text))
    {
        return Some(TmuxError::NoSession(session()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_known_messages() {
        let no_server = [
            "no server running on /private/tmp/tmux-501/x",
            "error connecting to /private/tmp/tmux-501/x (No such file or directory)",
            "error connecting to /tmp/tmux-1000/x (Connection refused)",
            "server exited unexpectedly",
            "no current target",
        ];
        for text in no_server {
            assert!(
                matches!(classify(text, None), Some(TmuxError::NoServer)),
                "{text}"
            );
        }
        let missing = [
            "can't find session: bdm-x",
            "no such session: =bdm-x:",
            "can't find pane: =bdm-x",
            "no current target",
        ];
        for text in missing {
            match classify(text, Some("bdm-x")) {
                Some(TmuxError::NoSession(name)) => assert_eq!(name, "bdm-x"),
                other => panic!("{text}: {other:?}"),
            }
        }
        assert!(matches!(
            classify("duplicate session: bdm-x", Some("bdm-x")),
            Some(TmuxError::DuplicateSession(name)) if name == "bdm-x"
        ));
        assert!(classify("unknown command: bogus", None).is_none());
        assert!(classify("error connecting to /tmp/x (Permission denied)", None).is_none());
    }
}
