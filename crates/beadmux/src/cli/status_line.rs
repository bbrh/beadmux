//! `bdm status-line`: Claude Code runs it for the status line of a session
//! that `bdm` started (ARCHITECTURE 8.35).
//!
//! The command records the usage limits in its input, and then becomes the
//! status line command of the user, with the same input, environment, output
//! and exit code. An error of the record goes only to the log file. The
//! process does not change, so Claude Code can still stop the command.

use std::ffi::OsStr;
use std::io::{Read as _, Seek as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Command, ExitCode, Stdio};

use beadmux_core::Paths;
use beadmux_core::capacity::claude;

use super::hook::log_error;

/// An input of this size always fits into an empty pipe.
const PIPE_SIZE: usize = 16 << 10;

/// The exit code of a shell for a program that cannot start.
const CANNOT_EXEC: u8 = 126;

/// Records the limits and runs `command`, the command of the user.
pub fn run(command: Option<&OsStr>) -> ExitCode {
    let mut input = Vec::new();
    if let Err(err) = std::io::stdin().read_to_end(&mut input) {
        log(&format!("cannot read the input: {err}"));
    }
    let recorded = catch_unwind(AssertUnwindSafe(|| {
        let paths = Paths::from_env()?;
        claude::record(&paths, &input, chrono::Utc::now())
    }));
    match recorded {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => log(&err.to_string()),
        Err(_) => log("the record of the limits panicked"),
    }
    let Some(command) = command else {
        return ExitCode::SUCCESS;
    };
    let stdin = match again(&input) {
        Ok(stdin) => stdin,
        Err(err) => {
            log(&format!("cannot give the input to the command: {err}"));
            Stdio::null()
        }
    };
    // Claude Code also gives the command to a shell.
    let err = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(stdin)
        .exec();
    log(&format!("cannot run sh: {err}"));
    ExitCode::from(CANNOT_EXEC)
}

/// A standard input with the content `input`. No process is there to write it
/// after the `exec`, so a pipe must hold all of it.
fn again(input: &[u8]) -> std::io::Result<Stdio> {
    if input.len() <= PIPE_SIZE {
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(input)?;
        return Ok(reader.into());
    }
    let mut file = tempfile::tempfile()?;
    file.write_all(input)?;
    file.rewind()?;
    Ok(file.into())
}

fn log(message: &str) {
    log_error("status-line", message);
}
