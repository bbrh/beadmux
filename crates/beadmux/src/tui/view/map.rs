//! Draws the map of the beads in the right panel (ARCHITECTURE 9.13): one
//! status glyph for each bead, then the highlighted bead and its nearest
//! beads.

use beadmux_beads::{Bead, BeadId, BeadStatus};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::App;
use crate::tui::map;
use crate::tui::theme;

/// The title of the map in the right panel: the number of beads with a
/// cell, and the number of beads without one.
pub fn title(app: &App) -> String {
    let Some(grid) = app.map_grid() else {
        return String::new();
    };
    let total = app.map.data.as_ref().map_or(0, |d| d.points.len());
    let shown = (0..total).filter(|&i| grid.cell(i).is_some()).count();
    let noun = if shown == 1 { "bead" } else { "beads" };
    match grid.hidden() {
        0 => format!("{shown} {noun}"),
        hidden => format!("{shown} {noun} · {hidden} not shown"),
    }
}

/// The glyph of a bead on the map. A closed bead is faint.
fn glyph(app: &App, bead: &Bead) -> (char, Style) {
    let blocked = app.tree.as_ref().is_some_and(|t| t.is_blocked(&bead.id));
    let (glyph, style) = theme::bead_status(bead.status, blocked);
    if bead.status == BeadStatus::Closed {
        (glyph, theme::faint())
    } else {
        (glyph, style)
    }
}

pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let (Some(tree), Some(data)) = (&app.tree, &app.map.data) else {
        if app.map_loading() {
            let line = Line::styled("Making the map of the beads…", theme::faint());
            buf.set_line(area.x, area.y, &line, area.width);
        }
        return;
    };
    let Some(grid) = app.map_grid() else {
        return;
    };
    if data.points.is_empty() {
        let line = Line::styled("The workspace has no beads.", theme::dim());
        buf.set_line(area.x, area.y, &line, area.width);
        return;
    }
    let cursor = app.map_cursor();
    let near: &[(BeadId, f64)] = cursor.map_or(&[], |(point, _)| &data.points[point].near);
    for (i, point) in data.points.iter().enumerate() {
        let (Some((column, line)), Some(bead)) = (grid.cell(i), tree.bead(&point.id)) else {
            continue;
        };
        let (glyph, mut style) = glyph(app, bead);
        if near.iter().any(|(id, _)| *id == point.id) {
            style = theme::accent_bold();
        }
        if cursor.is_some_and(|(at, _)| at == i) {
            style = if app.map.focus {
                Style::new().fg(Color::Black).bg(theme::ACCENT)
            } else {
                style.bg(theme::SELECTION_BG)
            }
            .add_modifier(Modifier::BOLD);
        }
        if let Some(cell) = buf.cell_mut((area.x + column, area.y + line)) {
            cell.set_char(glyph).set_style(style);
        }
    }
    let (map_height, info) = map::split(area.height);
    let Some((_, bead)) = cursor else {
        return;
    };
    let bead_line = |bead: &Bead, lead: Vec<Span<'static>>| {
        let (glyph, style) = glyph(app, bead);
        let mut spans = lead;
        spans.extend([
            Span::styled(glyph.to_string(), style),
            Span::raw(" "),
            Span::styled(bead.id.to_string(), theme::accent()),
            Span::styled(" · ", theme::faint()),
            Span::raw(bead.title.clone()),
        ]);
        super::fit(Line::from(spans), area.width)
    };
    // The selected bead is on the last line of a small panel, else below an
    // empty line.
    let first = area.y + map_height + info.saturating_sub(1).min(1);
    if info > 0 {
        buf.set_line(area.x, first, &bead_line(bead, Vec::new()), area.width);
    }
    let rows = (first + 1..area.bottom()).zip(near);
    for (y, (id, cosine)) in rows {
        let Some(bead) = tree.bead(id) else { continue };
        let lead = vec![Span::styled(format!("  {cosine:.2} "), theme::dim())];
        buf.set_line(area.x, y, &bead_line(bead, lead), area.width);
    }
}
