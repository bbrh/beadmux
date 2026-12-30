//! `bdm pull-root`: an agent in a locked project session asks the operator
//! for `git pull --ff-only` in the project root (ARCHITECTURE 8.29). The
//! TUI shows the request and runs the command. This process never runs it.

use std::process::ExitCode;
use std::time::Duration;

use beadmux_core::root_pull::{RootPullAnswer, RootPullOutcome};

use super::agent::find_caller;
use crate::context::AppContext;

/// The exit status at the time limit, as for `bdm wait`.
const TIMED_OUT_CODE: u8 = 2;

pub async fn run(ctx: &AppContext, timeout: Duration) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let caller = find_caller(runtime).await?;
    // A helper session cannot ask: the operator talks to its owner.
    runtime.check_caller(caller.as_deref())?;
    eprintln!(
        "Waiting for the operator: F in the TUI of bdm shows the request. The time limit is {} \
         seconds.",
        timeout.as_secs()
    );
    let outcome = runtime.root_pull().ask(caller, timeout).await?;
    let answer = match outcome {
        RootPullOutcome::Answer(answer) => answer,
        RootPullOutcome::TimedOut => {
            eprintln!("bdm: the operator did not answer. Nothing ran, and the request is gone.");
            return Ok(ExitCode::from(TIMED_OUT_CODE));
        }
    };
    match answer {
        RootPullAnswer::Done(output) => {
            println!("The operator approved the request. git pull --ff-only is complete.");
            if !output.is_empty() {
                println!("{output}");
            }
            Ok(ExitCode::SUCCESS)
        }
        RootPullAnswer::Failed(error) => {
            anyhow::bail!("the operator approved the request, but the pull failed: {error}")
        }
        RootPullAnswer::Refused => {
            anyhow::bail!("the operator refused the request. Nothing ran. Do not ask again at once")
        }
    }
}
