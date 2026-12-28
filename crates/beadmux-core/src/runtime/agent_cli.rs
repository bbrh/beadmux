//! Runs a command of an agent CLI that writes data and ends, for example
//! the session list or the model list. The callers run it without the state
//! lock, because such a command can take a second or more.

use std::io;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

/// Runs `<command> <args>` in `dir` and returns its output. The command gets
/// `stdin` as its input, then the end of the input. After `limit`, the
/// command stops and the error has the kind [`io::ErrorKind::TimedOut`].
pub(super) async fn agent_output(
    command: &str,
    args: &[String],
    dir: &Path,
    stdin: Option<&str>,
    limit: Duration,
) -> io::Result<Output> {
    let mut child = Command::new(command);
    child.args(args).current_dir(dir);
    output_of(child, stdin, limit).await
}

/// [`agent_output`] for a command that the caller prepared.
pub(crate) async fn output_of(
    mut child: Command,
    stdin: Option<&str>,
    limit: Duration,
) -> io::Result<Output> {
    child
        .stdin(match stdin {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let run = async {
        let mut child = child.spawn()?;
        if let (Some(text), Some(mut input)) = (stdin, child.stdin.take()) {
            // A command that ends without a read of its input is not an
            // error here: its exit status and its output tell the result.
            let _ = input.write_all(text.as_bytes()).await;
        }
        child.wait_with_output().await
    };
    tokio::time::timeout(limit, run).await.unwrap_or_else(|_| {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("no result in {}s", limit.as_secs()),
        ))
    })
}
