//! The rows of the start window for the kind of work, its timing and its steps.

use beadmux_core::decisions::{clean_line, one_line};
use beadmux_core::delegate::{Preset, RunMode, scope_text};
use beadmux_core::finish::{Finish, LATER_COMMITS};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use tui_input::Input;

use super::super::fields::{Rows, radio};
use super::super::overlay::input_span;
use super::note;
use crate::promotion::route_of;
use crate::tui::app::{
    CoordinatedField, CoordinatedForm, DeliverForm, MODES, RunsState, StartField, StartForm,
    StartRow, StartView, Work, WorkflowForm,
};
use crate::tui::start::Timing;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The note of a run with a profile for each bead.
const ROUTES: &str = "bdm selects the profile of each worker from your lists and the usage \
    limits. The plan shows the profiles to approve.";

type Values = Vec<Vec<Span<'static>>>;

/// The input of a text field of the work.
pub(super) fn input(form: &StartForm, kind: StartField) -> Option<&Input> {
    let steps = form.workflow.as_ref();
    match kind {
        StartField::Value(fact) => steps?.values.get(&fact),
        StartField::Remote => Some(&steps?.remote),
        StartField::Paths => Some(&steps?.paths),
        StartField::Team(kind) => form.team()?.text(kind).map(|(input, _)| input),
        _ => None,
    }
}

/// The rows of a field of the work.
pub(super) fn values(form: &StartForm, kind: StartField, field: usize) -> Values {
    let yes_no = |yes: bool| {
        let names = ["No", "Yes"].map(str::to_owned).into_iter();
        radio(names, |i| (i == 1) == yes, field)
    };
    let text = |hint: &str| {
        let empty = Input::default();
        let input = input(form, kind).unwrap_or(&empty);
        vec![vec![input_span(input, hint, field)]]
    };
    let single = form.work == Work::Step;
    match (kind, form.steps(), form.team()) {
        (StartField::Work, ..) => {
            let names = Work::ALL.iter().map(|work| work.name().to_owned());
            radio(names, |i| Work::ALL[i] == form.work, field)
        }
        (StartField::When, ..) => when(form, field),
        (StartField::Advanced, ..) => advanced(form, field),
        (StartField::Workflow, Some(steps), _) => definitions(steps, single, field),
        (StartField::Value(fact), ..) => text(&format!("type {fact}")),
        (StartField::Run, Some(steps), _) => {
            let names = ["Real work", "Simulation"].map(str::to_owned).into_iter();
            radio(names, |i| (i == 1) == steps.simulates, field)
        }
        (StartField::Remote, ..) => text("no remote: nothing is permitted"),
        (StartField::AnyPath, Some(steps), _) => yes_no(steps.any_path),
        (StartField::Paths, ..) => text("the expected paths of the bead, else a, b"),
        (StartField::Updates, Some(steps), _) => yes_no(steps.updates),
        (StartField::History, Some(steps), _) => yes_no(steps.accepts_commits),
        (StartField::Team(kind), _, Some(team)) => team_values(team, kind, field),
        _ => Vec::new(),
    }
}

fn when(form: &StartForm, field: usize) -> Values {
    let names = ["Now", "Queue"].map(str::to_owned).into_iter();
    let mut rows = radio(names, |i| (i == 1) == (form.when == Timing::Queue), field);
    if form.queues() {
        let text = match form.work {
            Work::Agent => "starts when a slot is free, with the settings at that time",
            _ => "starts when a slot is free",
        };
        rows.push(note(text, theme::dim(), field));
    }
    rows
}

/// The choice, and the hidden values in one line.
fn advanced(form: &StartForm, field: usize) -> Values {
    let names = ["Hidden", "Shown"].map(str::to_owned).into_iter();
    let mut rows = radio(names, |i| (i == 1) == form.advanced, field);
    if form.advanced {
        return rows;
    }
    if let Some(team) = form.team() {
        let text = format!("goal: {}", one_line(&team.default_goal()));
        if team.goal.value().trim().is_empty() {
            rows.push(note(&text, theme::dim(), field));
        }
        return rows;
    }
    let Some(agent) = form.agent().filter(|_| form.work == Work::Agent) else {
        return rows;
    };
    if let (None, None, Some(effort)) = (form.effort(), form.profile(), &agent.effort) {
        let text = format!("not valid: agents.{}.effort = {effort:?}", agent.id);
        rows.push(note(&text, theme::error(), field));
        return rows;
    }
    let mut parts = Vec::new();
    if let Some((name, _)) = form.profile() {
        parts.push(format!("profile {name}"));
    }
    parts.extend(form.model.as_ref().map(|model| format!("model {model}")));
    let level = form.effort().and_then(|index| index.checked_sub(1));
    let level = level.and_then(|index| form.efforts().get(index));
    parts.extend(level.map(|level| format!("effort {level}")));
    let place = match form.worktree {
        true => "new worktree",
        false => "project root",
    };
    parts.push(place.to_owned());
    if form.has_branch() {
        let branch = match form.branch.value().trim() {
            "" => &form.default_branch,
            branch => branch,
        };
        parts.push(format!("branch {branch}"));
    }
    if !form.prompt {
        parts.push("empty prompt".to_owned());
    }
    rows.push(note(&parts.join(" · "), theme::dim(), field));
    rows
}

/// The definitions. With many of them, only the selected one and its place.
fn definitions(steps: &WorkflowForm, single: bool, field: usize) -> Values {
    let names = steps.names(single);
    let selected = steps.selected(single);
    let name = names.get(selected).map_or("", String::as_str);
    let place = format!("  {} of {}", selected + 1, names.len());
    let room = field.saturating_sub(2 + text::width(&place));
    let mut rows = vec![vec![
        Span::styled(
            format!("● {}", text::truncate(name, room)),
            theme::accent_bold(),
        ),
        Span::styled(place, theme::dim()),
    ]];
    if let Some(text) = steps.library_note() {
        rows.push(note(&text, theme::dim(), field));
    }
    rows
}

fn team_values(team: &CoordinatedForm, kind: CoordinatedField, field: usize) -> Values {
    let numbers = |max: u8| (1..=max).map(|n| n.to_string());
    let agents = || team.agents.iter().map(|agent| agent.name.clone());
    let deliver = team.delivers();
    match kind {
        CoordinatedField::Mode => {
            let names = MODES.iter().map(|mode| Preset::of(*mode).title.to_owned());
            radio(names, |i| MODES[i] == team.mode, field)
        }
        CoordinatedField::Goal
        | CoordinatedField::Exclude
        | CoordinatedField::Base
        | CoordinatedField::Target => {
            let text = team.text(kind).into_iter();
            text.map(|(input, default)| vec![input_span(input, &one_line(&default), field)])
                .collect()
        }
        CoordinatedField::Source => {
            let source = deliver.and_then(|deliver| {
                let count = deliver.options.sources.len();
                let (number, source) = deliver.source()?;
                let beads = source.beads.len();
                Some(format!(
                    "{} ({number} of {count}), verified beads: {beads}",
                    source.run
                ))
            });
            let source = source.unwrap_or_default();
            vec![note(&source, theme::accent_bold(), field)]
        }
        CoordinatedField::Publishing => {
            let remotes = deliver.map_or(&[][..], |deliver| &deliver.options.remotes);
            let selected = deliver.and_then(DeliverForm::remote);
            let names = remotes.iter().map(|remote| one_line(&remote.name));
            let names = std::iter::once("Off".to_owned()).chain(names);
            let on = |i: usize| i.checked_sub(1).map(|i| &remotes[i]) == selected;
            radio(names, on, field)
        }
        CoordinatedField::Coordinator => radio(agents(), |i| i == team.coordinator, field),
        CoordinatedField::Profiles => {
            let names = ["One agent for all workers", "A profile for each bead"];
            let selected = usize::from(team.routes());
            let names = names.map(str::to_owned).into_iter();
            radio(names, |i| i == selected, field)
        }
        CoordinatedField::Workers | CoordinatedField::Reviews => {
            radio(agents(), |i| i == team.worker, field)
        }
        CoordinatedField::MaxWorkers => {
            let on = |i: usize| i + 1 == usize::from(team.max_workers);
            radio(numbers(team.limits.0), on, field)
        }
        CoordinatedField::MaxAttempts => {
            let on = |i: usize| i + 1 == usize::from(team.max_attempts);
            radio(numbers(team.limits.1), on, field)
        }
    }
}

/// The choice `Finish at` for the picked beads: none, or the stage of each bead.
pub(super) fn stages(form: &StartForm, field: usize) -> Values {
    let names = ["none", "the stage of each bead"].map(str::to_owned);
    let mut rows = radio(names.into_iter(), |i| (i == 1) == form.promote, field);
    for (id, values) in &form.stages {
        let (text, style) = match values {
            Ok(values) => match values.promotion.as_ref().filter(|found| !found.is_none()) {
                Some(found) => (route_of(found), theme::dim()),
                None => ("no stage".to_owned(), theme::dim()),
            },
            Err(error) => (error.clone(), theme::error()),
        };
        rows.extend(wrapped(&format!("{id}: {text}"), style, field));
    }
    rows
}

fn wrapped(text: &str, style: Style, width: usize) -> Values {
    let line = DocLine::new(vec![Span::styled(clean_line(text), style)]);
    let lines = text::wrap(&[line], width).into_iter();
    lines.map(|line| line.spans).collect()
}

/// The rows that tell what the work does and where it stops. The operator
/// cannot change them here.
pub(super) fn facts(form: &StartForm, rows: &mut Rows) {
    let field = rows.field;
    let mut fact = |name: &'static str, text: &str| {
        rows.push(name, false, None, wrapped(text, theme::dim(), field));
    };
    let ends = |finish: &Finish| match finish.remains() {
        Some(then) => format!("{}, then you: {then}", finish.at),
        None => finish.at.to_string(),
    };
    if let Some(steps) = form.steps().filter(|_| form.picked.is_none()) {
        if let Some(course) = steps.course(form.work == Work::Step) {
            let names = course.navpoints.iter().map(|step| step.def.name.as_str());
            fact("Steps", &names.collect::<Vec<_>>().join(" → "));
        }
        if let Ok(start) = &steps.check {
            let (course, inputs) = (start.course(), start.inputs());
            let finish = Finish::of_workflow(course, inputs, steps.simulates, None, Vec::new());
            fact("Finish at", &ends(&finish));
        }
        return;
    }
    if let Some(team) = form.team() {
        let publishes = team.delivers().and_then(DeliverForm::remote).is_some();
        let steps = Preset::of(team.mode).steps_for(publishes);
        let names: Vec<&str> = steps.map(|step| step.name).collect();
        fact("Scope", &scope_text(&team.run_scope()));
        if team.mode == RunMode::Implement {
            let (all, open) = team.counts;
            fact("Beads", &format!("{all} in the scope, {open} not closed"));
            if !team.claimant.is_empty() {
                let text = format!("{} (the bd actor that claims the beads)", team.claimant);
                fact("Claimant", &text);
            }
        }
        fact("Steps", &names.join(" → "));
        return;
    }
    let has_field = form.fields().contains(&StartField::Promote);
    if form.row() == StartRow::Bead
        && !has_field
        && let Some(finish) = form.finish()
    {
        fact("Finish at", &ends(&finish));
    }
}

/// The boundary of a coordinated mode.
fn team_note(mode: RunMode) -> &'static str {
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
             bdm makes no merge."
        }
    }
}

/// The push URL of the selected remote and the sentence about later commits. The
/// plan has the full authorization.
fn publishing(deliver: &DeliverForm) -> Vec<(String, Style)> {
    let Some(remote) = deliver.remote() else {
        let text = "Publishing is off: the proposal stays on this computer.";
        return vec![(text.to_owned(), theme::dim())];
    };
    let url = match &remote.url {
        Ok(url) => format!("The run can publish to {url}"),
        Err(reason) => reason.clone(),
    };
    let strong = theme::accent_bold();
    vec![(url, strong), (LATER_COMMITS.to_owned(), strong)]
}

/// The lines below the fields: the boundary of the work, why it cannot start,
/// and what the executor does now.
pub(super) fn notes(form: &StartForm, rows: &mut Rows, width: usize) {
    let mut notes: Vec<(String, Style)> = Vec::new();
    if let Some(team) = form.team() {
        notes.extend(team.delivers().into_iter().flat_map(publishing));
        notes.push((team_note(team.mode).to_owned(), theme::dim()));
        if team.routes() {
            notes.push((ROUTES.to_owned(), theme::dim()));
        }
        if matches!(team.runs, RunsState::NotRead | RunsState::Reading(_)) {
            notes.push(("Reading the runs of the project…".to_owned(), theme::dim()));
        }
    }
    if form.steps().is_some() && form.picked.is_none() {
        let text = "Each step has its own agent settings.";
        notes.push((text.to_owned(), theme::dim()));
    }
    let problems = form.problems.iter();
    notes.extend(problems.map(|problem| (problem.clone(), theme::error())));
    let busy = match &form.view {
        StartView::Reading { .. } => Some("Making the plan…"),
        StartView::Starting(_) => Some("Starting…"),
        StartView::Form | StartView::Question(_) => None,
    };
    notes.extend(busy.map(|text| (text.to_owned(), theme::accent_bold())));
    if notes.is_empty() {
        return;
    }
    rows.lines.push(Line::default());
    for (text, style) in notes {
        let lines = wrapped(&text, style, width).into_iter();
        rows.lines.extend(lines.map(Line::from));
    }
}
