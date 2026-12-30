//! `bdm send <bead|session> --file <FILE>`: sends a follow-up prompt to an
//! idle agent session (ARCHITECTURE 8.8 and 8.20). The agent of a project
//! session uses it to answer a question of a helper session. The operator
//! can run it in a shell too. With `--wait`, the command then waits as
//! `bdm wait` does.
//!
//! The text comes only from a file or from stdin, never from an argument, so
//! no prompt text is in a shell command line.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use beadmux_core::agent::prompt::{SEND_LIMIT, check_send_prompt};
use beadmux_core::usage::Feature;

use super::agent::{PromptRule, Want, find_caller, read_prompt, resolve};
use super::wait::wait_and_print;
use crate::context::AppContext;
use crate::delegate::guard_send;
use crate::usage;

/// A follow-up prompt of `bdm send`.
const FOLLOW_UP: PromptRule = PromptRule {
    limit: SEND_LIMIT,
    check: check_send_prompt,
};

/// Reads the prompt of `bdm send` from `file`, or from stdin for `-`. `bdm`
/// calls it before it opens the runtime, so a text that `bdm` cannot use
/// gives an error before a tmux call.
pub async fn read_text(file: &Path) -> anyhow::Result<String> {
    read_prompt(file, FOLLOW_UP).await
}

/// `bdm send <bead|session>` with the text of `--file`. The target is a
/// session name, or a bead id with one live session, as for `bdm wait`.
///
/// [`find_caller`] gives the caller: a helper session as the
/// caller fails before the send ([`beadmux_core::runtime::Runtime::check_caller`]).
/// With `wait`, the command then waits as `bdm wait` with this time limit,
/// and prints its output.
pub async fn run(
    ctx: &AppContext,
    target: &str,
    text: &str,
    wait: Option<Duration>,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let caller = find_caller(runtime).await?;
    runtime.check_caller(caller.as_deref())?;
    let view = resolve(runtime, target, Want::Live)?;
    let name = &view.session.name;
    // A prompt of the coordinator for a worker of its delegated run counts
    // one attempt (8.21).
    guard_send(ctx, caller.as_deref(), name).await?;
    runtime.send_prompt(name, text).await?;
    ctx.usage.record(Feature::SessionSend);
    match wait {
        Some(timeout) => {
            // Ctrl-C can end the wait and this process.
            usage::save(&ctx.usage);
            let code = wait_and_print(runtime, name, timeout, json).await?;
            if code == ExitCode::SUCCESS {
                ctx.usage.record(Feature::SessionWait);
            }
            Ok(code)
        }
        None => {
            println!("Sent the prompt to the agent session {name}.");
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_text_is_not_empty_not_too_large_and_has_no_control_character() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prompt.md");
        let text = "Fix the second finding.\r\n\tThen run the tests; $(x) `y`\n";
        std::fs::write(&file, text).unwrap();
        assert_eq!(read_text(&file).await.unwrap(), text);
        std::fs::write(&file, "x".repeat(SEND_LIMIT)).unwrap();
        assert_eq!(read_text(&file).await.unwrap().len(), SEND_LIMIT);

        let cases: [(&[u8], &str); 4] = [
            (b" \n", "the prompt is empty"),
            (b"a\xff", "the prompt is not UTF-8 text"),
            (b"a\x1b[201~y", "the prompt has a control character"),
            (b"a\0b", "the prompt has a control character"),
        ];
        for (bytes, expected) in cases {
            std::fs::write(&file, bytes).unwrap();
            let err = format!("{:#}", read_text(&file).await.unwrap_err());
            let prefix = format!("cannot use the prompt file {}: ", file.display());
            assert!(err.starts_with(&format!("{prefix}{expected}")), "{err}");
        }
        std::fs::write(&file, "x".repeat(SEND_LIMIT + 1)).unwrap();
        let err = format!("{:#}", read_text(&file).await.unwrap_err());
        assert!(
            err.contains("the prompt has more than 1048576 bytes"),
            "{err}"
        );
    }
}
