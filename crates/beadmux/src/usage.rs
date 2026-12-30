//! The recorder of the feature counts for a `bdm` process of the operator
//! (ARCHITECTURE 8.34).

use std::io::{IsTerminal as _, stderr, stdin, stdout};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use beadmux_core::config::UsageConfig;
use beadmux_core::usage::Recorder;
use beadmux_core::{Config, ConfigOverrides, Paths};

use crate::cli::session_caller;

/// The longest time that a command waits for its save. A save needs some
/// milliseconds, but a file system can hang.
const SAVE_WAIT: Duration = Duration::from_millis(500);

/// The recorder of this process. `caller` is the agent session that runs it
/// ([`crate::cli::session_caller`]). When the operator does not run the
/// process at a terminal, the recorder never counts and never touches a file.
pub fn recorder(paths: &Paths, config: &UsageConfig, caller: Option<&str>) -> Recorder {
    if config.enabled && is_operator(caller, on_terminal()) {
        Recorder::new(paths, config)
    } else {
        Recorder::default()
    }
}

/// As [`recorder`], for a command that has no configuration yet. It reads the
/// configuration only for the operator. The command itself reports an error of
/// the configuration.
pub fn command_recorder() -> Recorder {
    let caller = session_caller();
    if !is_operator(caller.as_deref(), on_terminal()) {
        return Recorder::default();
    }
    let Ok(paths) = Paths::from_env() else {
        return Recorder::default();
    };
    // Only the global file can set `[usage]`.
    match Config::load(&paths, None, &ConfigOverrides::default()) {
        Ok((config, _)) => recorder(&paths, &config.usage, caller.as_deref()),
        Err(_) => Recorder::default(),
    }
}

/// If the operator runs this process: no agent session is the caller, and the
/// process is at a terminal. A script, a hook, a pipe and a status probe have
/// at least one stream that is not a terminal. In doubt, the answer is no: a
/// missing use is better than the use of a program.
fn is_operator(caller: Option<&str>, on_terminal: bool) -> bool {
    caller.is_none() && on_terminal
}

/// If stdin, stdout and stderr are all terminals.
fn on_terminal() -> bool {
    stdin().is_terminal() && stdout().is_terminal() && stderr().is_terminal()
}

/// Saves the counts of a command. It waits at most [`SAVE_WAIT`]. A problem
/// goes only to the log.
pub fn save(recorder: &Recorder) {
    let recorder = recorder.clone();
    let (done, saved) = mpsc::channel();
    let started = thread::Builder::new().spawn(move || {
        recorder.flush();
        let _ = done.send(());
    });
    if let Err(error) = started {
        tracing::warn!(%error, "bdm cannot start the save of the usage counts");
    } else if saved.recv_timeout(SAVE_WAIT).is_err() {
        tracing::warn!("the save of the usage counts takes too long");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_process_without_an_agent_at_a_terminal_is_of_the_operator() {
        assert!(is_operator(None, true));
        assert!(!is_operator(None, false), "a script, a pipe or a probe");
        assert!(!is_operator(Some("bdm-x-1"), true));
        assert!(!is_operator(Some("bdm-x-1"), false));
    }
}
