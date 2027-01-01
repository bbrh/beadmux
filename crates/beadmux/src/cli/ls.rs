//! `bdm ls`: the agent sessions of the workspace, as a table or as JSON. When
//! a session has a git worktree, the table has the columns BRANCH, CHANGED
//! and UNMERGED (ARCHITECTURE 8.9). When a session has expected paths, the
//! table has the column PATHS (ARCHITECTURE 8.26). When a session has an
//! owner, the table has the column OWNER (ARCHITECTURE 8.20).

use std::path::Path;
use std::process::ExitCode;

use beadmux_core::expected::PathState;
use beadmux_core::runtime::SessionView;
use beadmux_core::{AgentSession, AgentStatus, LockState, WorktreeCounts, WorktreeState};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::context::AppContext;

/// Runs the command.
pub async fn run(ctx: &AppContext, json: bool) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    runtime.refresh_worktrees().await;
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
/// The branch cell of the detached worktree of a review session.
const DETACHED_CELL: &str = "(detached)";
/// A cell without a value: the session has no worktree, or no owner.
const NONE_CELL: &str = "-";
/// A cell with an unknown value: the git state of the worktree is unknown.
const UNKNOWN_CELL: &str = "?";

/// One session in the JSON output. `bdm start --json` prints one row.
#[derive(Debug, Serialize)]
struct JsonRow<'a> {
    /// `null` for a project session, and for a review session of a pull
    /// request or a branch without a bead.
    bead_id: Option<&'a str>,
    /// The number of the pull request of a review session, else `null`.
    review: Option<u64>,
    /// The branch of a branch review session (`bdm review --branch`), else
    /// `null`.
    review_branch: Option<&'a str>,
    /// The deliver run of a validation session, else `null`.
    checks_run: Option<&'a str>,
    session: &'a str,
    /// The owner of a helper session, else `null`.
    owner: Option<&'a str>,
    /// `locked`, `unlocked` or `no limit` for a project session (ARCHITECTURE
    /// 8.29), else `null`.
    project_files: Option<&'static str>,
    agent: &'a str,
    /// `starting`, `running`, `waiting`, `idle`, `exited` or `unknown`.
    status: String,
    exit_code: Option<i32>,
    attached: bool,
    /// The seconds since the start or the last resume.
    age_secs: i64,
    agent_session_id: Option<&'a str>,
    workdir: &'a Path,
    /// The git worktree of the session, if any.
    worktree: Option<&'a Path>,
    /// The branch of the git worktree, if any.
    branch: Option<&'a str>,
    /// The tracked files with changes that are not committed. `null` without
    /// a worktree, or when its git state is unknown.
    changed_files: Option<u32>,
    /// The files that git does not track and does not ignore.
    untracked_files: Option<u32>,
    /// The commits of the branch that are not in `base`.
    unmerged_commits: Option<u32>,
    /// The base branch of `unmerged_commits`.
    base: Option<&'a str>,
    /// The state of the changed files and the expected paths: `not_set`,
    /// `inside`, `outside` or `unknown`.
    paths: &'static str,
    /// The stage that the operator confirmed at the start, or `none`. `null`
    /// without a stage in the settings and without a feature branch.
    promote: Option<&'a str>,
    /// The changed files outside the expected paths that the operator did
    /// not accept. `null` when `paths` is `not_set` or `unknown`.
    paths_outside: Option<Vec<String>>,
    created_at: DateTime<Utc>,
    resumed_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
}

impl<'a> JsonRow<'a> {
    /// The row of `view` at the time `now`.
    fn of(view: &'a SessionView, now: DateTime<Utc>) -> Self {
        let session = &view.session;
        let counts = counts(view);
        let (paths, paths_outside) = match view.path_state() {
            PathState::NotSet => ("not_set", None),
            PathState::Inside => ("inside", Some(Vec::new())),
            PathState::Outside(outside) => ("outside", Some(outside)),
            PathState::Unknown => ("unknown", None),
        };
        JsonRow {
            bead_id: (!session.bead_id.is_empty()).then_some(session.bead_id.as_str()),
            review: session.review.as_ref().map(|review| review.number),
            review_branch: session
                .branch_review
                .as_ref()
                .map(|review| review.branch.as_str()),
            checks_run: session.validation.as_ref().map(|v| v.run.as_str()),
            session: &session.name,
            owner: session.owner.as_deref(),
            project_files: session
                .is_project()
                .then(|| LockState::label(session.root_lock)),
            agent: &session.agent,
            status: view.status.label().to_lowercase(),
            exit_code: match view.status {
                AgentStatus::Exited { code } => code,
                _ => None,
            },
            attached: view.attached,
            age_secs: (now - session.run_started_at()).num_seconds().max(0),
            agent_session_id: session.agent_session_id.as_deref(),
            workdir: &session.workdir,
            worktree: session.worktree.as_ref().map(|tree| tree.path.as_path()),
            branch: session
                .worktree
                .as_ref()
                .map(|tree| tree.branch.as_str())
                .filter(|branch| !branch.is_empty()),
            changed_files: counts.map(|c| c.changed_files),
            untracked_files: counts.map(|c| c.untracked_files),
            unmerged_commits: counts.map(|c| c.unmerged_commits),
            base: counts.map(|c| c.base.as_str()),
            paths,
            promote: session.promotion.as_ref().map(|p| p.to.as_str()),
            paths_outside,
            created_at: session.created_at,
            resumed_at: session.resumed_at,
            ended_at: session.ended_at,
        }
    }
}

fn render_json(sessions: &[SessionView], now: DateTime<Utc>) -> serde_json::Result<String> {
    let rows: Vec<JsonRow<'_>> = sessions.iter().map(|view| JsonRow::of(view, now)).collect();
    serde_json::to_string_pretty(&rows)
}

/// One session as one JSON object, with the fields of one row of
/// [`render_json`].
pub(super) fn render_json_row(
    view: &SessionView,
    now: DateTime<Utc>,
) -> serde_json::Result<String> {
    serde_json::to_string_pretty(&JsonRow::of(view, now))
}

/// The result of the last worktree check, when it is known.
fn counts(view: &SessionView) -> Option<&WorktreeCounts> {
    match view.worktree_state.as_ref()? {
        WorktreeState::Known(counts) => Some(counts),
        WorktreeState::Unknown => None,
    }
}

/// The CHANGED and UNMERGED cells. CHANGED counts the untracked files too.
fn git_cells(view: &SessionView) -> [String; 2] {
    if view.session.worktree.is_none() {
        return [NONE_CELL, NONE_CELL].map(str::to_owned);
    }
    match counts(view) {
        Some(counts) => [counts.uncommitted(), counts.unmerged_commits].map(|n| n.to_string()),
        None => [UNKNOWN_CELL, UNKNOWN_CELL].map(str::to_owned),
    }
}

/// The PATHS cell: the number of the changed files outside the expected
/// paths that the operator did not accept.
fn paths_cell(view: &SessionView) -> String {
    match view.path_state() {
        PathState::NotSet => NONE_CELL.to_owned(),
        PathState::Inside => "inside".to_owned(),
        PathState::Outside(outside) => format!("{} outside", outside.len()),
        PathState::Unknown => UNKNOWN_CELL.to_owned(),
    }
}

/// The BEAD cell of a session: the bead id, [`PROJECT_CELL`], `#7` for the
/// review of a pull request, `review <branch>` for a branch review, or
/// `checks <run>` for the validation session of a deliver run. A
/// review with a bead gets the bead id first. The reader session of a course
/// has the bead id and its task, for example `read`.
fn bead_cell(session: &AgentSession) -> String {
    if let Some(reading) = &session.reading {
        return format!("{} {}", session.bead_id, reading.task.label());
    }
    let review = match (&session.review, &session.branch_review) {
        (Some(review), _) => format!("#{}", review.number),
        (None, Some(review)) => format!("review {}", review.branch),
        (None, None) if session.is_project() => return PROJECT_CELL.to_owned(),
        (None, None) => match &session.validation {
            Some(validation) => format!("checks {}", validation.run),
            None => return session.bead_id.clone(),
        },
    };
    if session.bead_id.is_empty() {
        review
    } else {
        format!("{} {review}", session.bead_id)
    }
}

fn render_table(sessions: &[SessionView], now: DateTime<Utc>) -> String {
    if sessions.is_empty() {
        return "No agent sessions.\n".to_owned();
    }
    let branches = sessions.iter().any(|view| view.session.worktree.is_some());
    let owners = sessions.iter().any(|view| view.session.is_helper());
    let paths = sessions.iter().any(|view| view.session.paths.is_some());
    let mut header = vec!["BEAD", "SESSION"];
    if owners {
        header.push("OWNER");
    }
    if branches {
        header.extend(["BRANCH", "CHANGED", "UNMERGED"]);
    }
    if paths {
        header.push("PATHS");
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
            let bead = bead_cell(&view.session);
            let mut row = vec![bead, view.session.name.clone()];
            if owners {
                let owner = view.session.owner.as_deref().unwrap_or(NONE_CELL);
                row.push(owner.to_owned());
            }
            if branches {
                let branch = match view.session.worktree.as_ref() {
                    Some(tree) if tree.branch.is_empty() => DETACHED_CELL,
                    Some(tree) => tree.branch.as_str(),
                    None => NONE_CELL,
                };
                row.push(branch.to_owned());
                row.extend(git_cells(view));
            }
            if paths {
                row.push(paths_cell(view));
            }
            row.push(status);
            row.push(format_age(
                (now - view.session.run_started_at()).num_seconds(),
            ));
            row
        })
        .collect();
    let mut table = vec![header];
    table.extend(rows);
    aligned(&table)
}

/// The rows as lines with aligned columns, two spaces between two columns.
/// The first row is the header. The last column has no padding.
pub(super) fn aligned(rows: &[Vec<String>]) -> String {
    let mut widths = vec![0; rows.first().map_or(0, Vec::len)];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in rows {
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
    use beadmux_core::expected::SessionPaths;
    use beadmux_core::{BranchReview, Review, Worktree};
    use chrono::{TimeDelta, TimeZone};
    use std::path::PathBuf;
    use std::sync::Arc;

    const SESSION_ID: &str = "5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10";

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap()
    }

    fn view(bead: &str, status: AgentStatus, age: TimeDelta) -> SessionView {
        SessionView {
            session: AgentSession {
                name: beadmux_core::session_name_for_bead(bead),
                bead_id: bead.to_owned(),
                agent: "claude".to_owned(),
                workdir: PathBuf::from("/repo"),
                agent_session_id: Some(SESSION_ID.to_owned()),
                created_at: now() - age,
                resumed_at: None,
                start_prompt: false,
                ended_at: None,
                exit_code: None,
                review: None,
                branch_review: None,
                validation: None,
                reading: None,
                worktree: None,
                wrapper: Some(Vec::new()),
                sandbox: None,
                model: None,
                effort: None,
                custom_name: None,
                owner: None,
                promotion: None,
                paths: None,
                start_commit: None,
                root_start: None,
                root_lock: None,
                run: None,
            },
            status,
            attached: false,
            last_activity: now() - age,
            worktree_state: None,
            root_changes: None,
            pane_title: None,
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
demo-tpq.2  bdm-demo-tpq_2  Running, attached  4m
x.1         bdm-x_1         Exited (3)         2h
";
        assert_eq!(render_table(&sessions, now()), expected);
        assert_eq!(render_table(&[], now()), "No agent sessions.\n");
    }

    fn with_worktree(mut view: SessionView, branch: &str) -> SessionView {
        view.session.worktree = Some(Worktree {
            path: PathBuf::from(format!("/repo/.bdm/worktrees/{}", view.session.name)),
            branch: branch.to_owned(),
            chosen: false,
        });
        view
    }

    fn known(changed: u32, untracked: u32, unmerged: u32) -> Option<WorktreeState> {
        Some(WorktreeState::Known(WorktreeCounts {
            changed_files: changed,
            untracked_files: untracked,
            unmerged_commits: unmerged,
            base: "main".to_owned(),
            head: None,
            outside: None,
        }))
    }

    #[test]
    fn table_shows_the_branch_and_the_git_state_when_a_session_has_a_worktree() {
        let mut first = with_worktree(
            view("x.1", AgentStatus::Running, TimeDelta::minutes(4)),
            "bead/x.1",
        );
        first.worktree_state = known(3, 1, 2);
        let mut second = view("x.1", AgentStatus::Idle, TimeDelta::minutes(1));
        second.session.name = "bdm-x_1-2".to_owned();
        let mut second = with_worktree(second, "bead/x.1-2");
        second.worktree_state = Some(WorktreeState::Unknown);
        let mut third = view(
            "x.1",
            AgentStatus::Exited { code: None },
            TimeDelta::hours(3),
        );
        third.session.name = "bdm-x_1-3".to_owned();
        let mut third = with_worktree(third, "bead/x.1-3");
        third.worktree_state = known(0, 0, 0);
        let sessions = [
            first,
            second,
            third,
            view("y.2", AgentStatus::Waiting, TimeDelta::seconds(5)),
        ];
        let expected = "\
BEAD  SESSION    BRANCH      CHANGED  UNMERGED  STATUS   AGE
x.1   bdm-x_1    bead/x.1    4        2         Running  4m
x.1   bdm-x_1-2  bead/x.1-2  ?        ?         Idle     1m
x.1   bdm-x_1-3  bead/x.1-3  0        0         Exited   3h
y.2   bdm-y_2    -           -        -         Waiting  5s
";
        assert_eq!(render_table(&sessions, now()), expected);
    }

    #[test]
    fn the_paths_show_when_a_session_has_expected_paths() {
        let with_paths = |outside: Option<&[&str]>| {
            let view = view("x.1", AgentStatus::Idle, TimeDelta::minutes(1));
            let mut view = with_worktree(view, "bead/x.1");
            view.session.paths = Some(SessionPaths::new(vec!["src".to_owned()]));
            let paths = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect();
            view.worktree_state = Some(WorktreeState::Known(WorktreeCounts {
                outside: outside.map(|outside| Arc::new(paths(outside))),
                ..WorktreeCounts::default()
            }));
            view
        };
        let sessions = [
            with_paths(Some(&["a", "b"])),
            with_paths(Some(&[])),
            with_paths(None),
            view("y.2", AgentStatus::Idle, TimeDelta::minutes(1)),
        ];
        let table = render_table(&sessions, now());
        let lines: Vec<&str> = table.lines().collect();
        assert!(lines[0].contains("UNMERGED  PATHS"), "{table}");
        for (line, cell) in lines[1..].iter().zip(["2 outside", "inside", "?", "-"]) {
            assert!(line.contains(&format!("  {cell}  ")), "{table}");
        }
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        let states = [
            ("outside", serde_json::json!(["a", "b"])),
            ("inside", serde_json::json!([])),
            ("unknown", serde_json::Value::Null),
            ("not_set", serde_json::Value::Null),
        ];
        for (index, (state, outside)) in states.into_iter().enumerate() {
            assert_eq!(value[index]["paths"], state);
            assert_eq!(value[index]["paths_outside"], outside);
        }
    }

    #[test]
    fn a_project_session_has_no_bead() {
        let mut project = view("", AgentStatus::Idle, TimeDelta::minutes(2));
        project.session.name = "bdm-root-repo".to_owned();
        let sessions = [
            project,
            view("x.1", AgentStatus::Running, TimeDelta::minutes(4)),
        ];
        let expected = "\
BEAD       SESSION        STATUS   AGE
(project)  bdm-root-repo  Idle     2m
x.1        bdm-x_1        Running  4m
";
        assert_eq!(render_table(&sessions, now()), expected);
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        assert_eq!(value[0]["bead_id"], serde_json::Value::Null);
        assert_eq!(value[0]["session"], "bdm-root-repo");
        assert_eq!(value[1]["bead_id"], "x.1");
    }

    #[test]
    fn a_validation_session_names_its_run() {
        let mut checks = view("", AgentStatus::Running, TimeDelta::minutes(3));
        checks.session.name = "bdm-checks-run-1".to_owned();
        checks.session.validation = Some(beadmux_core::Validation {
            run: "run-1".to_owned(),
            head_oid: "c".repeat(40),
            sandbox: "bubblewrap".to_owned(),
            voyage: false,
        });
        assert_eq!(bead_cell(&checks.session), "checks run-1");
        let row = serde_json::to_value(JsonRow::of(&checks, now())).unwrap();
        assert_eq!(row["checks_run"], "run-1");
        assert_eq!(row["bead_id"], serde_json::Value::Null);
    }

    #[test]
    fn a_review_names_its_pull_request_or_its_branch() {
        let mut pr = view("", AgentStatus::Idle, TimeDelta::minutes(3));
        pr.session.name = "bdm-pr7-repo".to_owned();
        pr.session.review = Some(Review {
            number: 7,
            url: "https://example.test/pull/7".to_owned(),
            head_oid: "a".repeat(40),
        });
        let pr = with_worktree(pr, "");
        let mut branch = view("", AgentStatus::Running, TimeDelta::minutes(2));
        branch.session.name = "bdm-review-bead-x-1".to_owned();
        branch.session.branch_review = Some(BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: "b".repeat(40),
        });
        let branch = with_worktree(branch, "");
        let mut with_bead = branch.clone();
        with_bead.session.name = "bdm-review-bead-x-1-2".to_owned();
        with_bead.session.bead_id = "x-1".to_owned();
        let sessions = [pr, branch, with_bead];
        let expected =
            "BEAD                 SESSION                BRANCH      CHANGED  UNMERGED  STATUS   AGE
#7                   bdm-pr7-repo           (detached)  ?        ?         Idle     3m
review bead/x-1      bdm-review-bead-x-1    (detached)  ?        ?         Running  2m
x-1 review bead/x-1  bdm-review-bead-x-1-2  (detached)  ?        ?         Running  2m
";
        assert_eq!(render_table(&sessions, now()), expected);
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        let null = serde_json::Value::Null;
        assert_eq!(value[0]["review"], 7);
        assert_eq!(value[0]["review_branch"], null);
        assert_eq!(value[1]["review"], null);
        assert_eq!(value[1]["review_branch"], "bead/x-1");
        assert_eq!(value[1]["bead_id"], null);
        assert_eq!(value[1]["branch"], null);
        assert_eq!(value[2]["bead_id"], "x-1");
    }

    #[test]
    fn the_owner_column_shows_only_when_a_session_has_an_owner() {
        let mut project = view("", AgentStatus::Idle, TimeDelta::minutes(9));
        project.session.name = "bdm-root-repo".to_owned();
        let mut helper = view("", AgentStatus::Running, TimeDelta::minutes(2));
        helper.session.name = "bdm-root-repo-2".to_owned();
        helper.session.agent = "codex".to_owned();
        helper.session.owner = Some("bdm-root-repo".to_owned());
        let mut bead = view("x.1", AgentStatus::Waiting, TimeDelta::minutes(1));
        bead.session.owner = Some("bdm-root-repo".to_owned());
        let sessions = [project, helper, bead];
        let expected = "\
BEAD       SESSION          OWNER          STATUS   AGE
(project)  bdm-root-repo    -              Idle     9m
(project)  bdm-root-repo-2  bdm-root-repo  Running  2m
x.1        bdm-x_1          bdm-root-repo  Waiting  1m
";
        assert_eq!(render_table(&sessions, now()), expected);
        assert!(!render_table(&sessions[..1], now()).contains("OWNER"));

        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        assert_eq!(value[0]["owner"], serde_json::Value::Null);
        assert_eq!(value[1]["owner"], "bdm-root-repo");
        assert_eq!(value[2]["owner"], "bdm-root-repo");
        let row: serde_json::Value =
            serde_json::from_str(&render_json_row(&sessions[1], now()).unwrap()).unwrap();
        assert_eq!(row["owner"], "bdm-root-repo");
    }

    #[test]
    fn json_has_the_worktree_the_branch_and_the_git_state() {
        let mut known_state = with_worktree(
            view("x.1", AgentStatus::Running, TimeDelta::minutes(4)),
            "bead/x.1",
        );
        known_state.worktree_state = known(3, 1, 2);
        let mut unknown = with_worktree(
            view("x.2", AgentStatus::Idle, TimeDelta::minutes(4)),
            "bead/x.2",
        );
        unknown.worktree_state = Some(WorktreeState::Unknown);
        let sessions = [
            known_state,
            unknown,
            view("y.2", AgentStatus::Idle, TimeDelta::minutes(4)),
        ];
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        assert_eq!(value[0]["branch"], "bead/x.1");
        assert_eq!(value[0]["worktree"], "/repo/.bdm/worktrees/bdm-x_1");
        assert_eq!(value[0]["changed_files"], 3);
        assert_eq!(value[0]["untracked_files"], 1);
        assert_eq!(value[0]["unmerged_commits"], 2);
        assert_eq!(value[0]["base"], "main");
        assert_eq!(value[1]["branch"], "bead/x.2");
        let null = serde_json::Value::Null;
        for key in [
            "changed_files",
            "untracked_files",
            "unmerged_commits",
            "base",
        ] {
            assert_eq!(value[1][key], null, "{key}");
            assert_eq!(value[2][key], null, "{key}");
        }
        assert_eq!(value[2]["branch"], null);
        assert_eq!(value[2]["worktree"], null);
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
        assert_eq!(value[0]["session"], "bdm-a_1");
        assert_eq!(value[0]["status"], "waiting");
        assert_eq!(value[0]["exit_code"], serde_json::Value::Null);
        assert_eq!(value[0]["age_secs"], 30);
        assert_eq!(value[1]["status"], "exited");
        assert_eq!(value[1]["exit_code"], 1);
        assert_eq!(value[1]["agent_session_id"], SESSION_ID);
        assert_eq!(render_json(&[], now()).unwrap(), "[]");
    }

    #[test]
    fn one_json_row_is_the_object_of_the_list() {
        let mut project = view("", AgentStatus::Starting, TimeDelta::seconds(1));
        project.session.name = "bdm-root-repo".to_owned();
        let sessions = [
            view("a.1", AgentStatus::Idle, TimeDelta::seconds(30)),
            project,
        ];
        let list: serde_json::Value =
            serde_json::from_str(&render_json(&sessions, now()).unwrap()).unwrap();
        for (index, view) in sessions.iter().enumerate() {
            let row: serde_json::Value =
                serde_json::from_str(&render_json_row(view, now()).unwrap()).unwrap();
            assert!(row.is_object(), "{row}");
            assert_eq!(row, list[index]);
        }
        let row: serde_json::Value =
            serde_json::from_str(&render_json_row(&sessions[1], now()).unwrap()).unwrap();
        assert_eq!(row["session"], "bdm-root-repo");
        assert_eq!(row["agent"], "claude");
        assert_eq!(row["status"], "starting");
        assert_eq!(row["bead_id"], serde_json::Value::Null);
        // A session without an owner has the field, with `null`.
        assert_eq!(row.get("owner"), Some(&serde_json::Value::Null));
    }
}
