//! The report of a delegated run (ARCHITECTURE 8.21): the recovery summary or
//! the report of the run, or what a repair does.

use beadmux_core::decisions::clean_line;
use beadmux_core::delegate::counted;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::overlay::dialog;
use crate::tui::app::{
    DelegateView, DelegateWindow, RunView, TEXT_MARGIN, TEXT_WIDTH, text_columns,
};
use crate::tui::text::DocLine;
use crate::tui::{text, theme};

/// The width of the window before the run is there, with its border.
const LOADING_WIDTH: u16 = 84;
/// The line below the summary when another bead has a repair.
const OTHER_BEAD: &str = "[ and ] show the repairs of the other beads.";

/// Draws the Delegate window.
pub fn render(window: &DelegateWindow, area: Rect, buf: &mut Buffer) {
    match &window.view {
        DelegateView::Run(view) => run(window, view, area, buf),
        DelegateView::Loading => {
            let lines = [Line::styled("Reading the delegated runs…", theme::dim())];
            let color = theme::ACCENT_BRIGHT;
            dialog(area, buf, " Delegate ", color, LOADING_WIDTH, &lines);
        }
    }
}

/// The recovery actions that are possible now, one line for each.
fn recovery_lines(window: &DelegateWindow) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = window
        .recovery_keys()
        .into_iter()
        .map(|action| {
            Line::from(vec![
                Span::styled(action.key, theme::accent_bold()),
                Span::raw(format!("  {}", action.text)),
            ])
        })
        .collect();
    if let Some(refusal) = &window.refusal {
        lines.push(Line::styled(clean_line(refusal), theme::dim()));
    }
    if window.has_other_bead() {
        lines.push(Line::from(Span::styled(OTHER_BEAD, theme::dim())));
    }
    lines
}

/// Draws the run view: the visible lines of the summary or the report, then
/// the question, the state of a command or the recovery actions.
fn run(window: &DelegateWindow, view: &RunView, area: Rect, buf: &mut Buffer) {
    let footer: Vec<Line<'static>> = match &view.ask {
        Some(ask) => {
            let question = format!("{} y/n", ask.plan.question);
            vec![Line::styled(question, theme::accent_bold())]
        }
        None if view.busy => vec![Line::from(Span::styled("Working…", theme::dim()))],
        None => recovery_lines(window),
    };
    let docs: Vec<DocLine> = footer.into_iter().map(|l| DocLine::new(l.spans)).collect();
    let footer = text::wrap(&docs, text_columns(area));
    // The line with the number of hidden rows, and the blank line above the
    // footer.
    let reserved = 1 + footer.len() + usize::from(!footer.is_empty());
    let reserved = u16::try_from(reserved).unwrap_or(u16::MAX);
    let rows = area
        .height
        .saturating_sub(TEXT_MARGIN.saturating_add(reserved))
        .max(1);
    let shown = view.rows(area);
    let first = view.scroll.min(shown.len().saturating_sub(1));
    let mut lines: Vec<Line<'static>> = shown
        .iter()
        .skip(first)
        .take(usize::from(rows))
        .cloned()
        .collect();
    if first + usize::from(rows) < shown.len() {
        let more = shown.len() - first - usize::from(rows);
        lines.push(Line::styled(
            format!("… {}", counted(more, "more line", "more lines")),
            theme::dim(),
        ));
    }
    if !footer.is_empty() {
        lines.push(Line::default());
        lines.extend(footer);
    }
    let run = &view.status.run;
    let title = format!(" Delegated run {} ", run.id);
    dialog(area, buf, &title, theme::ACCENT_BRIGHT, TEXT_WIDTH, &lines);
}

#[cfg(test)]
mod tests;
