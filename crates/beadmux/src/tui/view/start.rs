//! The start window (`t`, ARCHITECTURE 9.5): one row for each field, with
//! the label and the choices as radio buttons. Below the branch field, a
//! dim line gives the session name and the worktree directory that come
//! from the branch. The active model field has a text filter and a window of
//! rows around the selected model. Below the effort field, a line tells when
//! the setting has a level that the agent does not have. Below the profile
//! field, a line gives the agent, the model and the effort of the profile, and
//! a line the result of its check. Below the fields of the task, the lines give
//! the recommended profile and the reasons. For the picked
//! beads, the title gives their number, and the window has no terminal and
//! no branch field.
//!
//! For a bead, the fields below `Advanced` are hidden at first, and a row tells
//! the steps and where the work stops. The plan of a workflow or of a
//! coordinated run is a text of its own with the question.

mod work;

use beadmux_core::decisions::clean_line;
use beadmux_core::delegate::counted;
use beadmux_core::promote::{NONE, StartValues};
use beadmux_core::routing::{Complexity, ProfileCheck};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::capacity::tone_style;
use super::fields::{Rows, input_cursor, radio};
use super::overlay::{dialog, input_span, mark_hidden};
use crate::promotion::route_of;
use crate::recommend;
use crate::tui::app::{
    ModelList, ModelOption, Reader, StartField, StartForm, StartQuestion, StartRow, StartView,
    TEXT_WIDTH, label, no_model_text,
};
use crate::tui::text::DocLine;
use crate::tui::{text, theme};

/// The width of the start window, with its border: the effort levels of
/// Codex fit in one row.
const WIDTH: u16 = 76;
/// The most rows with model choices while the model field is active.
const MODEL_ROWS: usize = 4;
/// The note of the task until the limits are there.
const READING: &str = "reading the usage limits…";
/// The note of the field "Finish at" until the holds are there.
const PLANNING: &str = "reading the branches for the plan…";
/// The last line of a recommendation while Codex has a question.
const ASKING: &str = "asking Codex for new limits…";
/// The note of the model field until the list is there.
const LOADING: &str = "loading the model list…";

/// Draws the start window. Returns the cursor position when a text field is
/// active.
pub fn render(form: &StartForm, area: Rect, buf: &mut Buffer) -> Option<Position> {
    if let StartView::Question(view) = &form.view {
        question(view, area, buf);
        return None;
    }
    let rows = form_rows(form, area);
    let height = form_height(area);
    let top = rows.top(form.scroll, height);
    let below = rows.lines.len().saturating_sub(top + height);
    let shown = &rows.lines[top..rows.lines.len() - below];
    let verb = match form.steps().is_some_and(|steps| steps.simulates) {
        true => "Simulate",
        false => "Start",
    };
    let title = match (&form.picked, form.row()) {
        (Some(beads), _) => format!(" {verb} on {} ", beads.title()),
        (None, StartRow::Project) => " Start in the project root ".to_owned(),
        (None, _) => format!(" {verb} on {} ", label(&form.bead)),
    };
    let inner = dialog(area, buf, &title, theme::ACCENT_BRIGHT, WIDTH, shown);
    mark_hidden(inner, buf, top, below);
    rows.position(inner, top)
}

/// The most rows of the form on the screen, without the border.
fn form_height(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(4)).max(1)
}

/// The first row of the form after `PgDn` (`down`) or `PgUp`. One row of the
/// last page stays.
pub fn scrolled(form: &StartForm, screen: Rect, down: bool) -> usize {
    let rows = form_rows(form, screen);
    let height = form_height(screen);
    let top = rows.top(form.scroll, height);
    let step = height.saturating_sub(1).max(1);
    if down {
        (top + step).min(rows.lines.len().saturating_sub(height))
    } else {
        top.saturating_sub(step)
    }
}

fn question(view: &StartQuestion, area: Rect, buf: &mut Buffer) {
    let question = format!("{} y/n", view.question());
    plan_dialog(
        &view.text,
        view.title(),
        &question,
        view.is_simulation(),
        area,
        buf,
    );
}

/// Draws a plan. The question shows only when the end of the text is visible,
/// because `y` works only then. A simulation has its own color.
pub(super) fn plan_dialog(
    text: &Reader,
    title: &str,
    question: &str,
    is_simulation: bool,
    area: Rect,
    buf: &mut Buffer,
) {
    let rows = text.rows(area);
    let page = Reader::page(area);
    let first = text.scroll.min(text.last(area));
    let hidden = rows.len().saturating_sub(first + page);
    let mut lines: Vec<Line<'static>> = rows.into_iter().skip(first).take(page).collect();
    let (color, style) = match is_simulation {
        true => (theme::TEAL, theme::sent()),
        false => (theme::ACCENT_BRIGHT, theme::accent_bold()),
    };
    if hidden > 0 {
        let left = counted(hidden, "more line", "more lines");
        let more = format!("… {left}. Scroll to the end to answer.");
        lines.push(Line::styled(more, style));
    } else {
        lines.push(Line::default());
        lines.push(Line::styled(question.to_owned(), style));
    }
    dialog(area, buf, title, color, TEXT_WIDTH, &lines);
}

/// The rows of the form in the width of the screen.
fn form_rows(form: &StartForm, area: Rect) -> Rows {
    // The border and the padding of the dialog.
    let inner_width = usize::from(WIDTH.min(area.width.saturating_sub(4))).saturating_sub(4);
    let labels = [
        StartField::Start,
        StartField::Profile,
        StartField::Model,
        StartField::Effort,
        StartField::Directory,
        StartField::Branch,
        StartField::Promote,
        StartField::Prompt,
        StartField::Files,
    ];
    let labels = labels.into_iter().chain(form.fields());
    let mut rows = Rows::new(labels.map(StartField::label), inner_width);
    let field = rows.field;
    let fields = form.fields();
    for (at, &kind) in fields.iter().enumerate() {
        // The steps and the end of the work come before the other settings.
        if kind == StartField::Advanced {
            work::facts(form, &mut rows);
        }
        let active = kind == form.field && matches!(form.view, StartView::Form);
        let input = match kind {
            StartField::Model => Some(&form.filter),
            StartField::Branch => Some(&form.branch),
            kind => work::input(form, kind),
        };
        let cursor = input.map(|input| input_cursor(input, field));
        let values = match kind {
            StartField::Start => {
                let terminal = form.has_terminal().then(|| "Terminal".to_owned());
                let names = form.agents.iter().map(|a| a.name.clone()).chain(terminal);
                radio(names, |i| i == form.start, field)
            }
            StartField::Task => task(form, field),
            StartField::Complexity => complexity(form, field),
            StartField::Profile => profiles(form, field),
            StartField::Model => models(form, active, field),
            StartField::Effort => efforts(form, field),
            StartField::Directory => directories(form, field),
            StartField::Branch => {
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
            StartField::Promote if form.picked.is_some() => work::stages(form, field),
            StartField::Promote => {
                let mut rows = promotion(&form.values, form.promote, field, field);
                rows.extend(plan(form, field));
                rows
            }
            StartField::Prompt => {
                let first = match form.row() {
                    StartRow::Review => "Review prompt",
                    StartRow::Bead | StartRow::Project | StartRow::Picked | StartRow::Linear => {
                        "Bead prompt"
                    }
                };
                let names = [first, "Empty"].map(str::to_owned).into_iter();
                radio(names, |i| (i == 0) == form.prompt, field)
            }
            StartField::Files => {
                let names = ["Locked", "Unlocked"].map(str::to_owned).into_iter();
                let mut rows = radio(names, |i| (i == 1) == form.unlock, field);
                let text = if form.unlock {
                    "the agent can change the files in the project root"
                } else {
                    "read-only, except .beads, .git and .bdm"
                };
                rows.push(note(text, theme::dim(), field));
                rows
            }
            kind => work::values(form, kind, field),
        };
        rows.push(kind.label(), active, cursor, values);
        if at + 1 == fields.len() && !fields.contains(&StartField::Advanced) {
            work::facts(form, &mut rows);
        }
    }
    work::notes(form, &mut rows, inner_width);
    rows
}

/// The rows of the task field: `None` and the types.
fn task(form: &StartForm, field: usize) -> Vec<Vec<Span<'static>>> {
    let Some(task) = &form.task else {
        return Vec::new();
    };
    let names = std::iter::once("None".to_owned()).chain(task.types.iter().cloned());
    let selected = task.kind.map_or(0, |index| index + 1);
    radio(names, |i| i == selected, field)
}

/// The rows of the complexity field, then the recommendation. All its lines
/// show while a field of the task is active, else only the first one.
fn complexity(form: &StartForm, field: usize) -> Vec<Vec<Span<'static>>> {
    let Some(task) = &form.task else {
        return Vec::new();
    };
    let names = Complexity::ALL.iter().map(ToString::to_string);
    let selected = |i: usize| Complexity::ALL.get(i) == Some(&task.complexity);
    let mut rows = radio(names, selected, field);
    let Some(answer) = form.recommendation() else {
        rows.push(note(READING, theme::dim(), field));
        return rows;
    };
    if !matches!(form.field, StartField::Task | StartField::Complexity) {
        let title = recommend::title(&answer);
        rows.push(note(&title.text, tone_style(title.tone), field));
        return rows;
    }
    let docs: Vec<DocLine> = recommend::view(&answer)
        .into_iter()
        .map(|line| {
            let text = format!("{}{}", " ".repeat(line.indent), line.text);
            DocLine::new(vec![Span::styled(text, tone_style(line.tone))]).indented(line.indent)
        })
        .collect();
    let lines = text::wrap(&docs, field).into_iter();
    rows.extend(lines.map(|line| line.spans));
    if task.refreshing() {
        rows.push(note(ASKING, theme::dim(), field));
    }
    rows
}

/// The rows of the profile field: `None` and the names. Below, a line gives
/// the three values of the profile, and a line tells when the profile cannot
/// start or `bdm` could not check it. After a change of one of the values, a
/// line tells that the profile does not apply.
fn profiles(form: &StartForm, field: usize) -> Vec<Vec<Span<'static>>> {
    let names = form.profiles.iter().map(|(name, _)| name.clone());
    let selected = form.profile_index().map_or(0, |index| index + 1);
    let names = std::iter::once("None".to_owned()).chain(names);
    let mut rows = radio(names, |i| i == selected, field);
    let mut line = |text: String, style| {
        let text = DocLine::new(vec![Span::styled(text, style)]);
        rows.extend(
            text::wrap(&[text], field)
                .into_iter()
                .map(|line| line.spans),
        );
    };
    if let Some((_, profile)) = form.profile() {
        line(profile.to_string(), theme::dim());
    }
    match form.profile_check() {
        Some(ProfileCheck::Unsupported(reason)) => {
            line(format!("not supported: {reason}"), theme::error());
        }
        Some(ProfileCheck::NotChecked(reason)) => {
            line(format!("not checked: {reason}"), theme::dim());
        }
        Some(ProfileCheck::Supported) | None => {}
    }
    if let Some(name) = form.left_profile() {
        let text = format!("{name} does not apply: you changed its values");
        line(text, theme::error());
    }
    rows
}

/// The rows of the model field. The active field shows the filter, the
/// choices that match it and a line about the selected model. While another
/// field is active, the choices have one row. A last line tells why there is
/// no list.
fn models(form: &StartForm, active: bool, field: usize) -> Vec<Vec<Span<'static>>> {
    let options = form.models();
    let selected = |option: &ModelOption| option.value == form.model.as_deref();
    let names = options
        .iter()
        .map(|option| text::truncate(option.name, field.saturating_sub(2)));
    let choices = radio(names, |i| options.get(i).is_some_and(selected), field);
    let current = options.iter().find(|option| selected(option));
    let list = form.agent().map(|agent| &agent.models);
    let loading = list == Some(&ModelList::Loading);
    let mut rows = Vec::new();
    if active {
        rows.push(vec![input_span(&form.filter, "type to filter", field)]);
        if options.is_empty() {
            let text = no_model_text(form.filter.value());
            rows.push(note(&text, theme::error(), field));
        } else {
            rows.extend(model_window(choices, options.len()));
        }
        rows.extend(current.and_then(|option| model_note(option, field)));
        if loading {
            rows.push(note(LOADING, theme::dim(), field));
        }
    } else {
        rows.push(model_row(current, choices, options.len(), loading, field));
    }
    if let Some(ModelList::Failed(error)) = list {
        rows.push(note(
            &format!("no model list: {error}"),
            theme::error(),
            field,
        ));
    }
    rows
}

/// A row with one text.
fn note(text: &str, style: Style, field: usize) -> Vec<Span<'static>> {
    vec![Span::styled(text::truncate(text, field), style)]
}

/// The row of the model field while another field is active: all choices, or
/// the selected model and a note when the list loads or has more models.
fn model_row(
    current: Option<&ModelOption>,
    choices: Vec<Vec<Span<'static>>>,
    count: usize,
    loading: bool,
    field: usize,
) -> Vec<Span<'static>> {
    let note = if loading {
        format!("  {LOADING}")
    } else if choices.len() > 1 {
        format!("  + {} more", count.saturating_sub(1))
    } else {
        return choices.into_iter().flatten().collect();
    };
    let name = current.map_or("", |option| option.name);
    let room = field.saturating_sub(2 + text::width(&note)).max(field / 2);
    let name = format!("● {}", text::truncate(name, room));
    let note = text::truncate(&note, field.saturating_sub(text::width(&name)));
    vec![
        Span::styled(name, theme::accent_bold()),
        Span::styled(note, theme::dim()),
    ]
}

/// At most [`MODEL_ROWS`] of the rows `choices`, around the selected choice,
/// and a line with the number of the other models. `count` is the number of
/// all choices.
fn model_window(choices: Vec<Vec<Span<'static>>>, count: usize) -> Vec<Vec<Span<'static>>> {
    let selected = choices
        .iter()
        .position(|row| row.iter().any(|span| span.content.starts_with('●')))
        .unwrap_or(0);
    let first = (selected + 1).saturating_sub(MODEL_ROWS);
    let mut rows: Vec<_> = choices.into_iter().skip(first).take(MODEL_ROWS).collect();
    // A row has one separator between two choices.
    let shown: usize = rows.iter().map(|row| row.len().div_ceil(2)).sum();
    if shown < count {
        let more = format!("+ {} more", count - shown);
        rows.push(vec![Span::styled(more, theme::dim())]);
    }
    rows
}

/// The line about the selected model: its value, when the name is different,
/// and its description.
fn model_note(option: &ModelOption, field: usize) -> Option<Vec<Span<'static>>> {
    let value = option.value.filter(|value| *value != option.name);
    let parts: Vec<&str> = value.into_iter().chain(option.description).collect();
    if parts.is_empty() {
        return None;
    }
    Some(note(&parts.join(" · "), theme::dim(), field))
}

/// The choices of the effort field: the default of the agent, then the
/// levels of the selected model or of the agent. A setting with a level that
/// the agent does not have selects no choice and gives a line with the
/// setting. A profile with such a level has its own line.
fn efforts(form: &StartForm, field: usize) -> Vec<Vec<Span<'static>>> {
    let Some(agent) = form.agent() else {
        return Vec::new();
    };
    let names = std::iter::once("Default".to_owned()).chain(form.efforts().iter().cloned());
    let effort = form.effort();
    let mut rows = radio(names, |i| effort == Some(i), field);
    if effort.is_none()
        && form.profile().is_none()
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

/// The plan of the chosen stopping point: the steps, the holds and what stays
/// with the operator.
fn plan(form: &StartForm, field: usize) -> Vec<Vec<Span<'static>>> {
    let Some(finish) = form.finish() else {
        let waits = form.promote && form.outlook.is_none();
        let waits = waits.then(|| note(PLANNING, theme::dim(), field));
        return waits.into_iter().collect();
    };
    let lines = finish.lines().into_iter().map(|line| {
        let style = match line.trim_start().starts_with("held:") {
            true => theme::work(),
            false => theme::dim(),
        };
        let line = clean_line(line.trim_start());
        DocLine::new(vec![Span::styled(line, style)]).indented(2)
    });
    let lines = text::wrap(&lines.collect::<Vec<_>>(), field);
    lines.into_iter().map(|line| line.spans).collect()
}

/// The choices of the promote field: `none` and the stage of the bead. Below,
/// a line gives the route of the stage, a line the base branch, and a line the
/// expected paths. Values that are not valid give only the error, and the
/// window does not start the agent. `most` cuts these lines, but not the
/// choices.
pub(super) fn promotion(
    values: &Result<StartValues, String>,
    promote: bool,
    field: usize,
    most: usize,
) -> Vec<Vec<Span<'static>>> {
    let line = |text: &str, style| {
        let text = text::truncate(text, most);
        vec![Span::styled(text, style)]
    };
    let values = match values {
        Ok(values) => values,
        Err(error) => return vec![line(error, theme::error())],
    };
    let found = values.promotion.as_ref();
    let stage = found
        .filter(|found| !found.is_none())
        .map(|found| found.to.clone());
    let selected = usize::from(promote && stage.is_some());
    let names = std::iter::once(NONE.to_owned()).chain(stage);
    let mut rows = radio(names, |i| i == selected, field);
    if let Some(found) = found {
        rows.push(line(&route_of(found), theme::dim()));
        rows.push(line(&format!("base branch {}", found.base), theme::dim()));
    }
    let paths = match &values.paths {
        Some(paths) => format!("paths {}", paths.expected.join(", ")),
        None => "paths not set".to_owned(),
    };
    rows.push(line(&paths, theme::dim()));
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
        StartRow::Bead | StartRow::Picked if form.worktree => (&[NEW, ROOT], 0),
        StartRow::Bead | StartRow::Picked => (&[NEW, ROOT], 1),
        StartRow::Project => (&[ROOT], 0),
        StartRow::Review | StartRow::Linear => (&[NEW], 0),
    };
    let names = names.iter().map(|name| (*name).to_owned());
    radio(names, |i| i == selected, field)
}
