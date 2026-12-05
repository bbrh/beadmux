//! The tree panel.

use std::collections::HashSet;

use bdd_beads::{BeadTree, MarkSummary, TreeRow};
use bdd_core::AgentStatus;
use bdd_core::runtime::SessionView;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::{App, Overlay, PROJECT_ID};
use crate::tui::last_update::LastUpdate;
use crate::tui::mark::AgentMark;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The title of the project section.
const PROJECT_TITLE: &str = "Project root";
/// The row of the project section without a project session.
const START_TEXT: &str = "Start an agent in the project root";
/// The text while a project session starts.
const STARTING_TEXT: &str = "Starting an agent…";
/// The shortest title that the update column leaves. With less room for a
/// title, the tree hides the column.
const MIN_TITLE: usize = 12;

/// Draws the project section and the tree. Returns the cursor position
/// when the filter input is open.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let used = project_section(app, area, buf);
    let area = Rect {
        y: area.y + used,
        height: area.height - used,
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
        for (y, line) in
            (area.y..area.bottom()).zip(text::wrap(&[message], usize::from(area.width)))
        {
            buf.set_line(area.x, y, &line, area.width);
        }
        return None;
    };
    let rows = app.rows();
    let height = u16::try_from(app.tree_height()).unwrap_or(u16::MAX);
    if rows.is_empty() {
        let message = if tree.is_empty() {
            "No beads. Run `bd create` to add one."
        } else {
            "No beads match the filter."
        };
        buf.set_line(
            area.x,
            area.y,
            &Line::styled(message, theme::dim()),
            area.width,
        );
    }
    let id_width = rows
        .iter()
        .map(|r| text::width(r.id.as_str()))
        .max()
        .unwrap_or(0);
    let selected = app.selected_id();
    let width = usize::from(area.width);
    let updates = app.last_updates(&rows);
    let work = beads_with_work(&app.sessions);
    let parts: Vec<Option<RowParts>> = rows
        .iter()
        .map(|row| {
            let has_work = work.contains(row.id.as_str());
            RowParts::new(tree, row, id_width, selected == Some(&row.id), has_work)
        })
        .collect();
    let column = update_column(&parts, &updates, width);
    // An empty line (`None`) separates the groups of the roots.
    let lines = rows
        .iter()
        .zip(parts)
        .zip(&updates)
        .flat_map(|item| {
            let gap = item.0.0.gap_above.then_some(None);
            gap.into_iter().chain([Some(item)])
        })
        .skip(app.tree_offset)
        .take(usize::from(height));
    for (y, item) in (area.y..).zip(lines) {
        let Some(((row, parts), update)) = item else {
            continue;
        };
        let line = parts.map_or_else(Line::default, |parts| {
            parts.line(update.as_ref(), column, width)
        });
        if selected == Some(&row.id) {
            select_band(area.x, y, area.width, buf);
        }
        buf.set_line(area.x, y, &line, area.width);
    }
    if app.filter_line() {
        return filter_line(app, Rect::new(area.x, area.y + height, area.width, 1), buf);
    }
    None
}

/// The beads with a worktree that has changes that are not committed, or
/// commits that are not in the base branch. Exited sessions count too: their
/// work stays in the worktree.
fn beads_with_work(sessions: &[SessionView]) -> HashSet<&str> {
    sessions
        .iter()
        .filter(|view| view.worktree_state.as_ref().is_some_and(|s| s.has_work()))
        .map(|view| view.session.bead_id.as_str())
        .collect()
}

/// Colors the selected row, with one column of the padding on each side.
fn select_band(x: u16, y: u16, width: u16, buf: &mut Buffer) {
    let band = Rect::new(x.saturating_sub(1), y, width + 2, 1);
    buf.set_style(band, Style::new().bg(theme::SELECTION_BG));
}

/// Draws the project section above the beads: a title, a row for each
/// project session, and a rule. Without a project session, one row starts
/// a session. Returns the number of lines.
fn project_section(app: &App, area: Rect, buf: &mut Buffer) -> u16 {
    let width = usize::from(area.width);
    let sessions = app.sessions_of(&PROJECT_ID);
    let starting = app.starting.contains(&PROJECT_ID);
    let mut lines = vec![(
        section_title(width, starting && !sessions.is_empty()),
        false,
    )];
    if sessions.is_empty() {
        let selected = app.project_selected();
        lines.push((start_line(starting, selected), selected));
    } else {
        let current = app.project_index();
        let window = app.project_window();
        for (i, view) in sessions
            .iter()
            .enumerate()
            .take(window.end)
            .skip(window.start)
        {
            let selected = app.project_selected() && current == Some(i);
            lines.push((session_line(view, width, selected), selected));
        }
    }
    lines.push((Line::styled("─".repeat(width), theme::border()), false));
    let mut used = 0;
    for ((line, selected), y) in lines.iter().zip(area.y..area.bottom()) {
        if *selected {
            select_band(area.x, y, area.width, buf);
        }
        buf.set_line(area.x, y, line, area.width);
        used += 1;
    }
    used
}

fn section_title(width: usize, starting: bool) -> Line<'static> {
    let mut spans = vec![
        Span::styled("⌂ ", theme::accent()),
        Span::styled(PROJECT_TITLE, theme::accent_bold()),
    ];
    if starting {
        // Another project session starts. Its row comes when it runs.
        let used = text::width(PROJECT_TITLE) + 2;
        let note = STARTING_TEXT;
        let gap = width.saturating_sub(used + text::width(note)).max(1);
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(note, theme::faint()));
    }
    Line::from(spans)
}

/// The row without a project session: `s` or Enter starts one.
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

/// A project session: the status glyph, the session name and the status.
/// A long name loses its start: the end tells the sessions apart.
fn session_line(view: &SessionView, width: usize, selected: bool) -> Line<'static> {
    let style = theme::agent(view.status);
    let status = view.status.to_string();
    let left = [
        Span::raw("  "),
        Span::styled(format!("{} ", view.status.glyph()), style),
    ];
    let used: usize = left.iter().map(Span::width).sum();
    let room = width.saturating_sub(used + text::width(&status) + 1);
    let name = text::truncate_start(&view.session.name, room);
    let gap = room.saturating_sub(text::width(&name)) + 1;
    let name_style = if selected {
        Style::new()
            .fg(theme::ACCENT_BRIGHT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let mut spans = left.to_vec();
    spans.extend([
        Span::styled(name, name_style),
        Span::raw(" ".repeat(gap)),
        Span::styled(status, theme::dim()),
    ]);
    Line::from(spans)
}

/// The parts of a bead row before the layout.
struct RowParts {
    /// The indent, the expand arrow, the status, the priority and the id.
    left: Vec<Span<'static>>,
    title: String,
    title_style: Style,
    /// The agent marks and the worktree marker, see [`marks`].
    marks: Vec<Span<'static>>,
    dimmed: bool,
}

impl RowParts {
    fn new(
        tree: &BeadTree<AgentMark>,
        row: &TreeRow<AgentMark>,
        id_width: usize,
        selected: bool,
        has_work: bool,
    ) -> Option<Self> {
        let bead = tree.bead(&row.id)?;
        let dimmed = row.dimmed;
        let tone = |style: Style| if dimmed { theme::faint() } else { style };
        let expand = match (row.has_children, row.expanded) {
            (true, true) => "▾ ",
            (true, false) => "▸ ",
            (false, _) => "  ",
        };
        let (glyph, status_style) = theme::bead_status(bead.status, row.blocked);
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
        let left = vec![
            Span::raw("  ".repeat(row.depth)),
            Span::styled(expand, theme::dim()),
            Span::styled(format!("{glyph} "), tone(status_style)),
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
            marks: marks(&row.marks, &row.descendants, has_work),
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
    fn line(self, update: Option<&LastUpdate>, column: usize, width: usize) -> Line<'static> {
        let mut right = self.marks;
        if let Some(update) = update.filter(|_| column > 0) {
            if !right.is_empty() {
                right.push(Span::raw(" "));
            }
            right.extend(update_spans(update, column, self.dimmed));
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

/// The width of the update column: the widest label. It is 0, and the tree
/// hides the column, when a title would get less than [`MIN_TITLE`] columns,
/// or less than its full width when it is shorter.
fn update_column(
    parts: &[Option<RowParts>],
    updates: &[Option<LastUpdate>],
    width: usize,
) -> usize {
    let column = updates
        .iter()
        .flatten()
        .map(LastUpdate::width)
        .max()
        .unwrap_or(0);
    let fits = parts.iter().flatten().all(|parts| {
        let title = text::width(&parts.title).min(MIN_TITLE);
        parts.fixed_width() + title + 1 + column <= width
    });
    if fits { column } else { 0 }
}

/// The update label in a column of `column` columns: the source at the
/// left, then the age right-aligned, for example `bd  5m` or `ag 12m`.
fn update_spans(update: &LastUpdate, column: usize, dimmed: bool) -> Vec<Span<'static>> {
    let age_style = if dimmed { theme::faint() } else { theme::dim() };
    let gap = 1 + column.saturating_sub(update.width());
    vec![
        Span::styled(update.source.as_str(), theme::faint()),
        Span::raw(" ".repeat(gap)),
        Span::styled(update.age.clone(), age_style),
    ]
}

/// The agent glyph of the bead and the roll-up counts of its subtree, for
/// example `● ●1 ◆1`. The glyph shows the most urgent session: `own` has
/// the most urgent mark first. With more than one session, the number of
/// sessions follows: `◆×2`. With `has_work`, the worktree marker follows
/// the glyph: `✕±`.
fn marks(
    own: &[AgentMark],
    descendants: &MarkSummary<AgentMark>,
    has_work: bool,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if let Some(mark) = own.first() {
        let glyph = match own.len() {
            1 => mark.0.glyph().to_string(),
            n => format!("{}×{n}", mark.0.glyph()),
        };
        spans.push(Span::styled(glyph, theme::agent(mark.0)));
    }
    if has_work {
        spans.push(Span::styled(theme::WORK_GLYPH.to_string(), theme::work()));
    }
    let mut groups: Vec<(char, usize, Style)> = Vec::new();
    for &(mark, count) in descendants.counts() {
        let glyph = mark.0.glyph();
        match groups.iter_mut().find(|(g, _, _)| *g == glyph) {
            Some(group) => group.1 += count,
            None => groups.push((glyph, count, theme::agent(mark.0))),
        }
    }
    for (glyph, count, style) in groups {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(format!("{glyph}{count}"), style));
    }
    spans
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
