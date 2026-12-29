//! The project summary: the Details view of the project section
//! (ARCHITECTURE 9.7). `update` uses it to limit the scroll, and the view
//! draws it. The summary is read-only.

use std::path::{Path, PathBuf};

use beadmux_core::expected::PathState;
use beadmux_core::project_git::{DiffStat, GitStatus, ListedWorktree};
use beadmux_core::runtime::SessionView;
use beadmux_core::{AgentStatus, LockState, ProjectGit, WorktreeState};
use ratatui::style::Style;
use ratatui::text::Span;

use super::app::App;
use super::text::{self, DocLine};
use super::theme;
use crate::context::ToolState;

/// The width of the name column of a field.
const NAME_WIDTH: usize = 10;

/// The statuses that the Agents section always counts. It counts the
/// other statuses only when a session has them.
const COUNTED: [AgentStatus; 4] = [
    AgentStatus::Running,
    AgentStatus::Waiting,
    AgentStatus::Idle,
    AgentStatus::Exited { code: None },
];

/// The lines of the project summary.
pub fn document(app: &App) -> Vec<DocLine> {
    let mut out = Vec::new();
    paths(&mut out, app);
    let git = app.summary.data.as_ref();
    git_section(&mut out, app, git);
    agents(&mut out, app);
    sandboxes(&mut out, app);
    worktrees(&mut out, app, git);
    out
}

fn heading(out: &mut Vec<DocLine>, title: &str) {
    if !out.is_empty() {
        out.push(DocLine::blank());
    }
    out.push(DocLine::new(vec![Span::styled(
        title.to_owned(),
        theme::heading(),
    )]));
}

/// A line with a name column, for example `root      ~/demo`.
fn field(name: &str, mut value: Vec<Span<'static>>) -> DocLine {
    let column = NAME_WIDTH.max(text::width(name) + 1);
    let mut spans = vec![Span::styled(text::pad(name, column), theme::faint())];
    spans.append(&mut value);
    DocLine::new(spans).indented(column)
}

fn dim_line(text: &str) -> DocLine {
    DocLine::new(vec![Span::styled(text.to_owned(), theme::dim())])
}

fn error_span(text: String) -> Span<'static> {
    Span::styled(text, theme::error())
}

fn sep() -> Span<'static> {
    Span::styled(" · ", theme::faint())
}

/// A count in the work style, or in the dim style when it is 0.
fn count(value: u32, what: &str) -> Span<'static> {
    let style = if value > 0 {
        theme::work()
    } else {
        theme::dim()
    };
    Span::styled(format!("{value} {what}"), style)
}

/// The text with spaces in place of the control characters.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A path with `~` for the home directory. Control characters become
/// spaces.
pub fn home_path(path: &Path, home: Option<&Path>) -> String {
    let home = home.filter(|home| home.parent().is_some());
    let shown = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    };
    clean(&shown)
}

/// The argv elements of a command, with a space between them. An element
/// that is empty or that has a character other than a letter, a digit or
/// one of `-_./:=@%+,~` gets single quotes, as in a shell. Control
/// characters become spaces.
fn argv_text(argv: &[String]) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_./:=@%+,~".contains(c);
    argv.iter()
        .map(|arg| {
            let arg = clean(arg);
            if !arg.is_empty() && arg.chars().all(plain) {
                arg
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The spans of `items` with a separator between them.
fn list(items: impl IntoIterator<Item = String>) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for item in items {
        if !spans.is_empty() {
            spans.push(sep());
        }
        spans.push(Span::raw(item));
    }
    spans
}

/// The Path section: the project root, the beads workspace and the beads
/// backend.
fn paths(out: &mut Vec<DocLine>, app: &App) {
    heading(out, "Path");
    let home = app.project.home.as_deref();
    let path = |p: &Path| vec![Span::raw(home_path(p, home))];
    out.push(field("root", path(&app.project.root)));
    out.push(field("beads", path(&app.project.workspace)));
    let mut backend = vec![Span::raw(app.project.backend.clone())];
    if let ToolState::Ok(version) = &app.tools.bd {
        backend.extend([sep(), Span::styled(format!("bd {version}"), theme::dim())]);
    }
    out.push(field("backend", backend));
}

/// The line for git data that is not there: it loads, or git failed.
fn missing_git(out: &mut Vec<DocLine>, git: Option<&Result<std::sync::Arc<ProjectGit>, String>>) {
    match git {
        Some(Err(error)) => out.push(DocLine::new(vec![error_span(format!(
            "Cannot read the git data: {error}"
        ))])),
        _ => out.push(DocLine::new(vec![Span::styled(
            "Loading the git data…",
            theme::faint(),
        )])),
    }
}

/// The Git section. A git error shows in the line of its part.
fn git_section(
    out: &mut Vec<DocLine>,
    app: &App,
    git: Option<&Result<std::sync::Arc<ProjectGit>, String>>,
) {
    heading(out, "Git");
    let Some(Ok(git)) = git else {
        missing_git(out, git);
        return;
    };
    let home = app.project.home.as_deref();
    out.push(field(
        "top level",
        vec![Span::raw(home_path(&git.toplevel, home))],
    ));
    match &git.remotes {
        Ok(remotes) if remotes.is_empty() => {
            out.push(field("remote", vec![Span::styled("none", theme::dim())]));
        }
        Ok(remotes) => {
            for remote in remotes {
                out.push(field(&remote.name, vec![Span::raw(remote.url.clone())]));
            }
        }
        Err(error) => out.push(field(
            "remote",
            vec![error_span(format!("Cannot read the remotes: {error}"))],
        )),
    }
    match &git.status {
        Ok(status) => branch_lines(out, status),
        Err(error) => out.push(field(
            "branch",
            vec![error_span(format!("Cannot read git status: {error}"))],
        )),
    }
    out.push(field(
        "commit",
        match &git.last_commit {
            Ok(commit) => vec![
                Span::styled(commit.hash.clone(), theme::accent()),
                Span::raw(format!(" {}", commit.subject)),
            ],
            Err(error) => vec![error_span(format!("Cannot read the last commit: {error}"))],
        },
    ));
    out.push(field(
        "lines",
        match &git.diff {
            Ok(diff) => diff_spans(*diff),
            Err(error) => vec![error_span(format!("Cannot read git diff: {error}"))],
        },
    ));
}

/// The branch, the upstream and the files with changes.
fn branch_lines(out: &mut Vec<DocLine>, status: &GitStatus) {
    out.push(field(
        "branch",
        vec![match &status.branch {
            Some(branch) => Span::styled(branch.clone(), theme::accent()),
            None => Span::styled("detached HEAD", theme::dim()),
        }],
    ));
    let upstream = match (&status.upstream, status.ahead_behind) {
        (None, _) => vec![Span::styled("none", theme::dim())],
        (Some(upstream), None) => vec![
            Span::raw(upstream.clone()),
            sep(),
            Span::styled("gone", theme::work()),
        ],
        (Some(upstream), Some((ahead, behind))) => vec![
            Span::raw(upstream.clone()),
            sep(),
            count(ahead, "ahead"),
            sep(),
            count(behind, "behind"),
        ],
    };
    out.push(field("upstream", upstream));
    out.push(field(
        "files",
        vec![
            count(status.changed, "changed"),
            sep(),
            count(status.staged, "staged"),
            sep(),
            count(status.untracked, "untracked"),
        ],
    ));
}

/// The changed lines: `+12 −3 in 2 files`.
fn diff_spans(diff: DiffStat) -> Vec<Span<'static>> {
    let files = if diff.files == 1 { "file" } else { "files" };
    vec![
        Span::styled(
            format!("+{}", diff.insertions),
            Style::new().fg(theme::GREEN),
        ),
        Span::raw(" "),
        Span::styled(format!("−{}", diff.deletions), theme::error()),
        Span::styled(format!(" in {} {files}", diff.files), theme::dim()),
    ]
}

/// The Agents section: the number of sessions for each status, then one
/// line for each live session, the most urgent first.
fn agents(out: &mut Vec<DocLine>, app: &App) {
    heading(out, "Agents");
    let sessions = app.sessions.as_ref();
    if sessions.is_empty() {
        out.push(dim_line("No agent sessions."));
        return;
    }
    let kind = |status: AgentStatus| status.label();
    let mut statuses: Vec<AgentStatus> = COUNTED.to_vec();
    for status in [AgentStatus::Starting, AgentStatus::Unknown] {
        if sessions.iter().any(|view| view.status == status) {
            statuses.push(status);
        }
    }
    let mut counts = Vec::new();
    for status in statuses {
        let n = sessions
            .iter()
            .filter(|view| kind(view.status) == kind(status))
            .count();
        if !counts.is_empty() {
            counts.push(sep());
        }
        let style = if n > 0 {
            theme::agent(status)
        } else {
            theme::dim()
        };
        counts.push(Span::styled(
            format!("{} {n} {}", status.glyph(), status.label()),
            style,
        ));
    }
    out.push(DocLine::new(counts));
    let live = live_sessions(app);
    let label_width = column_width(&live, &row_label);
    let agent_width = column_width(&live, &|view| view.session.agent.clone());
    let status_width = column_width(&live, &|view| view.status.to_string());
    for view in live {
        out.push(DocLine::new(vec![
            Span::styled(
                format!("{} ", view.status.glyph()),
                theme::agent(view.status),
            ),
            Span::raw(text::pad(&row_label(view), label_width + 2)),
            Span::styled(
                text::pad(&view.session.agent, agent_width + 2),
                theme::dim(),
            ),
            Span::styled(
                text::pad(&view.status.to_string(), status_width + 2),
                theme::agent(view.status),
            ),
            Span::styled(app.activity_age(view), theme::faint()),
        ]));
    }
}

/// The live sessions, the most urgent first, then by their row label.
fn live_sessions(app: &App) -> Vec<&SessionView> {
    let mut live: Vec<&SessionView> = app.sessions.iter().filter(|view| view.is_live()).collect();
    live.sort_by(|a, b| {
        let (a_urgency, b_urgency) = (a.status.urgency(), b.status.urgency());
        b_urgency
            .cmp(&a_urgency)
            .then_with(|| row_label(a).cmp(&row_label(b)))
    });
    live
}

/// The width of the widest text that `f` gives for `views`.
fn column_width(views: &[&SessionView], f: &dyn Fn(&SessionView) -> String) -> usize {
    views
        .iter()
        .map(|view| text::width(&f(view)))
        .max()
        .unwrap_or(0)
}

/// The Sandboxes section (ARCHITECTURE 8.13, 8.18): the sandbox setting of
/// this process, the extra paths, domains, variables, sockets and ports
/// of the sandbox, and the wrapper. Then one line for each live session,
/// in the order of the Agents section: the sandbox of its start or its
/// last resume, and its wrapper.
fn sandboxes(out: &mut Vec<DocLine>, app: &App) {
    heading(out, "Sandboxes");
    let agent = &app.project.agent;
    let home = app.project.home.as_deref();
    if agent.sandbox {
        out.push(field(
            "sandbox",
            vec![Span::raw("on for bead and review sessions")],
        ));
        let paths = |paths: &[PathBuf]| list(paths.iter().map(|path| home_path(path, home)));
        let names = |names: &[String]| list(names.iter().map(|name| clean(name)));
        let extras = [
            ("write", paths(&agent.sandbox_write)),
            ("read", paths(&agent.sandbox_read)),
            ("domains", names(&agent.sandbox_domains)),
            ("env", names(&agent.sandbox_env)),
            ("sockets", paths(&agent.sandbox_sockets)),
        ];
        for (name, value) in extras {
            if !value.is_empty() {
                out.push(field(name, value));
            }
        }
        if agent.sandbox_local_ports {
            out.push(field(
                "ports",
                vec![Span::styled("all local ports", theme::work())],
            ));
        }
    } else {
        out.push(field(
            "sandbox",
            vec![
                Span::styled("off", theme::work()),
                sep(),
                Span::styled("agent.sandbox = false or --no-sandbox", theme::dim()),
            ],
        ));
    }
    let wrapper = if agent.wrapper.is_empty() {
        vec![Span::styled("none", theme::dim())]
    } else {
        let mut spans = vec![Span::raw(argv_text(&agent.wrapper))];
        if let Some(bdm) = &agent.wrapper_bdm {
            spans.extend([
                sep(),
                Span::styled(format!("bdm {}", home_path(bdm, home)), theme::dim()),
            ]);
        }
        spans
    };
    out.push(field("wrapper", wrapper));
    let live = live_sessions(app);
    if live.is_empty() {
        out.push(dim_line("No live sessions."));
        return;
    }
    let label_width = column_width(&live, &row_label);
    let agent_width = column_width(&live, &|view| view.session.agent.clone());
    for view in live {
        let session = &view.session;
        let mut spans = vec![
            Span::raw(text::pad(&row_label(view), label_width + 2)),
            Span::styled(text::pad(&session.agent, agent_width + 2), theme::dim()),
            match session.sandbox {
                // Not the sandbox of a bead session, but the lock (8.29).
                _ if session.is_project() => lock_state(session.root_lock),
                Some(true) => Span::raw("sandbox"),
                Some(false) => Span::styled("no sandbox", theme::work()),
                None => Span::styled("sandbox unknown", theme::faint()),
            },
        ];
        match &session.wrapper {
            Some(wrapper) if !wrapper.is_empty() => spans.extend([
                sep(),
                Span::styled(format!("wrapper {}", argv_text(wrapper)), theme::dim()),
            ]),
            // A project session never has a wrapper.
            None if !session.is_project() => {
                spans.extend([sep(), Span::styled("wrapper unknown", theme::faint())])
            }
            _ => {}
        }
        out.push(DocLine::new(spans).indented(label_width + agent_width + 4));
    }
}

/// The lock of the project root of a project session (ARCHITECTURE 8.29):
/// `locked`, `unlocked`, or `no limit` for a session without this record.
pub fn lock_state(state: Option<LockState>) -> Span<'static> {
    let style = match state {
        Some(LockState::Locked) => theme::dim(),
        Some(LockState::Unlocked) | None => theme::work(),
    };
    Span::styled(LockState::label(state), style)
}

/// The row of a session in the Agents section: the custom name, else the
/// bead id, `project root`, `review #7` for a review session of a pull
/// request, `review <branch>` for a branch review session, or
/// `checks <run>` for a validation session.
fn row_label(view: &SessionView) -> String {
    let session = &view.session;
    if let Some(name) = &session.custom_name {
        return name.clone();
    }
    match (&session.review, &session.branch_review) {
        (Some(review), _) => format!("review #{}", review.number),
        (None, Some(review)) => format!("review {}", review.branch),
        (None, None) if session.is_project() => "project root".to_owned(),
        (None, None) => match &session.validation {
            Some(validation) => format!("checks {}", validation.run),
            None => session.bead_id.clone(),
        },
    }
}

/// The Worktrees section: the worktree directory, then one line for each
/// worktree in it: the name, the branch, the session and the git state.
fn worktrees(
    out: &mut Vec<DocLine>,
    app: &App,
    git: Option<&Result<std::sync::Arc<ProjectGit>, String>>,
) {
    heading(out, "Worktrees");
    let Some(Ok(git)) = git else {
        missing_git(out, git);
        return;
    };
    let home = app.project.home.as_deref();
    out.push(field(
        "directory",
        vec![Span::raw(home_path(&git.worktree_dir, home))],
    ));
    let list = match &git.worktrees {
        Ok(list) if list.is_empty() => {
            out.push(dim_line("No worktrees."));
            return;
        }
        Ok(list) => list,
        Err(error) => {
            out.push(DocLine::new(vec![error_span(format!(
                "Cannot list the worktrees: {error}"
            ))]));
            return;
        }
    };
    let name_width = list.iter().map(|w| text::width(&w.name)).max().unwrap_or(0);
    let branch_width = list
        .iter()
        .map(|w| text::width(branch_of(w)))
        .max()
        .unwrap_or(0);
    let session_width = text::width("no session");
    for entry in list {
        let (session, style) = session_of(app, entry);
        let mut spans = vec![
            Span::raw(text::pad(&entry.name, name_width + 2)),
            Span::styled(text::pad(branch_of(entry), branch_width + 2), theme::dim()),
            Span::styled(text::pad(session, session_width + 2), style),
        ];
        let mut state = git_state(Some(&entry.state));
        if state.is_empty() {
            state.push(Span::styled("clean", theme::dim()));
        }
        for (i, part) in state.into_iter().enumerate() {
            if i > 0 {
                spans.push(sep());
            }
            spans.push(part);
        }
        out.push(DocLine::new(spans).indented(name_width + 2));
    }
}

fn branch_of(entry: &ListedWorktree) -> &str {
    entry.branch.as_deref().unwrap_or("detached HEAD")
}

/// `live`, `exited` or `no session`: the session that has the worktree.
fn session_of(app: &App, entry: &ListedWorktree) -> (&'static str, Style) {
    let session = app
        .sessions
        .iter()
        .find(|view| view.session.name == entry.name && view.session.worktree.is_some());
    match session {
        Some(view) if view.is_live() => ("live", theme::agent(view.status)),
        Some(_) => ("exited", theme::dim()),
        None => ("no session", theme::faint()),
    }
}

/// The git state of a worktree: `3 changed` and `2 not in main`. A clean
/// and merged worktree, and a worktree before its first check, give
/// nothing.
pub fn git_state(state: Option<&WorktreeState>) -> Vec<Span<'static>> {
    let counts = match state {
        None => return Vec::new(),
        Some(WorktreeState::Unknown) => {
            return vec![Span::styled("git state unknown", theme::faint())];
        }
        Some(WorktreeState::Known(counts)) => counts,
    };
    let mut parts = Vec::new();
    if counts.uncommitted() > 0 {
        parts.push(Span::styled(
            format!("{} changed", counts.uncommitted()),
            theme::work(),
        ));
    }
    if counts.unmerged_commits > 0 {
        parts.push(Span::styled(
            format!("{} not in {}", counts.unmerged_commits, counts.base),
            theme::work(),
        ));
    }
    parts
}

/// The state of the expected paths of a session (ARCHITECTURE 8.26): `2
/// outside`, or `paths unknown` after a comparison that failed. Before the
/// first check, and with an unknown git state, it gives nothing.
pub fn path_state(view: &SessionView) -> Option<Span<'static>> {
    match view.path_state() {
        PathState::Outside(paths) => Some(Span::styled(
            format!("{} outside", paths.len()),
            theme::error(),
        )),
        PathState::Unknown if matches!(view.worktree_state, Some(WorktreeState::Known(_))) => {
            Some(Span::styled("paths unknown", theme::work()))
        }
        PathState::NotSet | PathState::Inside | PathState::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::tui::app::{Msg, update};
    use crate::tui::testutil::{loaded, press, session};

    /// The text of the summary lines, without the styles.
    fn text_of(app: &App) -> Vec<String> {
        document(app)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    fn summary_with(git: Result<Arc<ProjectGit>, String>) -> Vec<String> {
        let mut app = loaded(110, 20);
        press(&mut app, 'g');
        update(&mut app, Msg::SummaryLoaded(git));
        text_of(&app)
    }

    fn has(lines: &[String], text: &str) -> bool {
        lines.iter().any(|line| line.contains(text))
    }

    #[test]
    fn a_git_error_is_a_line_of_its_part_and_the_other_sections_stay() {
        let git = ProjectGit {
            toplevel: PathBuf::from("/home/test/demo"),
            remotes: Ok(Vec::new()),
            status: Ok(GitStatus {
                branch: Some("main".to_owned()),
                ..GitStatus::default()
            }),
            last_commit: Err("git log failed: bad default revision 'HEAD'".to_owned()),
            diff: Err("git diff failed: bad revision 'HEAD'".to_owned()),
            worktree_dir: PathBuf::from("/home/test/demo/.bdm/worktrees"),
            worktrees: Err("git worktree list timed out".to_owned()),
        };
        let lines = summary_with(Ok(Arc::new(git)));
        for text in [
            "top level ~/demo",
            "remote    none",
            "branch    main",
            "upstream  none",
            "commit    Cannot read the last commit: git log failed",
            "lines     Cannot read git diff: git diff failed",
            "Agents",
            "● 1 Running · ◆ 1 Waiting · ○ 0 Idle · ✕ 0 Exited",
            "sandbox   on for bead and review sessions",
            "directory ~/demo/.bdm/worktrees",
            "Cannot list the worktrees: git worktree list timed out",
        ] {
            assert!(has(&lines, text), "{text} is not in {lines:#?}");
        }
    }

    #[test]
    fn without_a_repository_the_git_sections_show_the_error() {
        let lines = summary_with(Err("/home/test/demo is not in a git repository".to_owned()));
        let error = "Cannot read the git data: /home/test/demo is not in a git repository";
        assert_eq!(lines.iter().filter(|line| *line == error).count(), 2);
        for text in ["root      ~/demo", "Agents", "Sandboxes", "Worktrees"] {
            assert!(has(&lines, text), "{text} is not in {lines:#?}");
        }
    }

    #[test]
    fn the_git_sections_show_a_line_while_the_data_loads() {
        let mut app = loaded(110, 20);
        press(&mut app, 'g');
        let lines = text_of(&app);
        let loading = lines.iter().filter(|line| *line == "Loading the git data…");
        assert_eq!(loading.count(), 2);
    }

    /// The lines of the Sandboxes section, without the heading.
    fn sandbox_lines(app: &App) -> Vec<String> {
        let lines = text_of(app);
        let start = lines.iter().position(|line| line == "Sandboxes").unwrap() + 1;
        let end = lines.iter().position(|line| line == "Worktrees").unwrap() - 1;
        lines[start..end].to_vec()
    }

    #[test]
    fn the_sandboxes_section_shows_the_setting_and_each_live_session() {
        let mut app = loaded(110, 20);
        press(&mut app, 'g');
        // The test sessions are bead sessions that started in the sandbox.
        assert_eq!(
            sandbox_lines(&app),
            [
                "sandbox   on for bead and review sessions",
                "wrapper   none",
                "bdtest-hkd.1  claude  sandbox",
                "bdtest-hkd.2  claude  sandbox",
            ]
        );
    }

    #[test]
    fn the_sandboxes_section_shows_the_extras_the_wrapper_and_unknown_states() {
        let mut app = loaded(110, 20);
        let agent = &mut app.project.agent;
        agent.sandbox_write = vec![
            PathBuf::from("/home/test/.cargo/registry"),
            "~/.rustup".into(),
        ];
        agent.sandbox_domains = vec!["crates.io".to_owned(), "*.npmjs.org".to_owned()];
        agent.sandbox_env = vec!["ANTHROPIC_API_KEY".to_owned()];
        agent.sandbox_local_ports = true;
        agent.wrapper = ["limactl", "shell", "my vm", "--"]
            .map(str::to_owned)
            .to_vec();
        agent.wrapper_bdm = Some(PathBuf::from("/opt/bdm/bin/bdm"));
        let mut unsandboxed = session("bdtest-hkd.1", AgentStatus::Idle);
        unsandboxed.session.sandbox = Some(false);
        unsandboxed.session.wrapper = Some(vec!["env".to_owned(), "A=1".to_owned()]);
        // An adopted session: bdm knows neither the sandbox nor the wrapper.
        let mut adopted = session("bdtest-q7d", AgentStatus::Running);
        adopted.session.sandbox = None;
        adopted.session.wrapper = None;
        let mut project = session("", AgentStatus::Waiting);
        project.session.name = "bdm-root-demo".to_owned();
        let mut exited = session("bdtest-k2m", AgentStatus::Exited { code: Some(0) });
        exited.session.sandbox = Some(false);
        let list = vec![unsandboxed, adopted, project, exited];
        update(&mut app, Msg::Sessions(Arc::new(list)));
        press(&mut app, 'g');
        assert_eq!(
            sandbox_lines(&app),
            [
                "sandbox   on for bead and review sessions",
                "write     ~/.cargo/registry · ~/.rustup",
                "domains   crates.io · *.npmjs.org",
                "env       ANTHROPIC_API_KEY",
                "ports     all local ports",
                "wrapper   limactl shell 'my vm' -- · bdm /opt/bdm/bin/bdm",
                "project root  claude  no limit",
                "bdtest-q7d    claude  sandbox unknown · wrapper unknown",
                "bdtest-hkd.1  claude  no sandbox · wrapper env A=1",
            ]
        );
    }

    #[test]
    fn the_sandboxes_section_shows_the_setting_off_and_no_live_session() {
        let mut app = loaded(110, 20);
        app.project.agent.sandbox = false;
        // The extras have no effect without the sandbox.
        app.project.agent.sandbox_read = vec![PathBuf::from("~/.nvm")];
        update(&mut app, Msg::Sessions(Arc::new(Vec::new())));
        press(&mut app, 'g');
        assert_eq!(
            sandbox_lines(&app),
            [
                "sandbox   off · agent.sandbox = false or --no-sandbox",
                "wrapper   none",
                "No live sessions.",
            ]
        );
    }

    #[test]
    fn argv_text_quotes_the_elements_that_a_shell_would_split() {
        let argv = ["docker", "exec", "-it", "", "a b", "it's", "x\ny", "--"].map(str::to_owned);
        assert_eq!(
            argv_text(&argv),
            "docker exec -it '' 'a b' 'it'\\''s' 'x y' --"
        );
    }

    #[test]
    fn home_path_uses_a_tilde_and_removes_control_characters() {
        let home = Path::new("/home/test");
        assert_eq!(home_path(Path::new("/home/test"), Some(home)), "~");
        assert_eq!(home_path(Path::new("/home/test/a\nb"), Some(home)), "~/a b");
        assert_eq!(home_path(Path::new("/srv/demo"), Some(home)), "/srv/demo");
        // The root directory as home gives no `~`.
        assert_eq!(home_path(Path::new("/srv"), Some(Path::new("/"))), "/srv");
    }
}
