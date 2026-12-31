//! The Delegate window (`O`, ARCHITECTURE 8.21). The start form shows each
//! value that the run gets, before the operator starts it: the project,
//! the scope, the mode, the goal, the agents, the limits and the claimant.
//! The run view shows the recovery summary or the report of the run, or
//! what an accept or a recovery action does.

use std::path::Path;

use beadmux_core::decisions::one_line;
use beadmux_core::delegate::{RunMode, RunRecord, counted, scope_text};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};

use super::form::radio;
use super::overlay::{dialog, input_span};
use crate::delegate::{LATER_COMMITS, REJECT_QUESTION, reject_text};
use crate::tui::app::{
    App, Ask, DelegateField, DelegateForm, DelegateView, DelegateWindow, DeliverForm, RunView,
    StartQuestion, TEXT_MARGIN, TEXT_WIDTH, text_columns,
};
use crate::tui::text::DocLine;
use crate::tui::{summary, text, theme};

/// The width of the start form, with its border.
const FORM_WIDTH: u16 = 84;
/// The width of the pointer `› ` in front of a label.
const POINTER: usize = 2;
/// The line below the summary when a bead that is not selected needs a
/// recovery action.
const OTHER_BEAD: &str =
    "To recover another bead: close the window, select the bead in the tree and press O.";

/// The note below the fields of a run with a profile for each bead.
const ROUTES: &str = "bdm selects the profile of each worker from your lists and the usage \
    limits. Enter starts nothing: it shows the profiles to approve first.";

/// Draws the Delegate window. Returns the cursor position when a text field
/// is active.
pub fn render(
    app: &App,
    window: &DelegateWindow,
    area: Rect,
    buf: &mut Buffer,
) -> Option<Position> {
    match (&window.view, &window.form) {
        (DelegateView::Run(view), _) => {
            run(window, view, area, buf);
            None
        }
        (DelegateView::Confirm(view), _) => {
            start_question(view, area, buf);
            None
        }
        (DelegateView::Form, Some(form)) => self::form(app, window, form, None, area, buf),
        (DelegateView::Checking, Some(form)) => {
            let text = "Reading the start text…";
            self::form(app, window, form, Some(text), area, buf)
        }
        (DelegateView::Starting, Some(form)) => {
            let text = "Starting the run…";
            self::form(app, window, form, Some(text), area, buf)
        }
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
        ("Scope", scope_text(&form.run_scope())),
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
            "The coordinator is a project session. It makes one proposal from the verified beads. \
             bdm makes no merge. Enter starts nothing: it shows the start text first."
        }
    }
}

/// The lines about the publishing of a deliver run, below the fields: the
/// push URL of the selected remote and the sentence about later commits. The
/// start text has the full authorization.
fn publishing(form: &DelegateForm) -> Vec<Line<'static>> {
    let Some(deliver) = form.delivers() else {
        return Vec::new();
    };
    let Some(remote) = deliver.remote() else {
        let text = "Publishing is off: the proposal stays on this computer.";
        return vec![Line::default(), Line::styled(text, theme::dim())];
    };
    let url = match &remote.url {
        Ok(url) => format!("The run can publish to {}", one_line(url)),
        Err(reason) => one_line(reason),
    };
    vec![
        Line::default(),
        Line::styled(url, theme::accent_bold()),
        Line::styled(LATER_COMMITS, theme::accent_bold()),
    ]
}

/// Draws the start form. `busy`: the text of the step that is in progress.
fn form(
    app: &App,
    window: &DelegateWindow,
    form: &DelegateForm,
    busy: Option<&'static str>,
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
        let active = kind == form.field && busy.is_none();
        let deliver = form.delivers();
        let values = match kind {
            DelegateField::Mode => {
                let modes = form.modes();
                let names = modes.iter().map(|mode| mode_name(*mode).to_owned());
                radio(names, |i| modes[i] == form.mode, field)
            }
            DelegateField::Goal | DelegateField::Base | DelegateField::Target => {
                let Some((input, default)) = form.text(kind) else {
                    continue;
                };
                if active {
                    let column = input
                        .visual_cursor()
                        .saturating_sub(input.visual_scroll(field));
                    cursor = Some((lines.len(), value_x + column));
                }
                vec![vec![input_span(input, &one_line(&default), field)]]
            }
            DelegateField::Source => {
                let source = deliver.and_then(|deliver| {
                    let count = deliver.options.sources.len();
                    let (number, source) = deliver.source()?;
                    let beads = source.beads.len();
                    Some(format!(
                        "{} ({number} of {count}), verified beads: {beads}",
                        source.run
                    ))
                });
                let source = text::truncate(&source.unwrap_or_default(), field);
                vec![vec![Span::styled(source, theme::accent_bold())]]
            }
            DelegateField::Publishing => {
                let remotes = deliver.map_or(&[][..], |deliver| &deliver.options.remotes);
                let selected = deliver.and_then(DeliverForm::remote);
                let names = remotes.iter().map(|remote| one_line(&remote.name));
                let names = std::iter::once("Off".to_owned()).chain(names);
                let on = |i: usize| i.checked_sub(1).map(|i| &remotes[i]) == selected;
                radio(names, on, field)
            }
            DelegateField::Coordinator => radio(agents(), |i| i == form.coordinator, field),
            DelegateField::Profiles => {
                let names = ["One agent for all workers", "A profile for each bead"];
                let selected = usize::from(form.routes());
                radio(
                    names.map(str::to_owned).into_iter(),
                    |i| i == selected,
                    field,
                )
            }
            DelegateField::Workers | DelegateField::Reviews => {
                radio(agents(), |i| i == form.worker, field)
            }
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
    lines.extend(publishing(form));
    lines.push(Line::default());
    lines.push(Line::styled(note(form.mode), theme::dim()));
    if form.routes() {
        lines.push(Line::styled(ROUTES, theme::dim()));
    }
    if let Some(busy) = busy {
        lines.push(Line::styled(busy, theme::accent_bold()));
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

/// The name of a mode in the form.
fn mode_name(mode: RunMode) -> &'static str {
    match mode {
        RunMode::Plan => "Plan",
        RunMode::Implement => "Implement",
        RunMode::Deliver => "Deliver",
    }
}

/// Draws the start text of a run. The question shows only when the
/// end of the text is visible, because `y` works only then.
fn start_question(view: &StartQuestion, area: Rect, buf: &mut Buffer) {
    let rows = view.rows(area);
    let page = StartQuestion::page(area);
    let first = view.scroll.min(view.last(area));
    let hidden = rows.len().saturating_sub(first + page);
    let mut lines: Vec<Line<'static>> = rows.into_iter().skip(first).take(page).collect();
    if hidden > 0 {
        let lines_left = counted(hidden, "more line", "more lines");
        let more = format!("… {lines_left}. Scroll to the end to start the run.");
        lines.push(Line::styled(more, theme::accent_bold()));
    } else {
        lines.push(Line::default());
        let question = format!("{} y/n", view.plan.question());
        lines.push(Line::styled(question, theme::accent_bold()));
    }
    let title = match view.plan.new.mode {
        RunMode::Deliver => " Start a deliver run ",
        RunMode::Plan | RunMode::Implement => " Start an implement run ",
    };
    dialog(area, buf, title, theme::ACCENT_BRIGHT, TEXT_WIDTH, &lines);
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
