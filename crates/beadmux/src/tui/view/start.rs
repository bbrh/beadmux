//! The start window (`t`, ARCHITECTURE 9.5): one row for each field, with
//! the label and the choices as radio buttons. Below the branch field, a
//! dim line gives the session name and the worktree directory that come
//! from the branch. Below the effort field, a line tells when the setting
//! has a level that the agent does not have.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};

use super::form::radio;
use super::overlay::{dialog, input_span};
use crate::tui::app::{StartField, StartForm, StartRow, label};
use crate::tui::{text, theme};

/// The width of the start window, with its border: the effort levels of
/// Codex fit in one row.
const WIDTH: u16 = 76;
/// The width of the pointer `› ` in front of a label.
const POINTER: usize = 2;

/// Draws the start window. Returns the cursor position when the branch
/// field is active.
pub fn render(form: &StartForm, area: Rect, buf: &mut Buffer) -> Option<Position> {
    // The border and the padding of the dialog.
    let inner_width = usize::from(WIDTH.min(area.width.saturating_sub(4))).saturating_sub(4);
    let label_width = [
        StartField::Start,
        StartField::Effort,
        StartField::Directory,
        StartField::Branch,
        StartField::Prompt,
    ]
    .iter()
    .map(|f| text::width(f.label()))
    .max()
    .unwrap_or(0)
        + 2;
    let value_x = POINTER + label_width;
    let field = inner_width.saturating_sub(value_x).max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cursor = None;
    for kind in form.fields() {
        let active = kind == form.field;
        let values = match kind {
            StartField::Start => {
                let names = form
                    .agents
                    .iter()
                    .map(|a| a.name.clone())
                    .chain(std::iter::once("Terminal".to_owned()));
                radio(names, |i| i == form.start, field)
            }
            StartField::Effort => efforts(form, field),
            StartField::Directory => directories(form, field),
            StartField::Branch => {
                if active {
                    let column = form
                        .branch
                        .visual_cursor()
                        .saturating_sub(form.branch.visual_scroll(field));
                    cursor = Some((lines.len(), value_x + column));
                }
                let note = match form.session_name() {
                    Some(name) => Span::styled(
                        text::truncate(&format!("session and worktree {name}"), field),
                        theme::dim(),
                    ),
                    None => Span::styled(
                        text::truncate("use prefix/name, for example bug/abc-123", field),
                        theme::error(),
                    ),
                };
                vec![
                    vec![input_span(&form.branch, &form.default_branch, field)],
                    vec![note],
                ]
            }
            StartField::Prompt => {
                let first = match form.row() {
                    StartRow::Review => "Review prompt",
                    StartRow::Bead | StartRow::Project => "Bead prompt",
                };
                let names = [first, "Empty"].map(str::to_owned).into_iter();
                radio(names, |i| (i == 0) == form.prompt, field)
            }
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
    let title = match form.row() {
        StartRow::Project => " Start in the project root ".to_owned(),
        StartRow::Bead | StartRow::Review => format!(" Start on {} ", label(&form.bead)),
    };
    let inner = dialog(area, buf, &title, theme::ACCENT_BRIGHT, WIDTH, &lines);
    let (row, column) = cursor?;
    let row = u16::try_from(row).ok().filter(|r| *r < inner.height)?;
    let column = u16::try_from(column).ok().filter(|c| *c < inner.width)?;
    Some(Position::new(inner.x + column, inner.y + row))
}

/// The choices of the effort field: the default of the agent, then its
/// levels. A setting with a level that the agent does not have selects no
/// choice and gives a line with the setting.
fn efforts(form: &StartForm, field: usize) -> Vec<Vec<Span<'static>>> {
    let Some(agent) = form.agent() else {
        return Vec::new();
    };
    let names = std::iter::once("Default".to_owned()).chain(agent.efforts.iter().cloned());
    let mut rows = radio(names, |i| form.effort == Some(i), field);
    if form.effort.is_none()
        && let Some(effort) = &agent.effort
    {
        let note = format!("not valid: agents.{}.effort = {effort:?}", agent.id);
        rows.push(vec![Span::styled(
            text::truncate(&note, field),
            theme::error(),
        )]);
    }
    rows
}

/// The choices of the directory field. A project session and a review
/// agent have one fixed choice.
fn directories(form: &StartForm, field: usize) -> Vec<Vec<Span<'static>>> {
    const NEW: &str = "New worktree";
    const ROOT: &str = "Project root";
    if form.terminal() {
        let names = form.dirs.iter().map(|dir| {
            let name = if dir.root {
                ROOT.to_owned()
            } else {
                dir.name()
            };
            text::truncate(&name, field.saturating_sub(2))
        });
        return radio(names, |i| i == form.dir, field);
    }
    let (names, selected): (&[&str], usize) = match form.row() {
        StartRow::Bead if form.worktree => (&[NEW, ROOT], 0),
        StartRow::Bead => (&[NEW, ROOT], 1),
        StartRow::Project => (&[ROOT], 0),
        StartRow::Review => (&[NEW], 0),
    };
    let names = names.iter().map(|name| (*name).to_owned());
    radio(names, |i| i == selected, field)
}
