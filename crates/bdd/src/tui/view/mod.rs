//! Draws the state. The view reads [`App`] and changes nothing.

mod agent;
mod overlay;
mod status;
mod tree;

use bdd_core::config::PanelView;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use super::app::App;
use super::layout::{self, Areas};
use super::text;
use super::{details, theme};

/// Draws one frame.
pub fn render(app: &App, frame: &mut Frame<'_>) {
    let area = frame.area();
    if !layout::fits(area) {
        let message = text::DocLine::new(vec![Span::styled(
            "The terminal is too small.",
            theme::dim(),
        )]);
        let lines = text::wrap(&[message], usize::from(area.width));
        for (y, line) in (area.y..area.bottom()).zip(&lines) {
            frame.buffer_mut().set_line(area.x, y, line, area.width);
        }
        return;
    }
    let areas = layout::compute(area, app.panel, app.tree_percent);
    let buf = frame.buffer_mut();
    chrome(app, &areas, buf);
    let mut cursor = None;
    if let Some(rect) = areas.tree {
        cursor = tree::render(app, rect, buf);
    }
    if let Some(rect) = areas.right
        && let Some(position) = right(app, rect, buf)
    {
        cursor = Some(position);
    }
    status::render(app, areas.status, buf);
    if let Some(position) = overlay::render(app, area, buf) {
        cursor = Some(position);
    }
    if let Some(position) = cursor {
        frame.set_cursor_position(position);
    }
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
            set(buf, sep, area.y, "┬", theme::border());
            for y in area.y + 1..areas.rule {
                set(buf, sep, y, "│", theme::border());
            }
            set(buf, sep, areas.rule, "┴", theme::border());
            buf.set_line(
                area.x + 1,
                area.y,
                &tree_title(sep - area.x - 2),
                sep - area.x - 2,
            );
            right_title(app, sep + 1, right, area.y, buf);
        }
        (None, true) => {
            let width = area.width.saturating_sub(4);
            buf.set_line(area.x + 1, area.y, &tree_title(width), width);
        }
        (None, false) => right_title(app, area.x + 1, right, area.y, buf),
    }
    if app.focus.is_some() && areas.right.is_some() {
        live_border(areas, buf);
    }
}

/// Draws the border of the right panel in the accent color: the panel has
/// the live focus.
fn live_border(areas: &Areas, buf: &mut Buffer) {
    let area = areas.frame;
    let left = areas.separator.unwrap_or(area.x);
    let right = area.x + area.width - 1;
    let mut cells: Vec<(u16, u16)> = Vec::new();
    for x in left..=right {
        cells.extend([(x, area.y), (x, areas.rule)]);
    }
    for y in area.y..=areas.rule {
        cells.extend([(left, y), (right, y)]);
    }
    for position in cells {
        // The titles stay in their colors.
        if let Some(cell) = buf.cell_mut(position)
            && "─│╭╮╰╯┬┴├┤".contains(cell.symbol())
        {
            cell.set_style(theme::accent());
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
            .filter(|b| b.status != bdd_beads::BeadStatus::Closed)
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
    if app.beads_error.is_some() {
        spans.push(Span::styled(" · stale", theme::error()));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// Cuts a line to `width` columns.
fn fit(line: Line<'static>, width: u16) -> Line<'static> {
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
    let view = app.right_view();
    let has_agent = app.selected_session().is_some();
    let project = app.project_selected();
    let tab = |name: &'static str, this: PanelView| {
        let unused = match this {
            PanelView::Agent => !has_agent,
            PanelView::Details => project,
        };
        let style = if unused {
            theme::faint()
        } else if view == this {
            theme::accent_bold()
        } else {
            theme::dim()
        };
        Span::styled(name, style)
    };
    let tabs = if app.focus.is_some() {
        let badge = Style::new()
            .fg(Color::Black)
            .bg(theme::ACCENT)
            .add_modifier(Modifier::BOLD);
        Line::from(vec![
            Span::raw(" "),
            Span::styled(" LIVE ", badge),
            Span::raw(" "),
        ])
    } else {
        Line::from(vec![
            Span::raw(" "),
            tab("Agent", PanelView::Agent),
            Span::styled(" │ ", theme::border()),
            tab("Details", PanelView::Details),
            Span::raw(" "),
        ])
    };
    let (id, title) = match app.selected_bead() {
        Some(bead) => (bead.id.to_string(), bead.title.clone()),
        None if project => ("Project root".to_owned(), app.workspace.clone()),
        None => return,
    };
    let tabs_width = u16::try_from(tabs.width()).unwrap_or(0);
    let tabs_x = right.saturating_sub(tabs_width);
    if tabs_x > left + 4 {
        buf.set_line(tabs_x, y, &tabs, tabs_width);
    }
    let title_style = if app.focus.is_some() {
        theme::accent()
    } else {
        Style::new().fg(Color::Reset)
    };
    let title = Line::from(vec![
        Span::raw(" "),
        Span::styled(id, theme::accent()),
        Span::styled(" · ", theme::faint()),
        Span::styled(title, title_style),
        Span::raw(" "),
    ]);
    let width = tabs_x.saturating_sub(left + 1);
    buf.set_line(left, y, &fit(title, width), width);
}

/// Draws the right panel. Returns the cursor of the agent pane while the
/// agent has the live focus.
fn right(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let Some(id) = app.selected_id() else {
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
    };
    match app.right_view() {
        PanelView::Agent => agent::render(app, area, buf),
        PanelView::Details => {
            let lines = details::lines(app, id, area.width);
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
            if hidden > 0 && area.height > 2 {
                let more = Line::styled(format!(" ↓ {hidden} more "), theme::faint());
                let x = area
                    .right()
                    .saturating_sub(u16::try_from(more.width()).unwrap_or(0));
                buf.set_line(x, area.bottom(), &more, area.width);
            }
            None
        }
    }
}

#[cfg(test)]
mod tests;
