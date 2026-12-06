//! The project summary: the Details view of the project section
//! (ARCHITECTURE 9.7). `update` uses it to limit the scroll, and the view
//! draws it. The summary is read-only.

use std::path::Path;

use beadmux_core::project_git::{DiffStat, GitStatus, ListedWorktree};
use beadmux_core::runtime::SessionView;
use beadmux_core::vm::VmState;
use beadmux_core::{AgentStatus, ProjectGit, WorktreeState};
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
    heading(&mut out, "Sandboxes");
    out.push(dim_line("No sandbox"));
    if let Some((name, state)) = &app.summary.vm {
        out.push(vm_line(name, state));
    }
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

/// A path with `~` for the home directory. Control characters become
/// spaces.
fn home_path(path: &Path, home: Option<&Path>) -> String {
    let home = home.filter(|home| home.parent().is_some());
    let shown = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    };
    shown
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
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

/// The line of the VM of the agents: the name and the state.
fn vm_line(name: &str, state: &VmState) -> DocLine {
    let style = match state {
        VmState::Exists(instance) if instance.is_running() => theme::work(),
        VmState::Error(_) => theme::error(),
        _ => theme::dim(),
    };
    field(
        "vm",
        vec![
            Span::raw(name.to_owned()),
            sep(),
            Span::styled(state.line(), style),
        ],
    )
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
    let mut live: Vec<&SessionView> = sessions.iter().filter(|view| view.is_live()).collect();
    live.sort_by(|a, b| {
        let (a_urgency, b_urgency) = (a.status.urgency(), b.status.urgency());
        b_urgency
            .cmp(&a_urgency)
            .then_with(|| row_label(a).cmp(row_label(b)))
    });
    let width = |f: &dyn Fn(&SessionView) -> String| {
        live.iter()
            .map(|view| text::width(&f(view)))
            .max()
            .unwrap_or(0)
    };
    let label_width = width(&|view| row_label(view).to_owned());
    let agent_width = width(&|view| view.session.agent.clone());
    let status_width = width(&|view| view.status.to_string());
    for view in live {
        out.push(DocLine::new(vec![
            Span::styled(
                format!("{} ", view.status.glyph()),
                theme::agent(view.status),
            ),
            Span::raw(text::pad(row_label(view), label_width + 2)),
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

/// The row of a session in the Agents section: the bead id, or
/// `project root`.
fn row_label(view: &SessionView) -> &str {
    if view.session.is_project() {
        "project root"
    } else {
        &view.session.bead_id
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::tui::app::{Msg, update};
    use crate::tui::testutil::{loaded, press};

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
    fn the_sandboxes_section_shows_the_state_of_the_vm() {
        let mut app = loaded(110, 20);
        press(&mut app, 'g');
        assert!(!has(&text_of(&app), "vm "));
        update(
            &mut app,
            Msg::VmLoaded("bdm".to_owned(), VmState::NotCreated),
        );
        let lines = text_of(&app);
        let at = lines.iter().position(|line| line == "Sandboxes").unwrap();
        assert_eq!(
            lines[at + 2],
            "vm        bdm · not created. Run bdm vm init"
        );
        update(
            &mut app,
            Msg::VmLoaded("bdm".to_owned(), VmState::NoLimactl),
        );
        assert!(has(
            &text_of(&app),
            "vm        bdm · limactl is not installed"
        ));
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
            "No sandbox",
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
        for text in ["root      ~/demo", "Agents", "No sandbox", "Worktrees"] {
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
