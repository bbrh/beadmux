//! `bdd ls`: the agent sessions of the workspace, as a table or as JSON. The
//! table has a BRANCH column when a session has a git worktree.

use std::path::Path;
use std::process::ExitCode;

use bdd_core::AgentStatus;
use bdd_core::runtime::SessionView;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::context::AppContext;

/// Runs the command.
pub fn run(ctx: &AppContext, json: bool) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let sessions = runtime.sessions().borrow().clone();
    let now = Utc::now();
    if json {
        println!("{}", render_json(&sessions, now)?);
    } else {
        print!("{}", render_table(&sessions, now));
    }
    Ok(ExitCode::SUCCESS)
}

/// The BEAD cell of a project session in the table.
const PROJECT_CELL: &str = "(project)";

/// One session in the JSON output.
#[derive(Debug, Serialize)]
struct JsonRow<'a> {
    /// `null` for a project session.
    bead_id: Option<&'a str>,
    session: &'a str,
    agent: &'a str,
    /// `starting`, `running`, `waiting`, `idle`, `exited` or `unknown`.
    status: String,
    exit_code: Option<i32>,
    attached: bool,
    /// The seconds since the start or the last resume.
    age_secs: i64,
    agent_session_id: Option<Uuid>,
    workdir: &'a Path,
    /// The git worktree of the session, if any.
    worktree: Option<&'a Path>,
    /// The branch of the git worktree, if any.
    branch: Option<&'a str>,
    created_at: DateTime<Utc>,
    resumed_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
}

fn render_json(sessions: &[SessionView], now: DateTime<Utc>) -> serde_json::Result<String> {
    let rows: Vec<JsonRow<'_>> = sessions
        .iter()
        .map(|view| {
            let session = &view.session;
            JsonRow {
                bead_id: (!session.is_project()).then_some(session.bead_id.as_str()),
                session: &session.name,
                agent: &session.agent,
                status: view.status.label().to_lowercase(),
                exit_code: match view.status {
                    AgentStatus::Exited { code } => code,
                    _ => None,
                },
                attached: view.attached,
                age_secs: (now - session.run_started_at()).num_seconds().max(0),
                agent_session_id: session.agent_session_id,
                workdir: &session.workdir,
                worktree: session.worktree.as_ref().map(|tree| tree.path.as_path()),
                branch: session.worktree.as_ref().map(|tree| tree.branch.as_str()),
                created_at: session.created_at,
                resumed_at: session.resumed_at,
                ended_at: session.ended_at,
            }
        })
        .collect();
    serde_json::to_string_pretty(&rows)
}

fn render_table(sessions: &[SessionView], now: DateTime<Utc>) -> String {
    if sessions.is_empty() {
        return "No agent sessions.\n".to_owned();
    }
    let branches = sessions.iter().any(|view| view.session.worktree.is_some());
    let mut header = vec!["BEAD", "SESSION"];
    if branches {
        header.push("BRANCH");
    }
    header.extend(["STATUS", "AGE"]);
    let header: Vec<String> = header.into_iter().map(str::to_owned).collect();
    let rows: Vec<Vec<String>> = sessions
        .iter()
        .map(|view| {
            let mut status = view.status.to_string();
            if view.attached {
                status.push_str(", attached");
            }
            let bead = if view.session.is_project() {
                PROJECT_CELL
            } else {
                &view.session.bead_id
            };
            let mut row = vec![bead.to_owned(), view.session.name.clone()];
            if branches {
                let branch = view
                    .session
                    .worktree
                    .as_ref()
                    .map(|tree| tree.branch.as_str());
                row.push(branch.unwrap_or("-").to_owned());
            }
            row.push(status);
            row.push(format_age(
                (now - view.session.run_started_at()).num_seconds(),
            ));
            row
        })
        .collect();
    let mut widths: Vec<usize> = header.iter().map(|cell| cell.chars().count()).collect();
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in std::iter::once(&header).chain(&rows) {
        let mut line = String::new();
        for (index, (cell, width)) in row.iter().zip(&widths).enumerate() {
            if index + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<width$}  "));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// A short age: `45s`, `12m`, `3h` or `2d`.
fn format_age(seconds: i64) -> String {
    let seconds = seconds.max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdd_core::{AgentSession, Worktree};
    use chrono::{TimeDelta, TimeZone};
    use std::path::PathBuf;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap()
    }

    fn view(bead: &str, status: AgentStatus, age: TimeDelta) -> SessionView {
        SessionView {
            session: AgentSession {
                name: bdd_core::session_name_for_bead(bead),
                bead_id: bead.to_owned(),
                agent: "claude".to_owned(),
                workdir: PathBuf::from("/repo"),
                agent_session_id: Some(Uuid::nil()),
                created_at: now() - age,
                resumed_at: None,
                ended_at: None,
                exit_code: None,
                worktree: None,
            },
            status,
            attached: false,
            last_activity: now() - age,
        }
    }

    #[test]
    fn ages_use_the_largest_unit() {
        assert_eq!(format_age(-5), "0s");
        assert_eq!(format_age(59), "59s");
        assert_eq!(format_age(60), "1m");
        assert_eq!(format_age(3599), "59m");
        assert_eq!(format_age(7200), "2h");
        assert_eq!(format_age(3 * 86_400 + 5), "3d");
    }

    #[test]
    fn table_aligns_the_columns() {
        let mut attached = view("demo-tpq.2", AgentStatus::Running, TimeDelta::minutes(4));
        attached.attached = true;
        let sessions = [
            attached,
            view(
                "x.1",
                AgentStatus::Exited { code: Some(3) },
                TimeDelta::hours(2),
            ),
        ];
        let expected = "\
BEAD        SESSION         STATUS             AGE
demo-tpq.2  bdd-demo-tpq_2  Running, attached  4m
x.1         bdd-x_1         Exited (3)         2h
";
        assert_eq!(render_table(&sessions, now()), expected);
        assert_eq!(render_table(&[], now()), "No agent sessions.\n");
    }

    fn with_worktree(mut view: SessionView, branch: &str) -> SessionView {
        view.session.worktree = Some(Worktree {
            path: PathBuf::from(format!("/repo/.bdd/worktrees/{}", view.session.name)),
            branch: branch.to_owned(),
        });
        view
    }

    #[test]
    fn table_shows_the_branch_when_a_session_has_a_worktree() {
        let mut second = view("x.1", AgentStatus::Idle, TimeDelta::minutes(1));
        second.session.name = "bdd-x_1-2".to_owned();
        let sessions = [
            with_worktree(
                view("x.1", AgentStatus::Running, TimeDelta::minutes(4)),
                "bead/x.1",
            ),
            with_worktree(second, "bead/x.1-2"),
            view("y.2", AgentStatus::Waiting, TimeDelta::seconds(5)),
        ];
        let expected = "\
BEAD  SESSION    BRANCH      STATUS   AGE
x.1   bdd-x_1    bead/x.1    Running  4m
x.1   bdd-x_1-2  bead/x.1-2  Idle     1m
y.2   bdd-y_2    -           Waiting  5s
";
        assert_eq!(render_table(&sessions, now()), expected);
    }

    #[test]
    fn a_project_session_has_no_bead() {
        let mut project = view("", AgentStatus::Idle, TimeDelta::minutes(2));
        project.session.name = "bdd-root-repo".to_owned();
        let sessions = [
            project,
            view("x.1", AgentStatus::Running, TimeDelta::minutes(4)),
        ];
        let expected = "\
BEAD       SESSION        STATUS   AGE
(project)  bdd-root-repo  Idle     2m
x.1        bdd-x_1        Running  4m
";
        assert_eq!(render_table(&sessions, now()), expected);
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        assert_eq!(value[0]["bead_id"], serde_json::Value::Null);
        assert_eq!(value[0]["session"], "bdd-root-repo");
        assert_eq!(value[1]["bead_id"], "x.1");
    }

    #[test]
    fn json_has_the_worktree_and_the_branch() {
        let sessions = [
            with_worktree(
                view("x.1", AgentStatus::Running, TimeDelta::minutes(4)),
                "bead/x.1",
            ),
            view("y.2", AgentStatus::Idle, TimeDelta::minutes(4)),
        ];
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        assert_eq!(value[0]["branch"], "bead/x.1");
        assert_eq!(value[0]["worktree"], "/repo/.bdd/worktrees/bdd-x_1");
        assert_eq!(value[1]["branch"], serde_json::Value::Null);
        assert_eq!(value[1]["worktree"], serde_json::Value::Null);
    }

    #[test]
    fn json_has_a_flat_status_and_the_exit_code() {
        let sessions = [
            view("a.1", AgentStatus::Waiting, TimeDelta::seconds(30)),
            view(
                "a.2",
                AgentStatus::Exited { code: Some(1) },
                TimeDelta::seconds(90),
            ),
        ];
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        assert_eq!(value[0]["bead_id"], "a.1");
        assert_eq!(value[0]["session"], "bdd-a_1");
        assert_eq!(value[0]["status"], "waiting");
        assert_eq!(value[0]["exit_code"], serde_json::Value::Null);
        assert_eq!(value[0]["age_secs"], 30);
        assert_eq!(value[1]["status"], "exited");
        assert_eq!(value[1]["exit_code"], 1);
        assert_eq!(value[1]["agent_session_id"], Uuid::nil().to_string());
        assert_eq!(render_json(&[], now()).unwrap(), "[]");
    }
}
