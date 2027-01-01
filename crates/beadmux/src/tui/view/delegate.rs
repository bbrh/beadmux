//! The Delegate window (`O`, ARCHITECTURE 8.21): the recovery summary or the
//! report of the run, or what an accept or a recovery action does.

use beadmux_core::delegate::{RunMode, RunRecord, counted};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::overlay::dialog;
use crate::delegate::{REJECT_QUESTION, reject_text};
use crate::tui::app::{
    Ask, DelegateView, DelegateWindow, RunView, TEXT_MARGIN, TEXT_WIDTH, text_columns,
};
use crate::tui::text::DocLine;
use crate::tui::{text, theme};

/// The width of the window before the run is there, with its border.
const LOADING_WIDTH: u16 = 84;
/// The line below the summary when a bead that is not selected needs a
/// recovery action.
const OTHER_BEAD: &str =
    "To recover another bead: close the window, select the bead in the tree and press O.";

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

/// The question of the run view, as lines below the report.
fn question(ask: &Ask, run: &RunRecord) -> Vec<String> {
    match ask {
        Ask::Handoff => {
            vec!["End the run? bdm stops no session and removes no worktree. y/n".to_owned()]
        }
        Ask::Reject => vec![reject_text(&run.id), format!("{REJECT_QUESTION} y/n")],
        Ask::Takeover(bead) if run.mode == RunMode::Deliver => vec![format!(
            "Take the bead {bead} over? The proposal is not ready until you verify the bead. Its \
             session, its worktree and its claim stay. y/n"
        )],
        Ask::Takeover(bead) => vec![format!(
            "Take the bead {bead} over? The run does not touch it again. Its session, its \
             worktree and its claim stay. y/n"
        )],
        Ask::Accept { .. } => {
            vec!["Write these beads and dependencies? The accept starts no session. y/n".to_owned()]
        }
        Ask::Recover { plan, .. } => vec![format!("{} y/n", plan.question)],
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
    if window.other_bead_recovers() {
        lines.push(Line::from(Span::styled(OTHER_BEAD, theme::dim())));
    }
    lines
}

/// Draws the run view: the visible lines of the summary or the report, then
/// the question, the state of a command or the recovery actions.
fn run(window: &DelegateWindow, view: &RunView, area: Rect, buf: &mut Buffer) {
    let footer: Vec<Line<'static>> = match &view.ask {
        Some(ask) => question(ask, &view.status.run)
            .into_iter()
            .map(|line| Line::from(Span::styled(line, theme::accent_bold())))
            .collect(),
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
