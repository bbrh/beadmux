//! The commands that start, attach, stop and resume agents, and remove
//! their worktrees.

use std::fmt;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context as _, bail};
use beadmux_beads::{Bead, BeadId};
use beadmux_core::runtime::{BranchOutcome, CaptureRequest, Runtime, SessionView, StartOptions};
use beadmux_core::worktree::{branch_from_text, is_valid_branch_name};
use beadmux_core::{CoreError, EffortChoice, ModelChoice, session_name_for_bead};

use crate::brief;
use crate::context::{AgentCli, AppContext};

/// The pane size when the terminal size is not known.
const FALLBACK_SIZE: PaneSize = PaneSize {
    cols: 200,
    rows: 50,
};
/// The wait after a start before the check for an agent that exited at once.
const START_CHECK_DELAY: Duration = Duration::from_millis(500);
/// The number of output lines in the message for an agent that exited.
const LAST_LINES: usize = 20;

/// A pane size, written `COLSxROWS`, for example `200x50`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneSize {
    pub cols: u16,
    pub rows: u16,
}

impl PaneSize {
    /// The size of the terminal of the user, else 200x50.
    fn of_terminal() -> PaneSize {
        match crossterm::terminal::size() {
            Ok((cols, rows)) if cols > 0 && rows > 0 => PaneSize { cols, rows },
            _ => FALLBACK_SIZE,
        }
    }
}

impl FromStr for PaneSize {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = || format!("invalid size {text:?}: use COLSxROWS, for example 200x50");
        let (cols, rows) = text.split_once(['x', 'X']).ok_or_else(error)?;
        let cols: u16 = cols.trim().parse().map_err(|_| error())?;
        let rows: u16 = rows.trim().parse().map_err(|_| error())?;
        if cols == 0 || rows == 0 {
            return Err(error());
        }
        Ok(PaneSize { cols, rows })
    }
}

impl fmt::Display for PaneSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.cols, self.rows)
    }
}

/// What `bdm start` starts an agent on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartTarget {
    /// A bead id.
    Bead(String),
    /// The next ready bead.
    Next,
    /// A project session: the project root, without a bead.
    Project,
}

/// The arguments of `bdm start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartArgs {
    pub target: StartTarget,
    /// `Some(true)`: a new git worktree. `Some(false)`: the project root.
    /// `None`: the setting `agent.worktree` decides.
    pub worktree: Option<bool>,
    /// Start also when the bead, or the project root, has a live session.
    pub another: bool,
    pub size: Option<PaneSize>,
    /// The agent id. `None`: the setting `agent.default`.
    pub agent: Option<String>,
    /// Start a bead agent without the setting `agent.wrapper`.
    pub no_wrapper: bool,
    /// `None`: the setting `agents.<id>.model`.
    pub model: Option<ModelChoice>,
    /// `None`: the setting `agents.<id>.effort`.
    pub effort: Option<EffortChoice>,
    /// The branch of the worktree of a bead agent ([`parse_branch`]).
    /// `None`: the default branch `bead/<id>`.
    pub branch: Option<String>,
    /// Start a bead agent without its first prompt.
    pub no_prompt: bool,
}

/// Reads the value of `--branch`. A space becomes `-`, as in the start
/// window of the TUI. A branch that is not valid gives an error before the
/// claim of the bead.
pub fn parse_branch(text: &str) -> Result<String, CoreError> {
    let branch = branch_from_text(text.trim());
    if is_valid_branch_name(&branch) {
        Ok(branch)
    } else {
        Err(CoreError::InvalidBranch(text.to_owned()))
    }
}

/// `bdm start <bead>` starts an agent on a bead. `bdm start --next` starts
/// an agent on the first bead of `bd ready` that [`next_ready`] accepts.
/// Before the start, `bdm` reads and claims the bead for the prompt (see
/// [`crate::brief`]). `bdm start --project` starts a project session.
pub async fn start(ctx: &AppContext, args: &StartArgs) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    // `--agent` sets `agent.default`, so `tools.claude` is the state of
    // this agent.
    let id = &ctx.config.agent.default;
    let cli = AgentCli::of(&ctx.config, runtime.agents(), id)
        .ok_or_else(|| CoreError::UnknownAgent(id.clone()))?;
    if let Some(error) = cli.start_error(&ctx.tools.claude) {
        bail!(error);
    }
    let beads = ctx.beads.as_ref();
    if args.target != StartTarget::Project {
        // Before the claim, as the CLI check.
        runtime.check_bead_start(
            args.agent.as_deref(),
            args.model.as_ref(),
            args.effort.as_ref(),
        )?;
    }
    let (id, prepared) = match &args.target {
        StartTarget::Project => return start_project(runtime, args).await,
        StartTarget::Bead(bead) => {
            let detail = beads
                .show(&BeadId::new(bead))
                .await
                .with_context(|| format!("cannot read bead {bead}"))?;
            let id = detail.id.as_str().to_owned();
            (id, brief::prepare_detail(beads, &detail).await)
        }
        StartTarget::Next => {
            let ready = beads.ready().await.context("cannot read the ready beads")?;
            let bead = next_ready(&ready, |id| has_live_session(runtime, id)).context(
                "no ready bead to start: each ready bead is an epic, has an assignee \
                     or has a live agent session",
            )?;
            println!("Next ready bead: {} {}", bead.id.as_str(), bead.title);
            let id = bead.id.as_str().to_owned();
            (id, brief::prepare(beads, &bead.id, &bead.title).await)
        }
    };
    for warning in &prepared.warnings {
        eprintln!("warning: {warning}");
    }
    let size = args.size.unwrap_or_else(PaneSize::of_terminal);
    let options = StartOptions {
        size: (size.cols, size.rows),
        worktree: args.worktree,
        allow_more: args.another,
        agent: args.agent.clone(),
        no_wrapper: args.no_wrapper,
        branch: args.branch.clone(),
        no_prompt: args.no_prompt,
        model: args.model.clone(),
        effort: args.effort.clone(),
    };
    let started = runtime
        .start_agent_with(&id, &prepared.brief, options)
        .await?;
    let view = started.view;
    if let Some(warning) = started.warning {
        eprintln!("warning: {warning}");
    }
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    println!(
        "Started agent session {} on bead {} with {} ({size}).",
        view.session.name, view.session.bead_id, view.session.agent
    );
    if let Some(tree) = &view.session.worktree {
        println!("Worktree: {} (branch {})", tree.path.display(), tree.branch);
    }
    println!("Attach with: bdm attach {}", view.session.name);
    Ok(ExitCode::SUCCESS)
}

/// `bdm start --project`: an agent in the project root, without a bead.
async fn start_project(runtime: &Runtime, args: &StartArgs) -> anyhow::Result<ExitCode> {
    let size = args.size.unwrap_or_else(PaneSize::of_terminal);
    let options = StartOptions {
        size: (size.cols, size.rows),
        worktree: None,
        allow_more: args.another,
        agent: args.agent.clone(),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        model: args.model.clone(),
        effort: args.effort.clone(),
    };
    let view = runtime.start_project_session_with(options).await?;
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    println!(
        "Started project session {} with {} in {} ({size}).",
        view.session.name,
        view.session.agent,
        view.session.workdir.display()
    );
    println!("Attach with: bdm attach {}", view.session.name);
    Ok(ExitCode::SUCCESS)
}

/// Where a session works, for a message: `on bead <id>`, `in the project
/// root` for a project session, or `on the pull request #<n>` for a review
/// session.
fn place(view: &SessionView) -> String {
    match &view.session.review {
        Some(review) => format!("on the pull request #{}", review.number),
        None if view.session.is_project() => "in the project root".to_owned(),
        None => format!("on bead {}", view.session.bead_id),
    }
}

/// The first ready bead, in the order of `bd ready`, that is not an epic,
/// has no assignee and has no live session. `bd ready` also gives epics and
/// beads with an assignee, but the agent cannot claim a bead that has a
/// different assignee.
fn next_ready(ready: &[Bead], has_live: impl Fn(&str) -> bool) -> Option<&Bead> {
    ready.iter().find(|bead| {
        bead.issue_type != "epic"
            && bead.assignee.as_deref().is_none_or(str::is_empty)
            && !has_live(bead.id.as_str())
    })
}

fn has_live_session(runtime: &Runtime, bead_id: &str) -> bool {
    runtime
        .bead_sessions(bead_id)
        .iter()
        .any(SessionView::is_live)
}

/// `bdm attach <bead|session>`: runs `tmux attach` with the terminal of the
/// user and returns its exit status.
pub async fn attach(ctx: &AppContext, target: &str) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Live)?;
    if !view.is_live() {
        bail!(
            "the agent session {} exited. Run `bdm resume {}` to start it again",
            view.session.name,
            view.session.name
        );
    }
    let mut command = tokio::process::Command::from(runtime.attach_command(&view.session.name));
    let status = command.status().await.context("cannot run tmux attach")?;
    Ok(exit_code(status.code()))
}

/// `bdm stop <bead|session>`.
pub async fn stop(ctx: &AppContext, target: &str) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Live)?;
    let was_live = view.is_live();
    runtime.stop_agent(&view.session.name).await?;
    if was_live {
        println!(
            "Stopped agent session {} {}.",
            view.session.name,
            place(&view)
        );
    } else {
        println!("The agent session {} exited before.", view.session.name);
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdm resume <bead|session>`.
pub async fn resume(
    ctx: &AppContext,
    target: &str,
    size: Option<PaneSize>,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Exited)?;
    let size = size.unwrap_or_else(PaneSize::of_terminal);
    let view = runtime
        .resume_agent(&view.session.name, (size.cols, size.rows))
        .await?;
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    println!(
        "Resumed agent session {} {} ({size}).",
        view.session.name,
        place(&view)
    );
    Ok(ExitCode::SUCCESS)
}

/// `bdm remove <bead|session>`: removes the worktree and the record of an
/// exited session after a confirmation, and with `delete_branch` also its
/// branch.
pub async fn remove(
    ctx: &AppContext,
    target: &str,
    delete_branch: bool,
    yes: bool,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Exited)?;
    let name = view.session.name.clone();
    if view.is_live() {
        bail!("the agent session {name} runs. Stop it with `bdm stop {name}` first");
    }
    let Some(tree) = view.session.worktree.clone() else {
        return forget(runtime, &view, delete_branch, yes).await;
    };
    println!("Agent session: {name} {}", place(&view));
    println!("Worktree: {}", tree.path.display());
    if tree.branch.is_empty() {
        println!("Branch: none (the worktree of a review is detached)");
    } else if delete_branch {
        println!("Branch: {} (git branch -d deletes it)", tree.branch);
    } else {
        println!("Branch: {} (stays)", tree.branch);
    }
    if !yes && !confirm(&format!("Remove the worktree and the record of {name}?")).await? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    let removed = runtime
        .remove_worktree(&name, delete_branch)
        .await
        .with_context(|| format!("cannot remove the worktree of {name}"))?;
    println!("Removed the worktree and the record of {name}.");
    match removed.terminals {
        0 => {}
        1 => println!("Stopped the terminal in the worktree."),
        n => println!("Stopped the {n} terminals in the worktree."),
    }
    let branch = &removed.worktree.branch;
    match removed.branch {
        BranchOutcome::Kept => {
            println!("The branch {branch} stays. Delete it with `git branch -d {branch}`.");
        }
        BranchOutcome::Deleted => println!("Deleted the branch {branch}."),
        BranchOutcome::NotDeleted(error) => {
            eprintln!("bdm: the branch {branch} stays: {error}");
            return Ok(ExitCode::FAILURE);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdm remove` for an exited session without a worktree: removes only its
/// record, after a confirmation. Such a session has no branch to delete.
async fn forget(
    runtime: &Runtime,
    view: &SessionView,
    delete_branch: bool,
    yes: bool,
) -> anyhow::Result<ExitCode> {
    let name = &view.session.name;
    println!("Agent session: {name} {}", place(view));
    println!(
        "Worktree: none (the agent ran in {})",
        view.session.workdir.display()
    );
    if delete_branch {
        println!("Branch: none (--delete-branch has no effect)");
    }
    if !yes && !confirm(&format!("Remove the record of {name}?")).await? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    runtime
        .forget_session(name)
        .await
        .with_context(|| format!("cannot remove the record of {name}"))?;
    println!("Removed the record of {name}.");
    Ok(ExitCode::SUCCESS)
}

/// Asks a yes or no question on the terminal. Without a terminal, gives an
/// error that asks for `--yes`.
async fn confirm(question: &str) -> anyhow::Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!(
            "stdin is not a terminal, so bdm cannot ask. Give --yes to remove without a question"
        );
    }
    let question = format!("{question} [y/N] ");
    let answer = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        let mut stdout = std::io::stdout();
        stdout.write_all(question.as_bytes())?;
        stdout.flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok(line)
    })
    .await
    .context("the question stopped")?
    .context("cannot read the answer")?;
    Ok(is_yes(&answer))
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

/// The kind of session that a command needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// `attach` and `stop`.
    Live,
    /// `resume` and `remove`.
    Exited,
}

/// Finds a session by session name or bead id.
fn resolve(runtime: &Runtime, target: &str, want: Want) -> anyhow::Result<SessionView> {
    let found = runtime
        .find_session(target)
        .filter(|view| view.session.name == target);
    if let Some(view) = found {
        return Ok(view);
    }
    let sessions = runtime.bead_sessions(target);
    if sessions.is_empty() {
        return runtime
            .find_session(&session_name_for_bead(target))
            .with_context(|| {
                format!("no agent session for {target}. Run `bdm ls` to see the sessions")
            });
    }
    Ok(pick(target, sessions, want)?)
}

/// Picks the session of a bead that a command needs. More than one match
/// is an error that names the sessions. Without a match, the newest session
/// comes back, so the command can tell why it cannot run.
fn pick(
    bead_id: &str,
    mut sessions: Vec<SessionView>,
    want: Want,
) -> Result<SessionView, CoreError> {
    let wanted: Vec<&SessionView> = sessions
        .iter()
        .filter(|view| view.is_live() == (want == Want::Live))
        .collect();
    match wanted.as_slice() {
        [one] => Ok((*one).clone()),
        [] if !sessions.is_empty() => Ok(sessions.swap_remove(0)),
        [] => Err(CoreError::UnknownSession(bead_id.to_owned())),
        many => Err(CoreError::AmbiguousSession {
            bead_id: bead_id.to_owned(),
            names: many.iter().map(|view| view.session.name.clone()).collect(),
        }),
    }
}

/// Waits a short time and reports an agent that exited at once, with its
/// last output. Returns the exit code of the command in that case.
async fn check_started(runtime: &Runtime, name: &str) -> anyhow::Result<Option<ExitCode>> {
    tokio::time::sleep(START_CHECK_DELAY).await;
    runtime.refresh().await?;
    let Some(view) = runtime.find_session(name) else {
        return Ok(None);
    };
    if view.is_live() {
        return Ok(None);
    }
    let output = runtime
        .capture(
            name,
            CaptureRequest {
                ansi: false,
                scrollback: 200,
            },
        )
        .await
        .unwrap_or_default();
    eprintln!("bdm: the agent in {name} exited at once: {}", view.status);
    let last = last_lines(&output, LAST_LINES);
    if !last.is_empty() {
        eprintln!("Last output:\n{last}");
    }
    Ok(Some(ExitCode::FAILURE))
}

/// The last `count` lines that are not empty.
fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

fn exit_code(code: Option<i32>) -> ExitCode {
    match code.map(u8::try_from) {
        Some(Ok(code)) => ExitCode::from(code),
        _ => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_core::{AgentSession, AgentStatus};
    use chrono::{TimeZone, Utc};

    #[test]
    fn a_branch_changes_a_space_and_needs_a_prefix() {
        assert_eq!(parse_branch("bug/abc-123").unwrap(), "bug/abc-123");
        assert_eq!(
            parse_branch(" bug/fix the login ").unwrap(),
            "bug/fix-the-login"
        );
        for bad in ["", " ", "main", "fix the login", "a/b/c", "bug/a~1"] {
            assert!(
                matches!(parse_branch(bad), Err(CoreError::InvalidBranch(text)) if text == bad),
                "{bad:?}"
            );
        }
    }

    fn view(name: &str, status: AgentStatus, minute: u32) -> SessionView {
        let created_at = Utc.with_ymd_and_hms(2026, 12, 4, 10, minute, 0).unwrap();
        SessionView {
            session: AgentSession {
                name: name.to_owned(),
                bead_id: "x.1".to_owned(),
                agent: "claude".to_owned(),
                workdir: "/repo".into(),
                agent_session_id: None,
                created_at,
                resumed_at: None,
                ended_at: None,
                exit_code: None,
                review: None,
                worktree: None,
                wrapper: Some(Vec::new()),
                sandbox: None,
                model: None,
                effort: None,
                custom_name: None,
            },
            status,
            attached: false,
            last_activity: created_at,
            worktree_state: None,
            pane_title: None,
        }
    }

    fn names(result: Result<SessionView, CoreError>) -> Result<String, Vec<String>> {
        match result {
            Ok(view) => Ok(view.session.name),
            Err(CoreError::AmbiguousSession { names, .. }) => Err(names),
            Err(other) => panic!("{other:?}"),
        }
    }

    const EXITED: AgentStatus = AgentStatus::Exited { code: Some(0) };

    #[test]
    fn a_bead_with_many_live_sessions_needs_a_session_name() {
        let sessions = vec![
            view("bdm-x_1", AgentStatus::Running, 1),
            view("bdm-x_1-2", AgentStatus::Idle, 2),
            view("bdm-x_1-3", EXITED, 3),
        ];
        assert_eq!(
            names(pick("x.1", sessions.clone(), Want::Live)),
            Err(vec!["bdm-x_1".to_owned(), "bdm-x_1-2".to_owned()])
        );
        assert_eq!(
            names(pick("x.1", sessions, Want::Exited)),
            Ok("bdm-x_1-3".to_owned())
        );
        let err = CoreError::AmbiguousSession {
            bead_id: "x.1".to_owned(),
            names: vec!["bdm-x_1".to_owned(), "bdm-x_1-2".to_owned()],
        };
        assert!(err.to_string().contains("(bdm-x_1, bdm-x_1-2)"), "{err}");
    }

    #[test]
    fn without_a_match_the_first_session_comes_back() {
        let live = vec![view("bdm-x_1", AgentStatus::Running, 1)];
        assert_eq!(
            names(pick("x.1", live.clone(), Want::Live)),
            Ok("bdm-x_1".to_owned())
        );
        assert_eq!(
            names(pick("x.1", live, Want::Exited)),
            Ok("bdm-x_1".to_owned())
        );
        let exited = vec![view("bdm-x_1-2", EXITED, 2), view("bdm-x_1", EXITED, 1)];
        assert_eq!(
            names(pick("x.1", exited.clone(), Want::Live)),
            Ok("bdm-x_1-2".to_owned())
        );
        assert_eq!(
            names(pick("x.1", exited, Want::Exited)),
            Err(vec!["bdm-x_1-2".to_owned(), "bdm-x_1".to_owned()])
        );
        assert!(matches!(
            pick("x.1", Vec::new(), Want::Live),
            Err(CoreError::UnknownSession(_))
        ));
    }

    #[test]
    fn next_ready_skips_live_sessions_epics_and_assigned_beads() {
        let bead = |id: &str, kind: &str, assignee: Option<&str>| -> Bead {
            serde_json::from_value(serde_json::json!({
                "id": id, "title": format!("title {id}"), "status": "open",
                "priority": 2, "issue_type": kind, "assignee": assignee,
                "created_at": "2026-12-04T10:00:00Z", "updated_at": "2026-12-04T10:00:00Z"
            }))
            .unwrap()
        };
        let ready = vec![
            bead("a.1", "task", None),
            bead("a", "epic", None),
            bead("a.2", "bug", Some("alice")),
            bead("a.3", "task", Some("")),
            bead("a.4", "feature", None),
        ];
        let next = |live: &[&str]| {
            next_ready(&ready, |id| live.contains(&id)).map(|bead| bead.id.as_str().to_owned())
        };
        assert_eq!(next(&[]).as_deref(), Some("a.1"));
        assert_eq!(next(&["a.1"]).as_deref(), Some("a.3"));
        assert_eq!(next(&["a.1", "a.3"]).as_deref(), Some("a.4"));
        assert_eq!(next(&["a.1", "a.3", "a.4"]), None);
        assert!(next_ready(&[], |_| false).is_none());
    }

    #[test]
    fn sizes_parse_and_print() {
        assert_eq!(
            "200x50".parse::<PaneSize>(),
            Ok(PaneSize {
                cols: 200,
                rows: 50
            })
        );
        assert_eq!(
            "80X24".parse::<PaneSize>().map(|s| s.to_string()),
            Ok("80x24".to_owned())
        );
        for bad in ["", "200", "x50", "0x10", "10x0", "-1x5", "70000x10", "axb"] {
            assert!(bad.parse::<PaneSize>().is_err(), "{bad}");
        }
    }

    #[test]
    fn only_y_and_yes_confirm() {
        for answer in ["y\n", "Y", " yes \n", "YES"] {
            assert!(is_yes(answer), "{answer:?}");
        }
        for answer in ["", "\n", "n", "no", "yep", "y es"] {
            assert!(!is_yes(answer), "{answer:?}");
        }
    }

    #[test]
    fn last_lines_skips_empty_lines() {
        let text = "a\n\nb\nc  \n\n\n";
        assert_eq!(last_lines(text, 2), "b\nc");
        assert_eq!(last_lines(text, 10), "a\nb\nc");
        assert_eq!(last_lines("", 3), "");
    }

    #[test]
    fn exit_codes_map_to_process_codes() {
        assert_eq!(exit_code(Some(0)), ExitCode::from(0));
        assert_eq!(exit_code(Some(3)), ExitCode::from(3));
        assert_eq!(exit_code(None), ExitCode::FAILURE);
        assert_eq!(exit_code(Some(-1)), ExitCode::FAILURE);
    }
}
