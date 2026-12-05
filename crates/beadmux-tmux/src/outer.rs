//! The tmux server of the user, when `bdm` runs inside tmux.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

use crate::client::{Tmux, check, start_directory};
use crate::error::TmuxError;

/// The most characters of a window name.
const WINDOW_NAME_MAX: usize = 40;

/// The tmux server of the user. tmux finds it, and the current pane, from
/// the variables `TMUX` and `TMUX_PANE`. A [`Tmux`] client removes these
/// variables, so it never reaches this server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OuterTmux {
    binary: PathBuf,
    tmux: OsString,
    pane: Option<OsString>,
}

impl OuterTmux {
    /// The tmux server of the environment of this process. `None` when
    /// `TMUX` is not set or is empty: the process does not run inside tmux.
    pub fn from_env() -> Option<Self> {
        let value = |key: &str| std::env::var_os(key).filter(|value| !value.is_empty());
        Some(Self::new(value("TMUX")?, value("TMUX_PANE")))
    }

    /// The server of the `TMUX` value `tmux` (`<socket path>,<pid>,<session>`).
    /// `pane` is the `TMUX_PANE` value: the new windows go to the session
    /// of this pane. Without it, tmux selects the session.
    pub fn new(tmux: OsString, pane: Option<OsString>) -> Self {
        Self {
            binary: PathBuf::from("tmux"),
            tmux,
            pane,
        }
    }

    /// Opens a window that runs the default shell in `cwd`, and makes it
    /// the current window of its session. `name` is the window name. Each
    /// character that tmux can change becomes `_`.
    pub async fn new_window(&self, cwd: &Path, name: &str) -> Result<(), TmuxError> {
        let cwd = start_directory(cwd).await?;
        let args = vec![
            "new-window".to_owned(),
            "-c".to_owned(),
            cwd,
            "-n".to_owned(),
            window_name(name),
        ];
        let mut command = Command::new(&self.binary);
        command
            .args(&args)
            .env("TMUX", &self.tmux)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match &self.pane {
            Some(pane) => command.env("TMUX_PANE", pane),
            None => command.env_remove("TMUX_PANE"),
        };
        let timeout = Tmux::DEFAULT_TIMEOUT;
        let output = match tokio::time::timeout(timeout, command.output()).await {
            Err(_) => return Err(TmuxError::Timeout { args, timeout }),
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(TmuxError::NotInstalled);
            }
            Ok(Err(err)) => return Err(TmuxError::Io(err)),
            Ok(Ok(output)) => output,
        };
        check(&args, output, None).map(drop)
    }
}

/// A window name that tmux keeps unchanged: ASCII letters, digits, `-`, `_`
/// and `.`, at most [`WINDOW_NAME_MAX`] characters. tmux expands `#` in a
/// window name.
fn window_name(name: &str) -> String {
    let name: String = name
        .chars()
        .take(WINDOW_NAME_MAX)
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        "shell".to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_name_keeps_only_safe_characters() {
        assert_eq!(window_name("bdm-x_1"), "bdm-x_1");
        assert_eq!(window_name("my app#{pane_id};"), "my_app__pane_id__");
        assert_eq!(window_name("café.rs"), "caf_.rs");
        assert_eq!(window_name(""), "shell");
        assert_eq!(window_name(&"a".repeat(60)).len(), WINDOW_NAME_MAX);
    }
}
