//! `bdm hook`: the agent runs it for each hook event (ARCHITECTURE 8.5).
//!
//! The command reads the hook input from stdin and writes one hook record.
//! It exits with code 0 in all cases, because a hook must never stop the
//! agent. It writes an error to the log file. Only a hook of a locked project
//! session writes to stdout ([`hook_answer`]).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;

use beadmux_core::{HookArgs, Paths, hook_answer, run_hook};

/// The largest hook input that the command reads.
const MAX_INPUT: u64 = 1 << 20;

/// Runs the hook with the arguments after `hook`.
pub fn run(args: &[OsString]) -> ExitCode {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let args = HookArgs::parse(args.iter().map(|arg| arg.to_string_lossy()));
        let mut input = Vec::new();
        if let Err(err) = std::io::stdin().take(MAX_INPUT).read_to_end(&mut input) {
            log(&format!("cannot read the hook input: {err}"));
        }
        if let Err(err) = run_hook(&args, &input, &|key: &str| std::env::var_os(key)) {
            log(&err.to_string());
        }
        if let Some(answer) = hook_answer(&args, &input)
            && let Err(err) = writeln!(std::io::stdout(), "{answer}")
        {
            log(&format!("cannot write the hook answer: {err}"));
        }
    }));
    if result.is_err() {
        log("the hook panicked");
    }
    ExitCode::SUCCESS
}

fn log(message: &str) {
    log_error("hook", message);
}

/// Appends one line of `bdm <command>` to the log file. Errors are ignored.
pub(super) fn log_error(command: &str, message: &str) {
    let Ok(paths) = Paths::from_env() else {
        return;
    };
    if std::fs::create_dir_all(paths.logs_dir()).is_err() {
        return;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.log_file());
    if let Ok(mut file) = file {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let _ = writeln!(file, "{now}  WARN bdm {command}: {message}");
    }
}
