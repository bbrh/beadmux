//! The tree panel.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use beadmux_beads::{BeadId, BeadTree, TreeRow};
use beadmux_core::expected::PathState;
use beadmux_core::runtime::SessionView;
use beadmux_core::terminal::TerminalView;
use beadmux_core::{AgentStatus, ReadingTask, RootState};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::{App, Overlay, PROJECT_ID, PrItem, ProjectRow};
use crate::tui::deployments;
use crate::tui::hit::{self, TreeLine};
use crate::tui::mark::AgentMark;
use crate::tui::queue;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

use super::prs::{self, PrRow};

/// The title of the project section.
const PROJECT_TITLE: &str = "Project root";
/// The row of the project section without a project session.
const START_TEXT: &str = "Start in the project root";
/// The note of the title row while an agent asks for a pull of the project
/// root.
const PULL_TEXT: &str = "F: pull?";
/// The text while a project session starts.
const STARTING_TEXT: &str = "Starting an agent…";
/// The shortest title that the update column leaves. With less room for a
/// title, the tree hides the column. The age column of the project section
/// uses the same rule for the session labels.
const MIN_TITLE: usize = 12;
/// The shortest branch name in the title row of the project section. With
/// less room, the row hides the git state.
const MIN_BRANCH: usize = 4;

/// Draws the project section and the tree. Returns the cursor position
/// when the filter input is open.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let rows = app.rows();
    let lines = hit::tree_lines(app, &rows);
    project_section(app, &lines, area, buf);
    let used = lines.iter().take_while(|line| line.in_project()).count();
    let used = u16::try_from(used).unwrap_or(u16::MAX);
    let beads_area = Rect {
        y: area.y + used,
        height: area.height.saturating_sub(used),
        ..area
    };
    let Some(tree) = &app.tree else {
        let message = match &app.beads_error {
            Some(error) => DocLine::new(vec![Span::styled(
                format!("Cannot load the beads: {error}"),
                theme::error(),
            )]),
            None => DocLine::new(vec![Span::styled("Loading the beads…", theme::dim())]),
        };
        let area = beads_area;
        for (y, line) in
            (area.y..area.bottom()).zip(text::wrap(&[message], usize::from(area.width)))
        {
            buf.set_line(area.x, y, &line, area.width);
        }
        return None;
    };
    let height = u16::try_from(app.tree_height()).unwrap_or(u16::MAX);
    if rows.is_empty() {
        let message = if tree.is_empty() {
            "No beads. Run `bd create` to add one."
        } else {
            "No beads match the filter."
        };
        buf.set_line(
            beads_area.x,
            beads_area.y,
            &Line::styled(message, theme::dim()),
            beads_area.width,
        );
    }
    let id_width = rows
        .iter()
        .map(|r| text::width(r.id.as_str()))
        .max()
        .unwrap_or(0);
    // A selected session row, terminal row or pull request row takes the
    // selection from its bead row.
    let session = app.selected_session_row().map(|s| s.session.name.as_str());
    let terminal = app.selected_terminal().map(|t| t.name.as_str());
    let pr = app
        .selected_pr()
        .filter(|_| !app.header_selected())
        .map(PrItem::number);
    let selected = app
        .selected_id()
        .filter(|_| session.is_none() && terminal.is_none() && pr.is_none());
    let width = usize::from(area.width);
    let updates = app.last_updates(&rows);
    let work = work_of_beads(app);
    let outside = beads_outside(app);
    let mut parts: Vec<Option<RowParts>> = rows
        .iter()
        .map(|row| {
            let mut work: Vec<Span<'static>> = work_mark(app, &work, &row.id).into_iter().collect();
            if outside.contains(row.id.as_str()) {
                let glyph = theme::OUTSIDE_GLYPH.to_string();
                work.push(Span::styled(glyph, theme::error()));
            }
            RowParts::new(tree, row, id_width, selected == Some(&row.id), work)
        })
        .collect();
    let column = update_column(&parts, &updates, width);
    let mut pr_rows: Vec<Option<PrRow>> = lines
        .iter()
        .map(|line| match *line {
            TreeLine::BeadPr(i, j) => {
                let list = app.prs_of(&rows[i].id);
                let item = *list.get(j)?;
                let on = pr == Some(item.number()) && app.selected_id() == Some(&rows[i].id);
                let indent = hit::arrow_columns(rows[i].depth).start + TERMINAL_INDENT;
                Some(PrRow::new(app, item, indent, on))
            }
            _ => None,
        })
        .collect();
    let pr_columns = prs::columns(&pr_rows.iter().flatten().collect::<Vec<_>>(), width);
    let numbers: HashMap<BeadId, usize> = if app.number_hints_shown() {
        (1..)
            .zip(app.number_targets())
            .map(|(n, id)| (id, n))
            .collect()
    } else {
        HashMap::new()
    };
    for ((y, line), pr_row) in (area.y..area.bottom()).zip(&lines).zip(&mut pr_rows) {
        let number = match *line {
            TreeLine::Bead(i) => numbers.get(&rows[i].id).copied(),
            _ => None,
        };
        let picked = matches!(*line, TreeLine::Bead(i) if rows[i].picked);
        let (line, band) = match *line {
            TreeLine::Bead(i) => {
                let line = parts[i].take().map_or_else(Line::default, |parts| {
                    parts.line(updates[i].as_deref(), column, width)
                });
                (line, selected == Some(&rows[i].id))
            }
            TreeLine::BeadSession(i, j) => {
                let list = app.session_rows_of(&rows[i].id);
                let Some(view) = list.get(j) else { continue };
                let on = session == Some(view.session.name.as_str());
                let indent = hit::arrow_columns(rows[i].depth).start + TERMINAL_INDENT;
                (session_line(app, view, indent, on, width), on)
            }
            TreeLine::Terminal(i, j) => {
                let list = app.terminals_of(&rows[i].id);
                let Some(view) = list.get(j) else { continue };
                let on = terminal == Some(view.name.as_str());
                let indent = hit::arrow_columns(rows[i].depth).start + TERMINAL_INDENT;
                let dir = dir_shown(&list, view, None);
                (terminal_line(view, indent, dir, on, width), on)
            }
            TreeLine::BeadPr(..) => {
                let Some(row) = pr_row.take() else { continue };
                let on = row.selected();
                (row.line(pr_columns, width), on)
            }
            _ => continue,
        };
        if band {
            select_band(area.x, y, area.width, buf);
        }
        buf.set_line(area.x, y, &line, area.width);
        if picked {
            picked_marker(area.x, y, buf);
        }
        if let Some(n) = number {
            number_hint(area.x, y, n, buf);
        }
    }
    if app.filter_line() {
        let y = beads_area.y + height;
        return filter_line(app, Rect::new(area.x, y, area.width, 1), buf);
    }
    None
}

/// The work of a bead in its worktrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    /// A worktree has work that no open pull request has.
    Local,
    /// Open pull requests have all the work of the worktrees.
    Sent,
}

/// The work of each bead with a worktree that has changes that are not
/// committed, or commits that are not in the base branch. Exited sessions
/// count too: their work stays in the worktree.
fn work_of_beads(app: &App) -> HashMap<&str, Work> {
    let mut work = HashMap::new();
    let sessions = app
        .sessions
        .iter()
        // The commits of a review worktree are the commits of the pull
        // request, not work of the bead. A validation session does no work.
        .filter(|view| !view.session.is_review() && !view.session.is_validation())
        .filter(|view| view.worktree_state.as_ref().is_some_and(|s| s.has_work()));
    for view in sessions {
        let this = if app.work_sent(view) {
            Work::Sent
        } else {
            Work::Local
        };
        let bead = work.entry(view.session.bead_id.as_str()).or_insert(this);
        if this == Work::Local {
            *bead = Work::Local;
        }
    }
    work
}

/// The beads with an agent session that has a change outside its expected
/// paths (ARCHITECTURE 8.26). Exited sessions count too.
fn beads_outside(app: &App) -> HashSet<&str> {
    app.sessions
        .iter()
        .filter(|view| matches!(view.path_state(), PathState::Outside(_)))
        .map(|view| view.session.bead_id.as_str())
        .collect()
}

/// The marker after the agent glyph of the bead `id`: the push marker while
/// `bdm` pushes a branch of the bead and opens its pull request, else the
/// marker of the work of the bead in `work`.
fn work_mark(app: &App, work: &HashMap<&str, Work>, id: &BeadId) -> Option<Span<'static>> {
    if app.sending_pr(id) {
        let style = theme::push(app.animation);
        return Some(Span::styled(theme::PUSH_GLYPH.to_string(), style));
    }
    let (glyph, style) = match work.get(id.as_str())? {
        Work::Local => (theme::WORK_GLYPH, theme::work()),
        Work::Sent => (theme::SENT_GLYPH, theme::sent()),
    };
    Some(Span::styled(glyph.to_string(), style))
}

/// Colors the selected row, with one column of the padding on each side.
fn select_band(x: u16, y: u16, width: u16, buf: &mut Buffer) {
    let band = Rect::new(x.saturating_sub(1), y, width + 2, 1);
    buf.set_style(band, Style::new().bg(theme::SELECTION_BG));
}

/// Draws the marker of a picked bead in the padding column at the left of
/// the row. The selection band colors only the background of this column.
fn picked_marker(x: u16, y: u16, buf: &mut Buffer) {
    let Some(x) = x.checked_sub(1) else {
        return;
    };
    if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
        cell.set_char(theme::PICKED_GLYPH)
            .set_style(theme::picked());
    }
}

/// Draws the lines of the project section above the beads: a title, a row
/// for each project session and each branch review session in the window,
/// and a rule. The row of a helper session is below the row of its owner.
/// Without a session, one row starts a project session.
fn project_section(app: &App, lines: &[TreeLine], area: Rect, buf: &mut Buffer) {
    let width = usize::from(area.width);
    let sessions = app.project_sessions();
    let starting = app.starting.contains(&PROJECT_ID);
    let session_selected = app.project_row() == Some(ProjectRow::Session);
    let current = app.project_index();
    let session_rows: Vec<SessionRow> = lines
        .iter()
        .filter_map(|line| match *line {
            TreeLine::ProjectSession(i) => sessions.get(i).map(|row| {
                let selected = session_selected && current == Some(i);
                SessionRow::new(app, row.view, row.helper, selected)
            }),
            _ => None,
        })
        .collect();
    let columns = session_columns(&session_rows, width);
    let mut session_rows = session_rows.into_iter();
    let terminals = app.terminals_of(&PROJECT_ID);
    let terminal = app.selected_terminal().map(|t| t.name.as_str());
    let home = Some(app.project.root.as_path());
    let section = app.section_prs();
    let selected_pr = app
        .selected_pr()
        .filter(|_| app.project_row() == Some(ProjectRow::Pr))
        .map(PrItem::number);
    let mut pr_rows: Vec<Option<PrRow>> = lines
        .iter()
        .map(|line| match *line {
            TreeLine::PrRow(i) => section
                .get(i)
                .map(|&pr| PrRow::new(app, pr, 2, selected_pr == Some(pr.number()))),
            _ => None,
        })
        .collect();
    let pr_columns = prs::columns(&pr_rows.iter().flatten().collect::<Vec<_>>(), width);
    let hints = app.number_hints_shown();
    for ((y, line), pr_row) in (area.y..area.bottom()).zip(lines).zip(&mut pr_rows) {
        let hint = hints && matches!(*line, TreeLine::ProjectTitle);
        let (line, selected) = match *line {
            TreeLine::ProjectTitle => {
                let title = section_title(
                    width,
                    match app.root_pull {
                        Some(_) => Some((PULL_TEXT, theme::accent_bold())),
                        None if starting && !sessions.is_empty() => {
                            Some((STARTING_TEXT, theme::faint()))
                        }
                        None => None,
                    },
                    app.root_state.as_ref(),
                );
                (title, app.title_selected())
            }
            TreeLine::ProjectStart => (start_line(starting, session_selected), session_selected),
            TreeLine::ProjectSession(_) => match session_rows.next() {
                Some(row) => {
                    let selected = row.selected;
                    (row.line(columns, width), selected)
                }
                None => continue,
            },
            TreeLine::ProjectTerminal(j) => {
                let Some(view) = terminals.get(j) else {
                    continue;
                };
                let on = app.project_row() == Some(ProjectRow::Terminal)
                    && terminal == Some(view.name.as_str());
                let dir = dir_shown(&terminals, view, home);
                (terminal_line(view, 2, dir, on, width), on)
            }
            TreeLine::Activity => (
                Line::from(vec![
                    Span::styled("◷ ", theme::accent()),
                    Span::raw("Activity"),
                ]),
                app.activity_selected(),
            ),
            TreeLine::Queue => (queue::row_line(&app.queue, width), app.queue_selected()),
            TreeLine::Deployments => (
                deployments::row_line(app, width),
                app.deployments_selected(),
            ),
            TreeLine::PrTitle => (prs::title_line(app, width), app.pr_title_selected()),
            TreeLine::PrRow(_) => {
                let Some(row) = pr_row.take() else { continue };
                let on = row.selected();
                (row.line(pr_columns, width), on)
            }
            TreeLine::ProjectRule => (Line::styled("─".repeat(width), theme::border()), false),
            TreeLine::Gap
            | TreeLine::Bead(_)
            | TreeLine::BeadSession(..)
            | TreeLine::Terminal(..)
            | TreeLine::BeadPr(..) => continue,
        };
        if selected {
            select_band(area.x, y, area.width, buf);
        }
        buf.set_line(area.x, y, &line, area.width);
        if hint {
            number_hint(area.x, y, 0, buf);
        }
    }
}

/// Draws the number of `Alt-<n>` over the first cell of a row. The cell
/// holds the expand arrow of a root bead, or `⌂` of the title row.
fn number_hint(x: u16, y: u16, n: usize, buf: &mut Buffer) {
    if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
        cell.set_symbol(&n.to_string())
            .set_style(theme::number_hint());
    }
}

/// The title row: `⌂ Project root · main · 3 changed`. The git state
/// follows the title when it is known and fits. `note` is the text at the
/// end: a request for a pull of the project root, or the start of another
/// project session, whose row comes when it runs.
fn section_title(
    width: usize,
    note: Option<(&'static str, Style)>,
    root: Option<&RootState>,
) -> Line<'static> {
    let mut spans = vec![
        Span::styled("⌂ ", theme::accent()),
        Span::styled(PROJECT_TITLE, theme::accent_bold()),
    ];
    let note_width = note.map_or(0, |(note, _)| text::width(note) + 1);
    let used = spans_width(&spans);
    if let Some(root) = root {
        spans.extend(root_spans(root, width.saturating_sub(used + note_width)));
    }
    if let Some((note, style)) = note {
        let gap = width.saturating_sub(spans_width(&spans) + text::width(note));
        spans.push(Span::raw(" ".repeat(gap.max(1))));
        spans.push(Span::styled(note, style));
    }
    Line::from(spans)
}

/// The git state of the project root in at most `room` columns:
/// ` · main · 3 changed`. A long branch name loses its end. Without room
/// for [`MIN_BRANCH`] columns of the branch, only the number of changed
/// files stays, when it fits.
fn root_spans(root: &RootState, room: usize) -> Vec<Span<'static>> {
    let sep = || Span::styled(" · ", theme::faint());
    let (branch, branch_style) = match &root.branch {
        Some(branch) => (branch.as_str(), theme::accent()),
        None => ("detached HEAD", theme::dim()),
    };
    let mut changed = Vec::new();
    if root.uncommitted > 0 {
        let text = format!("{} changed", root.uncommitted);
        changed.extend([sep(), Span::styled(text, theme::work())]);
    }
    let changed_width = spans_width(&changed);
    let branch_room = room.saturating_sub(changed_width + 3);
    let mut spans = Vec::new();
    if branch_room >= text::width(branch).min(MIN_BRANCH) {
        spans.extend([
            sep(),
            Span::styled(text::truncate(branch, branch_room), branch_style),
        ]);
    }
    if changed_width <= room {
        spans.extend(changed);
    }
    spans
}

/// The row without a project session: Enter opens the start window.
fn start_line(starting: bool, selected: bool) -> Line<'static> {
    if starting {
        let status = AgentStatus::Starting;
        return Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{} ", status.glyph()), theme::agent(status)),
            Span::styled(STARTING_TEXT, theme::faint()),
        ]);
    }
    let style = if selected {
        Style::new()
            .fg(theme::ACCENT_BRIGHT)
            .add_modifier(Modifier::BOLD)
    } else {
        theme::dim()
    };
    Line::from(vec![
        Span::raw("  "),
        Span::styled("+ ", theme::accent()),
        Span::styled(START_TEXT, style),
    ])
}

/// The indent of a session row of the project section before its status
/// glyph.
const SESSION_INDENT: usize = 2;

/// The indent of a helper row in the project section, in addition to the
/// indent of the row of its owner.
const HELPER_INDENT: usize = 2;

/// The column of the `$` of a terminal row, and of the status glyph of a
/// session row, from the indent of its bead row: below the priority of the
/// bead.
const TERMINAL_INDENT: usize = 4;

/// An agent session row below a bead row: the status glyph, the agent and
/// the custom name or the pane title, for example `■ claude · Fix the
/// store`. Without them, the start time follows the agent in a dim style.
/// `indent` is the column of the glyph. A long label loses its end.
fn session_line(
    app: &App,
    view: &SessionView,
    indent: usize,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let (title, title_style) = match view.title() {
        Some(title) => (title.to_owned(), Style::new()),
        None => (app.started_text(view), theme::dim()),
    };
    let (agent_style, title_style) = if selected {
        let style = Style::new()
            .fg(theme::ACCENT_BRIGHT)
            .add_modifier(Modifier::BOLD);
        (style, style)
    } else {
        (Style::new(), title_style)
    };
    let room = width.saturating_sub(indent + 2);
    let agent = text::truncate(&view.session.agent, room);
    let rest = room.saturating_sub(text::width(&agent));
    let title = text::truncate(&format!(" · {title}"), rest);
    Line::from(vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(
            format!("{} ", view.status.glyph()),
            theme::agent(view.status),
        ),
        Span::styled(agent, agent_style),
        Span::styled(title, title_style),
    ])
}

/// True when a terminal row shows its directory: the terminals of the row
/// are in more than one directory, or the directory is not `home`.
fn dir_shown(list: &[&TerminalView], terminal: &TerminalView, home: Option<&Path>) -> bool {
    home.is_some_and(|home| terminal.dir != home) || list.iter().any(|t| t.dir != terminal.dir)
}

/// A terminal row: `$`, the label and, with `dir`, the directory name.
/// `indent` is the column of the `$`. A long label hides the directory.
fn terminal_line(
    terminal: &TerminalView,
    indent: usize,
    dir: bool,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let room = width.saturating_sub(indent + 2);
    let label = text::truncate(terminal.label(), room);
    let style = if selected {
        Style::new()
            .fg(theme::ACCENT_BRIGHT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let rest = room.saturating_sub(text::width(&label));
    let mut spans = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled("$ ", theme::accent()),
        Span::styled(label, style),
    ];
    if dir {
        let name = format!(" · {}", terminal.dir_name());
        spans.push(Span::styled(text::truncate(&name, rest), theme::dim()));
    }
    Line::from(spans)
}

/// The parts of a project session row before the layout.
struct SessionRow {
    status: AgentStatus,
    /// The custom name, else the pane title, else `review <branch>` for a
    /// branch review session or `checks <run>` for a validation session,
    /// else the agent and the start time.
    label: String,
    /// The label is the agent and the start time.
    fallback: bool,
    /// The time since the last activity, for example `4m`.
    age: String,
    /// The project root changed since the start of the session.
    root_changed: bool,
    /// A helper row below the row of its owner.
    helper: bool,
    selected: bool,
}

impl SessionRow {
    fn new(app: &App, view: &SessionView, helper: bool, selected: bool) -> Self {
        let (label, fallback) = match (view.title(), &view.session.branch_review) {
            (Some(title), _) => (title.to_owned(), false),
            (None, Some(review)) => (format!("review {}", review.branch), false),
            (None, None) => match &view.session.validation {
                Some(validation) => (format!("checks {}", validation.run), false),
                None => match view.session.reading.as_ref().map(|reading| reading.task) {
                    Some(ReadingTask::Bead) => ("read the bead".to_owned(), false),
                    Some(ReadingTask::Completeness) => ("verify completeness".to_owned(), false),
                    None => {
                        let started = app.started_text(view);
                        (format!("{} · {started}", view.session.agent), true)
                    }
                },
            },
        };
        Self {
            status: view.status,
            label,
            fallback,
            age: app.activity_age(view),
            root_changed: view.root_changes.is_some(),
            helper,
            selected,
        }
    }

    /// The width of the indent before the status glyph.
    fn indent(&self) -> usize {
        SESSION_INDENT + if self.helper { HELPER_INDENT } else { 0 }
    }

    /// The width of the left part: the indent, the status glyph and the
    /// marker of a changed project root.
    fn left(&self) -> usize {
        self.indent() + 2 + usize::from(self.root_changed)
    }

    /// Lays out the row: the status glyph with the marker of a changed
    /// project root, and the label, then on the right
    /// the status and the age in their columns, as the update column of a
    /// bead row. An age column of 0 hides the age. A long label loses its
    /// end. The right part ends at the panel edge, so the columns of a
    /// helper row align with the columns of the other rows.
    fn line(self, (age_column, status_column): (usize, usize), width: usize) -> Line<'static> {
        let status = text::pad(&self.status.to_string(), status_column);
        let mut right = vec![Span::styled(status, theme::faint())];
        if age_column > 0 {
            right.push(Span::styled(
                format!(" {:>age_column$}", self.age),
                theme::dim(),
            ));
        }
        let room = width.saturating_sub(self.left() + spans_width(&right) + 1);
        let label = text::truncate(&self.label, room);
        let gap = room.saturating_sub(text::width(&label)) + 1;
        let label_style = if self.selected {
            Style::new()
                .fg(theme::ACCENT_BRIGHT)
                .add_modifier(Modifier::BOLD)
        } else if self.fallback {
            theme::dim()
        } else {
            Style::new()
        };
        let mut spans = vec![
            Span::raw(" ".repeat(self.indent())),
            Span::styled(self.status.glyph().to_string(), theme::agent(self.status)),
        ];
        if self.root_changed {
            spans.push(Span::styled(theme::WORK_GLYPH.to_string(), theme::work()));
        }
        spans.extend([
            Span::raw(" "),
            Span::styled(label, label_style),
            Span::raw(" ".repeat(gap)),
        ]);
        spans.extend(right);
        Line::from(spans)
    }
}

/// The widths of the age column and of the status column of the session
/// rows. The age column is 0, and the rows hide the age, when a label would
/// get less than [`MIN_TITLE`] columns, or less than its full width when it
/// is shorter.
fn session_columns(rows: &[SessionRow], width: usize) -> (usize, usize) {
    let column = |part: fn(&SessionRow) -> String| {
        rows.iter()
            .map(|row| text::width(&part(row)))
            .max()
            .unwrap_or(0)
    };
    let status = column(|row| row.status.to_string());
    let age = column(|row| row.age.clone());
    let fits = rows.iter().all(|row| {
        let label = text::width(&row.label).min(MIN_TITLE);
        row.left() + label + 1 + age + 1 + status <= width
    });
    (if fits { age } else { 0 }, status)
}

/// The parts of a bead row before the layout.
struct RowParts {
    /// The indent, the expand arrow, the status, the priority and the id.
    left: Vec<Span<'static>>,
    title: String,
    title_style: Style,
    /// The marker of an exited agent and the work markers, see [`marks`].
    marks: Vec<Span<'static>>,
    dimmed: bool,
}

impl RowParts {
    fn new(
        tree: &BeadTree<AgentMark>,
        row: &TreeRow<AgentMark>,
        id_width: usize,
        selected: bool,
        work: Vec<Span<'static>>,
    ) -> Option<Self> {
        let bead = tree.bead(&row.id)?;
        let dimmed = row.dimmed;
        let tone = |style: Style| if dimmed { theme::faint() } else { style };
        let expand = match (row.has_children, row.expanded) {
            (true, true) => "▾ ",
            (true, false) => "▸ ",
            (false, _) => "  ",
        };
        // The most urgent live agent of the subtree replaces the bead status.
        // It keeps its color on a dimmed row.
        let live = row.most_urgent.map(|mark| mark.0);
        let (glyph, status_style) = match live.filter(|&status| in_status_column(status)) {
            Some(status) => (status.glyph(), theme::agent(status)),
            None => {
                let (glyph, style) = theme::bead_status(bead.status, row.blocked);
                (glyph, tone(style))
            }
        };
        let (id_style, title_style) = if selected {
            (
                Style::new()
                    .fg(theme::ACCENT_BRIGHT)
                    .add_modifier(Modifier::BOLD),
                Style::new().add_modifier(Modifier::BOLD),
            )
        } else {
            (theme::dim(), Style::new())
        };
        let indent = hit::arrow_columns(row.depth).start;
        let left = vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(expand, theme::dim()),
            Span::styled(format!("{glyph} "), status_style),
            Span::styled(
                format!("P{} ", bead.priority),
                tone(theme::priority(bead.priority)),
            ),
            Span::styled(text::pad(row.id.as_str(), id_width + 2), tone(id_style)),
        ];
        Some(Self {
            left,
            title: bead.title.clone(),
            title_style: tone(title_style),
            marks: marks(&row.marks, work),
            dimmed,
        })
    }

    /// The width of the left part and of the marks with the gap before them.
    fn fixed_width(&self) -> usize {
        let marks = spans_width(&self.marks);
        spans_width(&self.left) + if marks > 0 { marks + 1 } else { 0 }
    }

    /// Lays out the row: the left part and the title, then on the right the
    /// marks and the update column. A column of 0 hides the update.
    fn line(self, update: Option<&str>, column: usize, width: usize) -> Line<'static> {
        let mut right = self.marks;
        if let Some(update) = update.filter(|_| column > 0) {
            if !right.is_empty() {
                right.push(Span::raw(" "));
            }
            right.push(update_span(update, column, self.dimmed));
        }
        let right_width = spans_width(&right);
        let sep = usize::from(right_width > 0);
        let room = width.saturating_sub(spans_width(&self.left) + right_width + sep);
        let title = text::truncate(&self.title, room);
        let gap = room.saturating_sub(text::width(&title)) + sep;
        let mut spans = self.left;
        spans.push(Span::styled(title, self.title_style));
        spans.push(Span::raw(" ".repeat(gap)));
        spans.extend(right);
        Line::from(spans)
    }
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// The width of the update column: the widest age. It is 0, and the tree
/// hides the column, when a title would get less than [`MIN_TITLE`] columns,
/// or less than its full width when it is shorter.
fn update_column(parts: &[Option<RowParts>], updates: &[Option<String>], width: usize) -> usize {
    let column = updates
        .iter()
        .flatten()
        .map(|age| text::width(age))
        .max()
        .unwrap_or(0);
    let fits = parts.iter().flatten().all(|parts| {
        let title = text::width(&parts.title).min(MIN_TITLE);
        parts.fixed_width() + title + 1 + column <= width
    });
    if fits { column } else { 0 }
}

/// The age, right-aligned in a column of `column` columns.
fn update_span(age: &str, column: usize, dimmed: bool) -> Span<'static> {
    let style = if dimmed { theme::faint() } else { theme::dim() };
    let gap = column.saturating_sub(text::width(age));
    Span::styled(format!("{}{age}", " ".repeat(gap)), style)
}

/// True for the status of a live agent that replaces the bead status in the
/// status column of a bead row.
fn in_status_column(status: AgentStatus) -> bool {
    match status {
        AgentStatus::Starting | AgentStatus::Running | AgentStatus::Waiting | AgentStatus::Idle => {
            true
        }
        AgentStatus::Exited { .. } | AgentStatus::Unknown => false,
    }
}

/// The markers on the right of a bead row. `own` has the marks of the bead,
/// the most urgent first. A status that is not in the status column shows
/// here: `✕` for an exited session, or `?` for an unknown status. The
/// markers `work` follow it: `✕±`, or `✕↑` during a push and when open pull
/// requests have all the work, and `✕±!` with a change outside the expected
/// paths.
fn marks(own: &[AgentMark], work: Vec<Span<'static>>) -> Vec<Span<'static>> {
    own.first()
        .map(|mark| mark.0)
        .filter(|&status| !in_status_column(status))
        .map(|status| Span::styled(status.glyph().to_string(), theme::agent(status)))
        .into_iter()
        .chain(work)
        .collect()
}

fn filter_line(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let count = app.tree.as_ref().map_or(0, |t| t.match_count());
    let noun = if count == 1 { "match" } else { "matches" };
    let count = Line::styled(format!(" {count} {noun}"), theme::faint());
    let count_width = u16::try_from(count.width()).unwrap_or(0);
    let input_width = area.width.saturating_sub(count_width + 2);
    let editing = match &app.overlay {
        Some(Overlay::Filter(input)) => Some(input),
        _ => None,
    };
    let (value, scroll, cursor) = match editing {
        Some(input) => {
            let scroll = input.visual_scroll(usize::from(input_width));
            (
                input.value().to_owned(),
                scroll,
                Some(input.visual_cursor().saturating_sub(scroll)),
            )
        }
        None => (app.filter.query.clone(), 0, None),
    };
    let shown: String = value.chars().skip(scroll).collect();
    let line = Line::from(vec![
        Span::styled("/ ", theme::accent_bold()),
        Span::raw(text::truncate(&shown, usize::from(input_width))),
    ]);
    buf.set_line(area.x, area.y, &line, area.width);
    buf.set_line(
        area.right().saturating_sub(count_width),
        area.y,
        &count,
        count_width,
    );
    let cursor = u16::try_from(cursor?).ok()?;
    Some(Position::new(area.x + 2 + cursor.min(input_width), area.y))
}
