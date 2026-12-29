//! The Delegate window (`O`, ARCHITECTURE 8.21). The start form shows each
//! value that the run gets, before the operator starts it: the project,
//! the scope, the mode, the goal, the agents, the limits and the claimant.
//! The run view shows the report of the run, or what an accept writes.

use std::path::Path;

use beadmux_core::delegate::{RunMode, scope_text};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};

use super::form::radio;
use super::overlay::{dialog, input_span};
use crate::tui::app::{
    App, Ask, DelegateField, DelegateForm, DelegateView, DelegateWindow, RunView,
};
use crate::tui::{summary, text, theme};

/// The width of the start form, with its border.
const FORM_WIDTH: u16 = 84;
/// The largest width of the run view, with its border.
const RUN_WIDTH: u16 = 110;
/// The width of the pointer `› ` in front of a label.
const POINTER: usize = 2;
/// The rows of the screen that the run view does not use: the border of the
/// window, the status bar and one row above and below the window.
const RUN_MARGIN: u16 = 6;

/// Draws the Delegate window. Returns the cursor position when the goal
/// field is active.
pub fn render(
    app: &App,
    window: &DelegateWindow,
    area: Rect,
    buf: &mut Buffer,
) -> Option<Position> {
    match (&window.view, &window.form) {
        (DelegateView::Run(view), _) => {
            run(view, area, buf);
            None
        }
        (DelegateView::Form, Some(form)) => self::form(app, window, form, false, area, buf),
        (DelegateView::Starting, Some(form)) => self::form(app, window, form, true, area, buf),
        _ => {
            let lines = [Line::styled("Reading the delegated runs…", theme::dim())];
            dialog(
                area,
                buf,
                " Delegate ",
                theme::ACCENT_BRIGHT,
                FORM_WIDTH,
                &lines,
            );
            None
        }
    }
}

/// The rows of the form that the operator cannot change.
fn facts(app: &App, window: &DelegateWindow, form: &DelegateForm) -> Vec<(&'static str, String)> {
    let root: &Path = &app.project.root;
    let mut facts = vec![
        (
            "Project",
            summary::home_path(root, app.project.home.as_deref()),
        ),
        ("Scope", scope_text(&form.scope)),
    ];
    if form.mode == RunMode::Implement {
        let (all, open) = form.counts;
        facts.push(("Beads", format!("{all} in the scope, {open} not closed")));
        facts.push((
            "Claimant",
            format!("{} (the bd actor that claims the beads)", window.claimant),
        ));
    }
    facts
}

/// The note below the fields: the boundary of the mode.
fn note(mode: RunMode) -> &'static str {
    match mode {
        RunMode::Plan => {
            "The coordinator is a project session. It proposes beads, and bdm writes a bead only \
             after you accept the proposal. A plan run starts no worker."
        }
        RunMode::Implement => {
            "The coordinator is a project session. It starts each worker in a new git worktree \
             and checks each result. bdm makes no push, no pull request and no merge."
        }
        RunMode::Deliver => {
            "The coordinator is a project session. It makes one proposal from verified beads. bdm \
             makes no merge."
        }
    }
}

/// Draws the start form. `starting`: the start of the run is in progress.
fn form(
    app: &App,
    window: &DelegateWindow,
    form: &DelegateForm,
    starting: bool,
    area: Rect,
    buf: &mut Buffer,
) -> Option<Position> {
    // The border and the padding of the dialog.
    let inner_width = usize::from(FORM_WIDTH.min(area.width.saturating_sub(4))).saturating_sub(4);
    let facts = facts(app, window, form);
    let labels = facts
        .iter()
        .map(|(label, _)| *label)
        .chain(form.fields().into_iter().map(DelegateField::label));
    let label_width = labels.map(text::width).max().unwrap_or(0) + 2;
    let value_x = POINTER + label_width;
    let field = inner_width.saturating_sub(value_x).max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    // One row for each fact, so the cursor row below is correct.
    for (label, value) in facts {
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(POINTER)),
            Span::styled(text::pad(label, label_width), theme::dim()),
            Span::raw(text::truncate(&value, field)),
        ]));
    }
    let mut cursor = None;
    let numbers = |max: u8| (1..=max).map(|n| n.to_string());
    let agents = || form.agents.iter().map(|agent| agent.name.clone());
    for kind in form.fields() {
        let active = kind == form.field && !starting;
        let values = match kind {
            DelegateField::Mode => {
                let names = ["Plan", "Implement"].map(str::to_owned).into_iter();
                radio(names, |i| (i == 0) == (form.mode == RunMode::Plan), field)
            }
            DelegateField::Goal => {
                if active {
                    let column = form
                        .goal
                        .visual_cursor()
                        .saturating_sub(form.goal.visual_scroll(field));
                    cursor = Some((lines.len(), value_x + column));
                }
                vec![vec![input_span(&form.goal, &form.default_goal(), field)]]
            }
            DelegateField::Coordinator => radio(agents(), |i| i == form.coordinator, field),
            DelegateField::Workers => radio(agents(), |i| i == form.worker, field),
            DelegateField::MaxWorkers => radio(
                numbers(form.limits.0),
                |i| i + 1 == usize::from(form.max_workers),
                field,
            ),
            DelegateField::MaxAttempts => radio(
                numbers(form.limits.1),
                |i| i + 1 == usize::from(form.max_attempts),
                field,
            ),
        };
        for (i, value) in values.into_iter().enumerate() {
            let mut spans = if i == 0 {
                let (pointer, style) = if active {
                    ("› ", theme::accent_bold())
                } else {
                    ("  ", theme::dim())
                };
                vec![
                    Span::styled(pointer, theme::accent_bold()),
                    Span::styled(text::pad(kind.label(), label_width), style),
                ]
            } else {
                vec![Span::raw(" ".repeat(value_x))]
            };
            spans.extend(value);
            lines.push(Line::from(spans));
        }
    }
    // The dialog wraps the note. The note is below the fields, so the
    // cursor row stays correct.
    lines.push(Line::default());
    lines.push(Line::styled(note(form.mode), theme::dim()));
    if starting {
        lines.push(Line::styled("Starting the run…", theme::accent_bold()));
    }
    let inner = dialog(
        area,
        buf,
        " Delegate ",
        theme::ACCENT_BRIGHT,
        FORM_WIDTH,
        &lines,
    );
    let (row, column) = cursor?;
    let row = u16::try_from(row).ok().filter(|r| *r < inner.height)?;
    let column = u16::try_from(column).ok().filter(|c| *c < inner.width)?;
    Some(Position::new(inner.x + column, inner.y + row))
}

/// The question of the run view, as lines below the report.
fn question(ask: &Ask) -> Vec<String> {
    match ask {
        Ask::Handoff => {
            vec!["End the run? bdm stops no session and removes no worktree. y/n".to_owned()]
        }
        Ask::Takeover(bead) => vec![format!(
            "Take the bead {bead} over? The run does not touch it again. Its session, its \
             worktree and its claim stay. y/n"
        )],
        Ask::Accept { .. } => {
            vec!["Write these beads and dependencies? The accept starts no session. y/n".to_owned()]
        }
    }
}

/// Draws the run view: the visible lines of the report, then the question
/// or the state of a command.
fn run(view: &RunView, area: Rect, buf: &mut Buffer) {
    let width = RUN_WIDTH.min(area.width.saturating_sub(4));
    let columns = usize::from(width.saturating_sub(4));
    let footer: Vec<Line<'static>> = match &view.ask {
        Some(ask) => question(ask)
            .into_iter()
            .map(|line| Line::styled(line, theme::accent_bold()))
            .collect(),
        None if view.busy => vec![Line::styled("Working…", theme::dim())],
        None => Vec::new(),
    };
    // A long question can use two rows.
    let reserved = u16::try_from(footer.len() * 2 + 1).unwrap_or(u16::MAX);
    let rows = area.height.saturating_sub(RUN_MARGIN + reserved).max(1);
    let shown = view.shown();
    let first = view.scroll.min(shown.len().saturating_sub(1));
    let mut lines: Vec<Line<'static>> = shown
        .iter()
        .skip(first)
        .take(usize::from(rows))
        .map(|line| Line::raw(text::truncate(line, columns)))
        .collect();
    if first + usize::from(rows) < shown.len() {
        let more = shown.len() - first - usize::from(rows);
        lines.push(Line::styled(format!("… {more} more lines"), theme::dim()));
    }
    if !footer.is_empty() {
        lines.push(Line::default());
        lines.extend(footer);
    }
    let run = &view.status.run;
    let title = format!(" Delegated run {} ", run.id);
    dialog(area, buf, &title, theme::ACCENT_BRIGHT, width, &lines);
}

#[cfg(test)]
mod tests;
