//! Child processes without a terminal and with limits.

use std::io;
use std::pin::pin;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// The part of stderr that the caller gets. The remainder is read and dropped.
const MAX_STDERR: usize = 64 * 1024;

/// The time for the last output after the end of the child, when a process
/// outside the group keeps a pipe open.
const DRAIN: Duration = Duration::from_secs(1);

pub(crate) struct Captured {
    pub status: ExitStatus,
    pub stderr: Vec<u8>,
}

pub(crate) enum CaptureError {
    Start(io::Error),
    Io(io::Error),
    TooLarge,
}

/// Kills the process group of the child on drop, also when the future is
/// cancelled. tokio reaps the child.
struct Group {
    child: Child,
    id: Option<Pid>,
}

impl Group {
    fn kill(&self) {
        if let Some(id) = self.id {
            // The group is absent when all its processes ended.
            let _ = kill_process_group(id, Signal::KILL);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Runs `command` with no input and returns its output. The child is in its
/// own process group: a helper of it (for example a `ProxyCommand`) ends with
/// it, and it cannot read the terminal of the host.
///
/// `stdout` gets at most `max_stdout` bytes. It keeps the output until then
/// also after an error or a cancel.
pub(crate) async fn capture(
    mut command: Command,
    stdout: &mut Vec<u8>,
    max_stdout: usize,
) -> Result<Captured, CaptureError> {
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(CaptureError::Start)?;
    let id = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw);
    let mut group = Group { child, id };

    let mut stderr = Vec::new();
    let out = group.child.stdout.take();
    let err = group.child.stderr.take();
    let status = {
        let mut streams = pin!(async {
            tokio::try_join!(
                read_all(out, stdout, max_stdout),
                read_start(err, &mut stderr)
            )
        });
        tokio::select! {
            read = &mut streams => {
                read?;
                group.child.wait().await.map_err(CaptureError::Io)?
            }
            status = group.child.wait() => {
                group.kill();
                if let Ok(read) = tokio::time::timeout(DRAIN, streams).await {
                    read?;
                }
                status.map_err(CaptureError::Io)?
            }
        }
    };
    Ok(Captured { status, stderr })
}

async fn read_all(
    pipe: Option<impl AsyncRead + Unpin>,
    data: &mut Vec<u8>,
    max: usize,
) -> Result<(), CaptureError> {
    let Some(mut pipe) = pipe else { return Ok(()) };
    let mut buffer = [0; 8192];
    loop {
        let n = pipe.read(&mut buffer).await.map_err(CaptureError::Io)?;
        if n == 0 {
            return Ok(());
        }
        let keep = n.min(max.saturating_sub(data.len()));
        data.extend_from_slice(&buffer[..keep]);
        if keep < n {
            return Err(CaptureError::TooLarge);
        }
    }
}

async fn read_start(
    pipe: Option<impl AsyncRead + Unpin>,
    data: &mut Vec<u8>,
) -> Result<(), CaptureError> {
    let Some(mut pipe) = pipe else { return Ok(()) };
    let mut buffer = [0; 8192];
    loop {
        let n = pipe.read(&mut buffer).await.map_err(CaptureError::Io)?;
        if n == 0 {
            return Ok(());
        }
        let keep = n.min(MAX_STDERR - data.len());
        data.extend_from_slice(&buffer[..keep]);
    }
}
