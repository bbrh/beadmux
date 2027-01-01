//! The transports over the tools of the host: `orb` of OrbStack and `ssh` of
//! OpenSSH.
//!
//! Sources for the syntax of `orb`: <https://docs.orbstack.dev/machines/commands>,
//! <https://docs.orbstack.dev/machines/> (`ORBENV`),
//! <https://docs.orbstack.dev/release-notes> (`orb list --format json`) and
//! `scripts/machine/bdm-machine` (`orb run -m`). The exit codes of
//! `orb status` and the fields of the JSON come from other projects. The
//! comments of bead bdd-5xy.2 give them.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::Deserialize;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};

use crate::config::{GuestDirectory, Machine, Target, TransportKind};
use crate::guest::{self, BDM_CODE_MAX, End, Failure, Operation, SEPARATOR, UNKNOWN_COMMAND};
use crate::process::{CaptureError, Captured, capture};
use crate::transport::{
    GuestProgram, LimitsFrom, OpenError, RunsFrom, RunsReply, StatusError, StatusLimits,
    StatusReply, Transport,
};

/// The variables that a connection tool gets, and each `LC_*`. The tools can
/// send variables to the guest (`ORBENV`, `SendEnv`), so all other variables
/// of the host stay here.
const HOST_VARIABLES: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TERM",
    "COLORTERM",
    "LANG",
];

/// The options of each ssh call. They replace values of the user
/// configuration that forward something, that run a different command or that
/// leave a process on the host. `ControlMaster=no` still uses an existing
/// connection. Host verification stays as the user configured it. These
/// options need OpenSSH 8.7.
const SSH_OPTIONS: &[&str] = &[
    "-a",
    "-x",
    "-oClearAllForwardings=yes",
    "-oTunnel=no",
    "-oGSSAPIDelegateCredentials=no",
    "-oPermitLocalCommand=no",
    "-oRemoteCommand=none",
    "-oSessionType=default",
    "-oForkAfterAuthentication=no",
    "-oStdinNull=no",
    "-oControlMaster=no",
];

/// The connection to the guests through the programs `orb` and `ssh`.
#[derive(Debug, Clone)]
pub struct HostTools {
    orb: PathBuf,
    ssh: PathBuf,
}

impl Default for HostTools {
    /// Finds the programs on `PATH`.
    fn default() -> Self {
        Self::new("orb", "ssh")
    }
}

impl HostTools {
    /// Uses the given programs.
    pub fn new(orb: impl Into<PathBuf>, ssh: impl Into<PathBuf>) -> Self {
        Self {
            orb: orb.into(),
            ssh: ssh.into(),
        }
    }

    fn program(&self, kind: TransportKind) -> &Path {
        match kind {
            TransportKind::Orb => &self.orb,
            TransportKind::Ssh => &self.ssh,
        }
    }

    fn orb(&self, args: &[&str]) -> Command {
        let mut command = host_command(&self.orb);
        command.args(args);
        command
    }

    /// The call that runs `operation` in the guest. `mode` has the options of
    /// ssh for this call.
    fn guest_call(
        &self,
        machine: &Machine,
        operation: Operation,
        directories: &[GuestDirectory],
        mode: &[String],
    ) -> Command {
        let guest = guest::command(operation, directories);
        let name = machine.name.as_str();
        match machine.transport {
            TransportKind::Orb => {
                let mut command = self.orb(&["run", "-m", name]);
                command.args(guest);
                command
            }
            TransportKind::Ssh => {
                let mut command = host_command(&self.ssh);
                if let Some(agent) = std::env::var_os("SSH_AUTH_SOCK") {
                    // For the login only: `-a` stops the forwarding.
                    command.env("SSH_AUTH_SOCK", agent);
                }
                command
                    .args(SSH_OPTIONS)
                    .args(mode)
                    .arg(name)
                    .arg(guest::shell_line(&guest));
                command
            }
        }
    }

    /// Fails when the machine does not run. `orb run` starts a stopped
    /// machine, and `orb list` can start OrbStack, so `orb status` is first.
    async fn orb_running(&self, machine: &Machine) -> Result<(), StatusError> {
        let (reply, stdout) = self.query(self.orb(&["status"])).await?;
        let word = String::from_utf8_lossy(&stdout);
        match reply.status.code() {
            Some(0) => {}
            Some(1) if word.trim().eq_ignore_ascii_case("stopped") => {
                return Err(StatusError::Stopped);
            }
            _ => return Err(unavailable("OrbStack is not ready; see `orb status`")),
        }

        let (reply, stdout) = self.query(self.orb(&["list", "--format", "json"])).await?;
        if !reply.status.success() {
            return Err(unavailable("`orb list` failed"));
        }
        let machines: Vec<OrbMachine> = serde_json::from_slice(&stdout)
            .map_err(|_| unavailable("the reply of `orb list --format json` has a new format"))?;
        let found = machines
            .iter()
            .find(|found| found.name == machine.name.as_str())
            .ok_or_else(|| {
                unavailable(format!(
                    "OrbStack has no machine {}; see `orb list`",
                    machine.name
                ))
            })?;
        match found.state.as_str() {
            "running" => Ok(()),
            "stopped" => Err(StatusError::Stopped),
            _ => Err(unavailable(
                "the machine is not running and not stopped; see `orb list`",
            )),
        }
    }

    async fn query(&self, command: Command) -> Result<(Captured, Vec<u8>), StatusError> {
        let mut stdout = Vec::new();
        let reply = capture(command, &mut stdout, StatusLimits::default().max_output)
            .await
            .map_err(|err| self.capture_error(err, TransportKind::Orb))?;
        Ok((reply, stdout))
    }

    /// Runs `operation` without a terminal and in the limits. `stdout` gets
    /// the output, also that before a failure.
    async fn request(
        &self,
        machine: &Machine,
        operation: Operation,
        directories: &[GuestDirectory],
        limits: StatusLimits,
        stdout: &mut Vec<u8>,
    ) -> Result<(), StatusError> {
        let request = self.unlimited(machine, operation, directories, limits, stdout);
        tokio::time::timeout(limits.timeout, request)
            .await
            .unwrap_or(Err(StatusError::TimedOut))
    }

    async fn unlimited(
        &self,
        machine: &Machine,
        operation: Operation,
        directories: &[GuestDirectory],
        limits: StatusLimits,
        stdout: &mut Vec<u8>,
    ) -> Result<(), StatusError> {
        let mode = match machine.transport {
            TransportKind::Orb => {
                self.orb_running(machine).await?;
                Vec::new()
            }
            // Half of the time, so that ssh can report the failure itself.
            TransportKind::Ssh => vec![
                "-T".to_owned(),
                "-oBatchMode=yes".to_owned(),
                format!("-oConnectTimeout={}", (limits.timeout.as_secs() / 2).max(1)),
                "-oLogLevel=ERROR".to_owned(),
            ],
        };
        let mut command = self.guest_call(machine, operation, directories, &mode);
        // `BatchMode` does not apply to the ssh of a `ProxyJump`.
        command
            .env("SSH_ASKPASS", "/usr/bin/false")
            .env("SSH_ASKPASS_REQUIRE", "force");
        let reply = capture(command, stdout, limits.max_output)
            .await
            .map_err(|err| self.capture_error(err, machine.transport))?;
        match End::of(reply.status) {
            End::Done => Ok(()),
            End::NotReached => Err(unavailable(match machine.transport {
                TransportKind::Orb => orb_failure(reply.status.code()),
                TransportKind::Ssh => ssh_failure(machine, reply.status.code(), &reply.stderr),
            })),
            End::Failed(failure) => {
                let (code, reason) = guest_failure(failure, machine, directories, operation);
                Err(StatusError::CommandFailed { code, reason })
            }
        }
    }

    fn capture_error(&self, err: CaptureError, kind: TransportKind) -> StatusError {
        match err {
            CaptureError::Start(err) => unavailable(self.start_failure(kind, &err)),
            CaptureError::Io(err) => unavailable(format!("cannot read from {kind}: {err}")),
            CaptureError::TooLarge => StatusError::OutputTooLarge,
        }
    }

    fn start_failure(&self, kind: TransportKind, err: &io::Error) -> String {
        let program = self.program(kind).display();
        if err.kind() == io::ErrorKind::NotFound {
            let package = match kind {
                TransportKind::Orb => "OrbStack",
                TransportKind::Ssh => "OpenSSH",
            };
            format!("the program {program} is not on this host; install {package}")
        } else {
            format!("cannot start {program}: {err}")
        }
    }
}

#[async_trait]
impl Transport for HostTools {
    async fn status(
        &self,
        target: &Target,
        runs: RunsFrom,
        limits: StatusLimits,
    ) -> Result<StatusReply, StatusError> {
        let directory = std::slice::from_ref(&target.directory);
        let machine = target.on_machine();
        let mut agents = Vec::new();
        let result = self
            .request(
                &machine,
                Operation::Status(runs),
                directory,
                limits,
                &mut agents,
            )
            .await;
        let Some(end) = agents.iter().position(|byte| *byte == SEPARATOR) else {
            // Without the separator, `bdm ls` did not come to a good end.
            result?;
            return Err(unavailable("the reply of the guest is not complete"));
        };
        let rest = agents.split_off(end + 1);
        agents.truncate(end);
        let parts: Vec<&[u8]> = rest.splitn(5, |byte| *byte == SEPARATOR).collect();
        // The connection can end before the end of a part.
        let error = || {
            let error = result.as_ref().err().cloned();
            error.unwrap_or_else(|| unavailable("the reply of the guest is not complete"))
        };
        let beads = match parts[..] {
            [beads, code, _, ..] => match exit_code(code) {
                Some(0) => Ok(beads.to_vec()),
                code => Err(command_failed("bdm beads --json", code)),
            },
            _ => Err(error()),
        };
        let runs = match parts[..] {
            [_, _, runs, code, voyages] => match (exit_code(code), &result) {
                (Some(0), _) => Ok(RunsReply::Runs(runs.to_vec())),
                (Some(UNKNOWN_COMMAND), Ok(())) => Ok(RunsReply::Voyages(voyages.to_vec())),
                // Here, only the last command can fail.
                (Some(UNKNOWN_COMMAND), Err(StatusError::CommandFailed { code, .. })) => match code
                {
                    Some(UNKNOWN_COMMAND) => Ok(RunsReply::Unsupported),
                    code => Err(command_failed("bdm course summary --json", *code)),
                },
                (Some(UNKNOWN_COMMAND), Err(err)) => Err(err.clone()),
                (code, _) => Err(command_failed("bdm run summary --json", code)),
            },
            _ => Err(error()),
        };
        Ok(StatusReply {
            agents,
            beads,
            runs,
        })
    }

    async fn resources(
        &self,
        machine: &Machine,
        directories: &[GuestDirectory],
        limits: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        let mut samples = Vec::new();
        self.request(
            machine,
            Operation::Resources,
            directories,
            limits,
            &mut samples,
        )
        .await?;
        Ok(samples)
    }

    async fn capacity(
        &self,
        machine: &Machine,
        directories: &[GuestDirectory],
        from: LimitsFrom,
        limits: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        let mut reply = Vec::new();
        let operation = Operation::Capacity(from);
        self.request(machine, operation, directories, limits, &mut reply)
            .await?;
        Ok(reply)
    }

    async fn open(&self, target: &Target, program: GuestProgram) -> Result<(), OpenError> {
        let operation = match program {
            GuestProgram::Bdm => Operation::Bdm,
            GuestProgram::Shell => Operation::Shell,
        };
        // The keepalive ends a connection that dropped without a message.
        let mode = [
            "-t",
            "-oConnectTimeout=15",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
        ]
        .map(str::to_owned);
        let machine = target.on_machine();
        let directory = std::slice::from_ref(&target.directory);
        let mut command = self.guest_call(&machine, operation, directory, &mode);

        // Before the remote terminal is ready, Ctrl-C goes to each process of
        // the foreground group. It must end only the connection tool.
        let unavailable = |reason| OpenError::Unavailable { reason };
        let _signals = [SignalKind::interrupt(), SignalKind::quit()]
            .into_iter()
            .map(signal)
            .collect::<io::Result<Vec<_>>>()
            .map_err(|err| unavailable(format!("cannot handle signals: {err}")))?;

        let mut child = command
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| unavailable(self.start_failure(target.transport, &err)))?;
        let status = child
            .wait()
            .await
            .map_err(|err| unavailable(format!("cannot wait for {}: {err}", target.transport)))?;
        match End::of(status) {
            End::Done => Ok(()),
            End::NotReached => Err(unavailable(match target.transport {
                TransportKind::Orb => orb_failure(status.code()),
                // stderr was on the terminal, so there is no text to examine.
                TransportKind::Ssh => ssh_failure(&machine, status.code(), b""),
            })),
            End::Failed(failure) => {
                let (code, reason) = guest_failure(failure, &machine, directory, operation);
                Err(OpenError::CommandFailed { code, reason })
            }
        }
    }
}

/// One machine in the reply of `orb list --format json`.
#[derive(Deserialize)]
struct OrbMachine {
    name: String,
    state: String,
}

/// A command with only [`HOST_VARIABLES`]. Its directory is `/`, because
/// `orb` can use the current directory of the host in the guest.
fn host_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir("/")
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| is_host_variable(name)));
    command
}

fn is_host_variable(name: &OsString) -> bool {
    name.to_str()
        .is_some_and(|name| HOST_VARIABLES.contains(&name) || name.starts_with("LC_"))
}

fn unavailable(reason: impl Into<String>) -> StatusError {
    StatusError::Unavailable {
        reason: reason.into(),
    }
}

fn with_code(text: &str, code: Option<i32>) -> String {
    match code {
        Some(code) => format!("{text} (exit code {code})"),
        None => format!("{text} (stopped by a signal)"),
    }
}

fn orb_failure(code: Option<i32>) -> String {
    with_code("orb did not complete the command in the machine", code)
}

/// Finds the usual failures in the messages of ssh. The guest can write to
/// the same stream, so the result has only text of the bridge.
fn ssh_failure(machine: &Machine, code: Option<i32>, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let has = |text: &str| stderr.contains(text);
    let machine = &machine.name;
    if code != Some(255) {
        with_code("ssh did not complete the command in the guest", code)
    } else if has("Host key verification failed") || has("HOST IDENTIFICATION HAS CHANGED") {
        format!("the host key is not accepted; run `ssh {machine}` in a terminal to examine it")
    } else if has("Permission denied") || has("Too many authentication failures") {
        format!("the login was rejected; run `ssh {machine}` in a terminal to log in")
    } else if has("Could not resolve hostname") {
        format!("ssh cannot find the host {machine}; examine the SSH configuration")
    } else if has("Connection refused") {
        "the host refused the connection".to_owned()
    } else if has("timed out") {
        "the host did not answer".to_owned()
    } else {
        "ssh could not connect or lost the connection".to_owned()
    }
}

/// The code of `bdm` and the text for a failure in the guest.
fn guest_failure(
    failure: Failure,
    machine: &Machine,
    directories: &[GuestDirectory],
    operation: Operation,
) -> (Option<i32>, String) {
    match failure {
        Failure::NoDirectory => (
            None,
            match directories {
                [directory] => format!("cannot go to the directory {directory}"),
                _ => "cannot go to a directory".to_owned(),
            },
        ),
        Failure::NoBdm => (
            None,
            format!("no bdm on the PATH of the machine {}", machine.name),
        ),
        Failure::Bdm(code) => (code, bdm_failure(operation.name(), code)),
    }
}

/// The exit code that the script wrote. The shell gives a larger code after a
/// signal.
fn exit_code(text: &[u8]) -> Option<i32> {
    let code = std::str::from_utf8(text).ok()?.parse().ok();
    code.filter(|code| *code <= BDM_CODE_MAX)
}

fn command_failed(command: &str, code: Option<i32>) -> StatusError {
    StatusError::CommandFailed {
        code,
        reason: bdm_failure(command, code),
    }
}

fn bdm_failure(command: &str, code: Option<i32>) -> String {
    match code {
        Some(code) => format!("`{command}` had exit code {code}"),
        None => format!("`{command}` stopped with an error"),
    }
}
