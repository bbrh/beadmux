//! `bdm heavy -- <command>`: runs one heavy command in the slot of the
//! machine (ARCHITECTURE 8.31).
//!
//! The command gets its own process group. A signal to `bdm heavy` goes to
//! this group, and the rest of the group stops at the end of the command, so
//! a process in the background does not keep the slot. When SIGKILL ends
//! `bdm heavy`, the command continues and keeps the slot, because it still
//! uses the memory.

use std::ffi::OsString;
use std::io::{ErrorKind, IsTerminal as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::Path;
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::time::Duration;

use anyhow::Context as _;
use beadmux_core::Paths;
use beadmux_core::heavy::{self, HELD_EXIT_CODE, Slot, Step, Waiter};
use beadmux_core::memory::free_memory;
use beadmux_core::usage::{Feature, Recorder};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use tokio::signal::unix::{Signal as SignalStream, SignalKind, signal};

/// The time between two looks at the command.
const POLL: Duration = Duration::from_millis(20);
/// The exit codes of a shell for a program that cannot start.
const NOT_FOUND: u8 = 127;
const CANNOT_EXEC: u8 = 126;

/// Runs `command` in the directory `dir`, else in the current directory.
pub fn run(command: &[OsString], dir: Option<&Path>, usage: &Recorder) -> ExitCode {
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start tokio")
        .and_then(|runtime| runtime.block_on(run_in_slot(command, dir, usage)));
    result.unwrap_or_else(|error| {
        eprintln!("bdm heavy: the command did not run: {error:#}");
        ExitCode::FAILURE
    })
}

async fn run_in_slot(
    command: &[OsString],
    dir: Option<&Path>,
    usage: &Recorder,
) -> anyhow::Result<ExitCode> {
    let mut signals = Signals::new()?;
    // The outer `bdm heavy` or `bdm run-checks` has the slot for this command.
    let mut slot = if heavy::in_slot() {
        None
    } else {
        match wait_for_slot(&mut signals).await? {
            Ok(slot) => Some(slot),
            Err(code) => return Ok(code),
        }
    };
    let (program, args) = command.split_first().context("the command is empty")?;
    let mut child = Command::new(program);
    child.args(args).process_group(0);
    if let Some(dir) = dir {
        child.current_dir(dir);
    }
    // The kernel stops a background process group that reads the terminal.
    if std::io::stdin().is_terminal() {
        child.stdin(Stdio::null());
    }
    let started = match &mut slot {
        Some(slot) => slot.spawn(&mut child),
        None => child.spawn(),
    };
    match started {
        Ok(child) => {
            usage.record(Feature::MachineHeavy);
            Ok(exit_code(wait(child, &mut signals).await?))
        }
        Err(error) => {
            eprintln!(
                "bdm heavy: cannot start {}: {error}",
                program.to_string_lossy()
            );
            let missing = error.kind() == ErrorKind::NotFound;
            Ok(ExitCode::from(if missing {
                NOT_FOUND
            } else {
                CANNOT_EXEC
            }))
        }
    }
}

/// Waits for the slot and for free memory. `Err` gives the exit code when the
/// command must not run.
async fn wait_for_slot(signals: &mut Signals) -> anyhow::Result<Result<Slot, ExitCode>> {
    let paths = Paths::from_env()?;
    let limits = heavy::limits(&paths)?;
    let longest = Duration::from_secs(limits.max_wait_secs.into());
    let mut waiter = Waiter::new(&paths, limits, longest, free_memory);
    loop {
        match waiter.step()? {
            Step::Ready(slot) => return Ok(Ok(slot)),
            Step::GiveUp(held) => {
                eprintln!(
                    "bdm heavy: the command did not run: {held}. The wait was {} seconds. Try \
                     again later.",
                    longest.as_secs()
                );
                return Ok(Err(ExitCode::from(HELD_EXIT_CODE)));
            }
            Step::Wait { news, pause } => {
                if let Some(held) = news {
                    let longest = longest.as_secs();
                    eprintln!("bdm heavy: waits, at most {longest} seconds: {held}");
                }
                tokio::select! {
                    () = tokio::time::sleep(pause) => {}
                    signal = signals.next() => {
                        return Ok(Err(signal_code(signal.as_raw())));
                    }
                }
            }
        }
    }
}

/// The signals that stop a command.
struct Signals {
    interrupt: SignalStream,
    terminate: SignalStream,
    hangup: SignalStream,
}

impl Signals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    async fn next(&mut self) -> Signal {
        tokio::select! {
            _ = self.interrupt.recv() => Signal::INT,
            _ = self.terminate.recv() => Signal::TERM,
            _ = self.hangup.recv() => Signal::HUP,
        }
    }
}

/// Waits for the end of `child`, sends each signal to its process group, and
/// then stops the rest of the group.
async fn wait(mut child: Child, signals: &mut Signals) -> anyhow::Result<ExitStatus> {
    let pid = i32::try_from(child.id())
        .ok()
        .and_then(Pid::from_raw)
        .context("the process has no id")?;
    // `NOWAIT` keeps the process id, so the group below is the right one.
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
    loop {
        match waitid(WaitId::Pid(pid), options) {
            Ok(Some(_)) => break,
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error).context("cannot wait for the command"),
        }
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            signal = signals.next() => {
                // The group can be empty already.
                let _ = kill_process_group(pid, signal);
            }
        }
    }
    let _ = kill_process_group(pid, Signal::KILL);
    Ok(child.wait()?)
}

fn exit_code(status: ExitStatus) -> ExitCode {
    match (status.code(), status.signal()) {
        (Some(code), _) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        (None, Some(signal)) => signal_code(signal),
        (None, None) => ExitCode::FAILURE,
    }
}

/// The exit code of a shell for a command that a signal ended.
fn signal_code(signal: i32) -> ExitCode {
    ExitCode::from(u8::try_from(128 + signal).unwrap_or(1))
}
