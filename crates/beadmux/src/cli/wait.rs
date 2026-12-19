//! `bdm wait <bead|session>`: blocks until the agent of a session ends its
//! turn, shows a dialog or exits (ARCHITECTURE 8.20). It needs no TUI.
//! The JSON output also gives the result file of the session when it
//! exists, for `bdm result`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use beadmux_core::runtime::{DEFAULT_MONITOR_INTERVAL, Runtime, SessionView, WaitState};
use beadmux_core::{AgentStatus, CoreError, Paths};
use serde::Serialize;
use tokio::time::MissedTickBehavior;

use super::agent::{Want, resolve};
use crate::context::AppContext;

/// The default time limit of a wait, in seconds (30 minutes).
pub const DEFAULT_TIMEOUT_SECS: u64 = 1800;
/// The exit status of a wait that stopped at its time limit.
const TIMED_OUT_CODE: u8 = 2;
/// The time between two monitor ticks of a wait: the interval of the
/// monitor of the TUI.
const TICK: Duration = DEFAULT_MONITOR_INTERVAL;

/// `bdm wait <bead|session>`. The target is a session name, or a bead id
/// with one live session, as for `bdm attach`.
pub async fn run(
    ctx: &AppContext,
    target: &str,
    timeout: Duration,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Live)?;
    wait_and_print(runtime, &view.session.name, timeout, json).await
}

/// Waits for the session `name` and prints the outcome: one line, or with
/// `json` one JSON object. The exit status is 0 when a status ended the
/// wait, and 2 at the time limit.
pub(super) async fn wait_and_print(
    runtime: &Runtime,
    name: &str,
    timeout: Duration,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let outcome = wait(runtime, name, timeout).await?;
    if json {
        println!("{}", outcome.render_json()?);
    } else {
        println!("{}", outcome.line());
    }
    Ok(outcome.exit_code())
}

/// Reads the status of the session `name` one time each second until
/// [`WaitState`] ends the wait or the time limit `timeout` comes. The first
/// read uses the monitor tick of the start of the runtime. Each later read
/// comes after one tick ([`Runtime::refresh`]). The runtime keeps the
/// status trackers between the ticks, so the status rules that need more
/// than one tick work (ARCHITECTURE 8.6).
async fn wait(runtime: &Runtime, name: &str, timeout: Duration) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let mut state = WaitState::default();
    let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let view = session(runtime, name)?;
        let now = Instant::now();
        let ended = state.observe(view.status, now).is_some();
        let timed_out = !ended && now.saturating_duration_since(started) >= timeout;
        if ended || timed_out {
            let result_file = result_file(runtime.paths(), name);
            return Ok(Outcome {
                session: view.session.name,
                status: view.status,
                timed_out,
                timeout,
                result_file,
            });
        }
        timer.tick().await;
        runtime.refresh().await?;
    }
}

/// The session with the name `name`, from the last monitor tick.
fn session(runtime: &Runtime, name: &str) -> Result<SessionView, CoreError> {
    runtime
        .find_session(name)
        .filter(|view| view.session.name == name)
        .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))
}

/// The result file of the session `name` when an entry with its name
/// exists (ARCHITECTURE 8.20). `bdm result` checks the entry.
fn result_file(paths: &Paths, name: &str) -> Option<PathBuf> {
    let path = paths.session_result_file(name);
    std::fs::symlink_metadata(&path).is_ok().then_some(path)
}

/// The outcome of a wait.
#[derive(Debug, Clone, PartialEq)]
struct Outcome {
    session: String,
    /// The status that ended the wait, else the status at the time limit.
    status: AgentStatus,
    timed_out: bool,
    /// The time limit of the wait.
    timeout: Duration,
    /// The result file of the session at the end of the wait, when it
    /// exists.
    result_file: Option<PathBuf>,
}

/// The outcome of a wait in the JSON output.
#[derive(Debug, Serialize)]
struct JsonOutcome<'a> {
    session: &'a str,
    /// `idle`, `waiting` or `exited`. At the time limit, the last status:
    /// `starting`, `running`, `idle` or `unknown`.
    status: String,
    /// The exit code of an agent that exited, when it is known, else `null`.
    exit_code: Option<i32>,
    timed_out: bool,
    /// The absolute path of the result file when it exists, else `null`.
    result_file: Option<&'a Path>,
}

impl Outcome {
    fn exit_code(&self) -> ExitCode {
        if self.timed_out {
            ExitCode::from(TIMED_OUT_CODE)
        } else {
            ExitCode::SUCCESS
        }
    }

    fn render_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(&JsonOutcome {
            session: &self.session,
            status: status_text(self.status),
            exit_code: match self.status {
                AgentStatus::Exited { code } => code,
                _ => None,
            },
            timed_out: self.timed_out,
            result_file: self.result_file.as_deref(),
        })
    }

    /// The text output: one line.
    fn line(&self) -> String {
        let name = &self.session;
        if self.timed_out {
            return format!(
                "The wait stopped at the time limit ({} s). The agent session {name} has the status {}.",
                self.timeout.as_secs(),
                status_text(self.status)
            );
        }
        match self.status {
            AgentStatus::Waiting => {
                format!("The agent session {name} is waiting. It shows a dialog for the operator.")
            }
            AgentStatus::Exited { code: Some(code) } => {
                format!("The agent session {name} exited with the code {code}.")
            }
            AgentStatus::Exited { code: None } => format!("The agent session {name} exited."),
            status => format!("The agent session {name} is {}.", status_text(status)),
        }
    }
}

/// The status as in `bdm ls --json`, for example `running`.
fn status_text(status: AgentStatus) -> String {
    status.label().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(status: AgentStatus, timed_out: bool) -> Outcome {
        Outcome {
            session: "bdm-root-demo-2".to_owned(),
            status,
            timed_out,
            timeout: Duration::from_secs(1800),
            result_file: None,
        }
    }

    fn json(outcome: &Outcome) -> serde_json::Value {
        let text = outcome.render_json().expect("json");
        serde_json::from_str(&text).expect("one JSON object")
    }

    #[test]
    fn the_json_output_is_one_object_with_five_fields() {
        let exited = outcome(AgentStatus::Exited { code: Some(3) }, false);
        assert_eq!(
            json(&exited),
            serde_json::json!({
                "session": "bdm-root-demo-2",
                "status": "exited",
                "exit_code": 3,
                "timed_out": false,
                "result_file": null,
            })
        );
        let running = outcome(AgentStatus::Running, true);
        assert_eq!(
            json(&running),
            serde_json::json!({
                "session": "bdm-root-demo-2",
                "status": "running",
                "exit_code": null,
                "timed_out": true,
                "result_file": null,
            })
        );
        let idle = json(&outcome(AgentStatus::Idle, false));
        assert_eq!(idle["status"], "idle");
        assert_eq!(idle["exit_code"], serde_json::Value::Null);
        let unknown = json(&outcome(AgentStatus::Exited { code: None }, false));
        assert_eq!(unknown["exit_code"], serde_json::Value::Null);
        let result = "/d/sessions/bdm-root-demo-2/result/result.md";
        let with_result = Outcome {
            result_file: Some(PathBuf::from(result)),
            ..outcome(AgentStatus::Idle, false)
        };
        assert_eq!(json(&with_result)["result_file"], result);
    }

    #[test]
    fn the_result_file_is_in_the_outcome_only_when_it_exists() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("c"), dir.path().join("d"));
        let name = "bdm-root-demo-2";
        assert_eq!(result_file(&paths, name), None);
        let file = paths.session_result_file(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        assert_eq!(result_file(&paths, name), None);
        std::fs::write(&file, "Result.\n").unwrap();
        assert_eq!(result_file(&paths, name), Some(file));
    }

    #[test]
    fn the_text_output_is_one_line() {
        let cases = [
            (
                outcome(AgentStatus::Idle, false),
                "The agent session bdm-root-demo-2 is idle.",
            ),
            (
                outcome(AgentStatus::Waiting, false),
                "The agent session bdm-root-demo-2 is waiting. It shows a dialog for the operator.",
            ),
            (
                outcome(AgentStatus::Exited { code: Some(0) }, false),
                "The agent session bdm-root-demo-2 exited with the code 0.",
            ),
            (
                outcome(AgentStatus::Exited { code: None }, false),
                "The agent session bdm-root-demo-2 exited.",
            ),
            (
                outcome(AgentStatus::Starting, true),
                "The wait stopped at the time limit (1800 s). The agent session bdm-root-demo-2 \
                 has the status starting.",
            ),
        ];
        for (outcome, expected) in cases {
            assert_eq!(outcome.line(), expected);
            assert!(!outcome.line().contains('\n'));
        }
    }

    #[test]
    fn the_exit_status_is_0_at_the_end_and_2_at_the_time_limit() {
        for status in [
            AgentStatus::Idle,
            AgentStatus::Waiting,
            AgentStatus::Exited { code: Some(7) },
        ] {
            assert_eq!(outcome(status, false).exit_code(), ExitCode::SUCCESS);
        }
        for status in [AgentStatus::Running, AgentStatus::Idle] {
            assert_eq!(outcome(status, true).exit_code(), ExitCode::from(2));
        }
    }
}
