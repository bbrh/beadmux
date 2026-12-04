//! The tree panel.

use bdd_beads::{BeadTree, TreeRow};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::{App, Overlay};
use crate::tui::mark::AgentMark;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// Draws the tree. Returns the cursor position when the filter input is open.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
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
    let visible = rows.iter().skip(app.tree_offset).take(usize::from(height));
    for (y, row) in (area.y..).zip(visible) {
        let is_selected = selected == Some(&row.id);
        let line = row_line(tree, row, id_width, usize::from(area.width), is_selected);
        if is_selected {
            let band = Rect::new(area.x.saturating_sub(1), y, area.width + 2, 1);
            buf.set_style(band, Style::new().bg(theme::SELECTION_BG));
        }
        buf.set_line(area.x, y, &line, area.width);
    }
    if app.filter_line() {
        return filter_line(app, Rect::new(area.x, area.y + height, area.width, 1), buf);
    }
    None
}

fn row_line(
    tree: &BeadTree<AgentMark>,
    row: &TreeRow<AgentMark>,
    id_width: usize,
    width: usize,
    selected: bool,
) -> Line<'static> {
    let Some(bead) = tree.bead(&row.id) else {
        return Line::default();
    };
    let dimmed = row.dimmed;
    let tone = |style: Style| if dimmed { theme::faint() } else { style };
    let expand = match (row.has_children, row.expanded) {
        (true, true) => "▾ ",
        (true, false) => "▸ ",
        (false, _) => "  ",
    };
    let (glyph, status_style) = theme::bead_status(bead.status, row.blocked);
    let id_style = if selected {
        Style::new()
            .fg(theme::ACCENT_BRIGHT)
            .add_modifier(Modifier::BOLD)
    } else {
        theme::dim()
    };
    let mut left = vec![
        Span::raw("  ".repeat(row.depth)),
        Span::styled(expand, theme::dim()),
        Span::styled(format!("{glyph} "), tone(status_style)),
        Span::styled(
            format!("P{} ", bead.priority),
            tone(theme::priority(bead.priority)),
        ),
        Span::styled(text::pad(row.id.as_str(), id_width + 2), tone(id_style)),
    ];
    let marks = marks(row);
    let used: usize = left.iter().map(Span::width).sum();
    let marks_width: usize = marks.iter().map(Span::width).sum();
    let room = width.saturating_sub(used + marks_width + usize::from(marks_width > 0));
    let title_style = if selected {
        Style::new().add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let title = text::truncate(&bead.title, room);
    let gap = room.saturating_sub(text::width(&title)) + usize::from(marks_width > 0);
    left.push(Span::styled(title, tone(title_style)));
    left.push(Span::raw(" ".repeat(gap)));
    left.extend(marks);
    Line::from(left)
}

/// The agent glyph of the bead and the roll-up counts of its subtree, for
/// example `● ●1 ◆1`. The glyph shows the most urgent session. With more
/// than one session, the number of sessions follows: `◆×2`.
fn marks(row: &TreeRow<AgentMark>) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if let Some(mark) = row.marks.first() {
        let glyph = match row.marks.len() {
            1 => mark.0.glyph().to_string(),
            n => format!("{}×{n}", mark.0.glyph()),
        };
        spans.push(Span::styled(glyph, theme::agent(mark.0)));
    }
    let mut groups: Vec<(char, usize, Style)> = Vec::new();
    for &(mark, count) in row.descendants.counts() {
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
