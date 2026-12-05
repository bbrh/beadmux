//! `bdm agent-exec --plan <file>`: the tmux pane of a sandboxed bead agent
//! session runs this command (ARCHITECTURE 8.13).
//!
//! The command reads the plan file, keeps only the allowed environment
//! variables, and replaces itself with the agent through `exec`, without a
//! shell. On an error it writes the reason to stderr, so the pane shows it.

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::ExitCode;

use beadmux_core::agent::exec::ExecPlan;

/// The exit code when the agent program cannot start, as in a shell.
const CANNOT_EXEC: u8 = 127;

/// Runs the agent of the plan file `plan`. Returns only on an error.
pub fn run(plan: &Path) -> ExitCode {
    let plan = match ExecPlan::read(plan) {
        Ok(plan) => plan,
        Err(err) => {
            eprintln!("bdm agent-exec: {err}");
            return ExitCode::FAILURE;
        }
    };
    let Some((program, args)) = plan.argv.split_first() else {
        eprintln!("bdm agent-exec: the plan has no program");
        return ExitCode::FAILURE;
    };
    let env = plan.environment(std::env::vars_os());
    let err = std::process::Command::new(program)
        .args(args)
        .env_clear()
        .envs(env)
        .exec();
    eprintln!("bdm agent-exec: cannot start {program}: {err}");
    ExitCode::from(CANNOT_EXEC)
}
