//! Draws the state. The view reads [`App`] and changes nothing.

mod agent;
pub mod capacity;
pub(super) mod course;
mod decisions;
mod delegate;
mod diff;
mod fields;
mod form;
mod overlay;
mod paths;
mod prs;
pub(super) mod queue;
pub mod runs;
pub mod start;
mod status;
mod tree;

pub use status::next_hint;

use beadmux_beads::TreeSort;
use beadmux_core::config::PanelView;
use beadmux_core::runtime::CursorStyle;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use super::app::{App, PrItem};
use super::layout::{self, Areas};
use super::pr_details::{NOT_LISTED, open_count};
use super::text;
use super::{activity, deployments, details, hidden, hit, theme};

/// The cursor of the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub position: Position,
    pub style: CursorStyle,
}

/// The cursor of an input of bdm has the default style.
impl From<Position> for Cursor {
    fn from(position: Position) -> Self {
        Self {
            position,
            style: CursorStyle::Default,
        }
    }
}

/// Draws one frame. Returns the cursor style, which ratatui does not set.
pub fn render(app: &App, frame: &mut Frame<'_>) -> CursorStyle {
    let area = frame.area();
    let Some(cursor) = draw(app, area, frame.buffer_mut()) else {
        return CursorStyle::Default;
    };
    frame.set_cursor_position(cursor.position);
    cursor.style
}

/// Draws the screen into `buf`, without hidden characters. Returns the
/// cursor, if any. `update` also uses it to read the selected text (9.9).
pub fn draw(app: &App, area: Rect, buf: &mut Buffer) -> Option<Cursor> {
    let cursor = draw_parts(app, area, buf);
    hidden::filter_cells(buf);
    cursor
}

fn draw_parts(app: &App, area: Rect, buf: &mut Buffer) -> Option<Cursor> {
    if !layout::fits(area) {
        let message = text::DocLine::new(vec![Span::styled(
            "The terminal is too small.",
            theme::dim(),
        )]);
        let lines = text::wrap(&[message], usize::from(area.width));
        for (y, line) in (area.y..area.bottom()).zip(&lines) {
            buf.set_line(area.x, y, line, area.width);
        }
        return None;
    }
    let areas = layout::compute(area, app.panel, app.tree_percent, app.full_screen);
    chrome(app, &areas, buf);
    let mut cursor = None;
    if let Some(rect) = areas.tree {
        cursor = tree::render(app, rect, buf).map(Cursor::from);
    }
    if let Some(rect) = areas.right
        && let Some(pane) = right(app, rect, buf)
    {
        cursor = Some(pane);
    }
    status::render(app, areas.status, buf);
    if let Some(selection) = &app.selection
        && let Some(top) = app.selection_top(selection)
    {
        selection.highlight(buf, top);
    }
    if let Some(position) = overlay::render(app, area, buf) {
        cursor = Some(position.into());
    }
    cursor
}

fn set(buf: &mut Buffer, x: u16, y: u16, symbol: &str, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(symbol).set_style(style);
    }
}

/// Draws the outer border, the shared separator, the rule above the status
/// bar and the panel titles.
fn chrome(app: &App, areas: &Areas, buf: &mut Buffer) {
    let area = areas.frame;
    let right = area.x + area.width - 1;
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::border())
        .render(area, buf);
    set(buf, area.x, areas.rule, "├", theme::border());
    set(buf, right, areas.rule, "┤", theme::border());
    for x in area.x + 1..right {
        set(buf, x, areas.rule, "─", theme::border());
    }
    let tree_title = |width: u16| fit(tree_title(app), width);
    match (areas.separator, areas.tree.is_some()) {
        (Some(sep), _) => {
            let style = theme::border();
            set(buf, sep, area.y, "┬", style);
            for y in area.y + 1..areas.rule {
                set(buf, sep, y, "│", style);
            }
            set(buf, sep, areas.rule, "┴", style);
            buf.set_line(
                area.x + 1,
                area.y,
                &tree_title(sep - area.x - 2),
                sep - area.x - 2,
            );
        }
        (None, true) => {
            let width = area.width.saturating_sub(4);
            buf.set_line(area.x + 1, area.y, &tree_title(width), width);
        }
        (None, false) => {}
    }
    if let Some((left, corner)) = areas.right_title() {
        right_title(app, left, corner, area.y, buf);
    }
    // The panel that gets the keys has the accent border.
    let (left, right) = if app.right_has_keys() {
        (
            areas.right.map(|_| areas.separator.unwrap_or(area.x)),
            right,
        )
    } else {
        (areas.tree.map(|_| area.x), areas.separator.unwrap_or(right))
    };
    if let Some(left) = left {
        panel_border(areas, left, right, theme::accent(), buf);
    }
    // The separator that the mouse drags has the bright accent color.
    if let Some(sep) = areas.separator.filter(|_| app.separator_drag()) {
        panel_border(areas, sep, sep, theme::accent_bright(), buf);
    }
}

/// Draws the border lines between the columns `left` and `right` in the
/// given style. The titles stay in their colors.
fn panel_border(areas: &Areas, left: u16, right: u16, style: Style, buf: &mut Buffer) {
    let area = areas.frame;
    let mut cells: Vec<(u16, u16)> = Vec::new();
    for x in left..=right {
        cells.extend([(x, area.y), (x, areas.rule)]);
    }
    for y in area.y..=areas.rule {
        cells.extend([(left, y), (right, y)]);
    }
    for position in cells {
        if let Some(cell) = buf.cell_mut(position)
            && "─│╭╮╰╯┬┴├┤".contains(cell.symbol())
        {
            cell.set_style(style);
        }
    }
}

fn tree_title(app: &App) -> Line<'static> {
    let mut spans = vec![Span::raw(" "), Span::styled("beads", theme::accent_bold())];
    let dim = theme::dim();
    if !app.workspace.is_empty() {
        spans.push(Span::styled(format!(" · {}", app.workspace), dim));
    }
    if let Some(tree) = &app.tree {
        let open = tree
            .beads()
            .filter(|b| b.status != beadmux_beads::BeadStatus::Closed)
            .count();
        spans.push(Span::styled(format!(" · {open} open"), dim));
    }
    let agents = app.live_agents();
    if agents > 0 {
        let noun = if agents == 1 { "agent" } else { "agents" };
        spans.push(Span::styled(format!(" · {agents} {noun}"), dim));
    }
    if app.filter.show_closed {
        spans.push(Span::styled(" · all", dim));
    }
    if app.filter.agents_only {
        spans.push(Span::styled(" · agents only", theme::accent()));
    }
    if app.sort != TreeSort::Default {
        spans.push(Span::styled(format!(" · by {}", app.sort.name()), dim));
    }
    if app.beads_error.is_some() {
        spans.push(Span::styled(" · stale", theme::error()));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// Cuts a line to `width` columns.
pub(super) fn fit(line: Line<'static>, width: u16) -> Line<'static> {
    let width = usize::from(width);
    if line.width() <= width {
        return line;
    }
    let mut used = 0;
    let mut spans = Vec::new();
    for span in line.spans {
        let w = span.width();
        if used + w <= width {
            used += w;
            spans.push(span);
        } else {
            let cut = text::truncate(&span.content, width - used);
            spans.push(Span::styled(cut, span.style));
            break;
        }
    }
    Line::from(spans)
}

/// Draws the right panel title (`id · title`) and the view tabs between the
/// columns `left` and `right` (the corner).
fn right_title(app: &App, left: u16, right: u16, y: u16, buf: &mut Buffer) {
    let Some(tabs) = hit::title_tabs(app, left, right) else {
        return;
    };
    let (id, title) = if app.pr_title_selected() {
        let count = app.prs.list.as_ref().map(|l| l.len()).unwrap_or(0);
        (prs::PR_TITLE.to_owned(), open_count(count))
    } else if let Some(pr) = app.selected_pr() {
        let title = match pr {
            PrItem::Open(pr) => pr.title.clone(),
            PrItem::Gone(_) => NOT_LISTED.to_owned(),
        };
        (format!("#{}", pr.number()), title)
    } else {
        match app.selected_bead() {
            Some(bead) => (bead.id.to_string(), bead.title.clone()),
            None => ("Project root".to_owned(), app.workspace.clone()),
        }
    };
    if let Some(line) = &tabs.line {
        let width = u16::try_from(line.width()).unwrap_or(0);
        buf.set_line(tabs.x, y, line, width);
    }
    let title_style = if app.focus.is_some() {
        theme::accent()
    } else {
        Style::new().fg(Color::Reset)
    };
    let mut spans = vec![Span::raw(" "), Span::styled(id, theme::accent())];
    if !title.is_empty() {
        spans.push(Span::styled(" · ", theme::faint()));
        spans.push(Span::styled(title, title_style));
    }
    spans.push(Span::raw(" "));
    let title = Line::from(spans);
    let width = tabs.x.saturating_sub(left + 1);
    buf.set_line(left, y, &fit(title, width), width);
}

/// Draws the right panel. Returns the cursor of the agent pane while the
/// agent has the live focus.
fn right(app: &App, area: Rect, buf: &mut Buffer) -> Option<Cursor> {
    if app.activity_selected() {
        activity::render(app, area, buf);
        return None;
    }
    if app.queue_selected() {
        queue::render(app, area, buf);
        return None;
    }
    if app.deployments_selected() {
        deployments::render(app, area, buf);
        return None;
    }
    if app.selected_id().is_none() && !app.pr_section_selected() {
        let text = if app.tree.is_some() {
            "No bead is selected."
        } else {
            ""
        };
        buf.set_line(
            area.x,
            area.y,
            &Line::styled(text, theme::dim()),
            area.width,
        );
        return None;
    }
    if let Some(status) = app.diff_status() {
        diff::render(app, &status, area, buf);
        return None;
    }
    match app.right_view() {
        PanelView::Agent => agent::render(app, area, buf),
        PanelView::Details => {
            let lines = details::selected_lines(app, area.width);
            let rows = lines
                .iter()
                .skip(app.detail_scroll)
                .take(usize::from(area.height));
            for (y, line) in (area.y..).zip(rows) {
                buf.set_line(area.x, y, line, area.width);
            }
            let hidden = lines
                .len()
                .saturating_sub(app.detail_scroll + usize::from(area.height));
            more(hidden, area, buf);
            None
        }
    }
}

/// Draws the number of lines below the panel `area` on its bottom border.
pub(super) fn more(hidden: usize, area: Rect, buf: &mut Buffer) {
    if hidden > 0 && area.height > 2 {
        let more = Line::styled(format!(" ↓ {hidden} more "), theme::faint());
        let x = area
            .right()
            .saturating_sub(u16::try_from(more.width()).unwrap_or(0));
        buf.set_line(x, area.bottom(), &more, area.width);
    }
}

#[cfg(test)]
mod tests;
