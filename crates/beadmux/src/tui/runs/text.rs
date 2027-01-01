//! The text of the runs: the list, the details of one run and the section of a
//! bead.

use beadmux_beads::{BeadId, BeadStatus};
use beadmux_core::course::runner::Voyage;
use beadmux_core::course::status::{Need as VoyageNeed, Verdict};
use beadmux_core::decisions::clean_line;
use beadmux_core::runs::{Agent, Attention, Group, Outcome, Run, Source, State, StepState, Unit};
use chrono::{DateTime, Utc};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::{Filter, Found, Row, Window, action_keys};
use crate::cli::queue::{adder_text, agent_text};
use crate::cli::runs::{progress_cell, refusal_text, work_cell, work_text};
use crate::tui::app::App;
use crate::tui::pr_details::checks_text;
use crate::tui::text::{self, DocLine};
use crate::tui::{queue, theme};

/// The columns of a label.
const LABEL: usize = 10;
/// The longest reason in the list, in columns.
const REASON: usize = 200;
/// The most beads of a run in its details.
const BEADS: usize = 8;
/// The most runs of a bead in the details of the bead.
const BEAD_RUNS: usize = 3;

fn style_of(run: &Run) -> Style {
    match (run.group, run.outcome, run.state) {
        (Group::NeedsAttention, ..) | (_, _, State::Paused) => theme::work(),
        (_, Some(Outcome::Failed), _) => theme::error(),
        (Group::Finished | Group::Queued, ..) => theme::dim(),
        (_, _, State::Idle | State::Unknown) => Style::new(),
        (Group::Running, ..) => theme::accent(),
    }
}

fn plain(text: impl Into<String>, style: Style, indent: usize) -> DocLine {
    let text = format!("{}{}", " ".repeat(indent), text.into());
    DocLine::new(vec![Span::styled(text, style)]).indented(indent)
}

fn heading(text: &str) -> [DocLine; 2] {
    [DocLine::blank(), plain(text, theme::heading(), 0)]
}

/// A value with its label and the key that opens it.
fn field(label: &str, value: &str, style: Style, key: Option<&str>) -> DocLine {
    let mut spans = vec![
        Span::styled(text::pad(label, LABEL), theme::dim()),
        Span::styled(clean_line(value), style),
    ];
    if let Some(key) = key {
        spans.push(Span::styled(format!("  {key}"), theme::accent()));
    }
    DocLine::new(spans).indented(LABEL)
}

fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// The current work and the progress, for example `step 2 of 4 · Implement ·
/// attempt 2`. An agent without steps has only its session.
fn place(run: &Run) -> String {
    let mut parts = Vec::new();
    if let Some(current) = &run.current {
        let steps = run.steps.len();
        if steps > 1 {
            parts.push(format!("step {} of {steps}", current.number));
        }
        if current.name != run.title {
            parts.push(clean_line(&current.name));
        }
        if current.attempt > 1 || (steps > 1 && current.attempt > 0) {
            parts.push(format!("attempt {}", current.attempt));
        }
    }
    if run.progress.unit == Unit::Beads {
        parts.push(format!("{} verified", progress_cell(run)));
    }
    if let Some(queue) = &run.queue {
        parts.push(format!("place {} in the queue", queue.position));
    }
    if run.source != Source::Voyage {
        let mut agents = run.agents.iter().filter(|agent| agent.is_present);
        match (agents.next(), agents.count()) {
            (None, _) => {}
            (Some(agent), 0) => parts.push(clean_line(&agent.session)),
            (Some(_), more) => parts.push(format!("{} agents", more + 1)),
        }
    }
    if let Some(at) = run.ended_at {
        parts.push(time(at));
    }
    parts.join(" · ")
}

/// The lines above the list: the scope, the filters with their counts, and
/// the data that `bdm` cannot read.
pub fn head(app: &App, window: &Window, found: &Found, room: usize) -> Vec<DocLine> {
    let mut scope = Vec::new();
    match (&window.bead, window.only_bead) {
        (Some(bead), true) => {
            scope.push(Span::styled(clean_line(bead), theme::accent()));
            scope.push(Span::styled("  tab: the project", theme::dim()));
            // The project can need the operator while the bead does not.
            let needs = found.needs();
            if needs > 0 {
                let text = format!(" · needs attention {needs}");
                scope.push(Span::styled(text, theme::work()));
            }
        }
        (bead, _) => {
            scope.push(Span::styled("The project", theme::accent()));
            if let Some(bead) = bead {
                let text = format!("  tab: only {}", clean_line(bead));
                scope.push(Span::styled(text, theme::dim()));
            }
        }
    }
    let mut out = vec![DocLine::new(scope)];
    // A filter and its count stay on one line.
    let (mut tabs, mut used) = (Vec::new(), 0);
    for filter in Filter::ALL {
        let count = window
            .scoped(found)
            .filter(|row| filter.shows(*row))
            .count();
        let (mark, style) = match filter == window.filter {
            true => ("›", theme::accent_bold()),
            false => (" ", theme::dim()),
        };
        let text = format!("{mark}{} {count}  ", filter.label());
        let columns = text::width(&text);
        if used + columns > room && used > 0 {
            out.push(DocLine::new(std::mem::take(&mut tabs)));
            used = 0;
        }
        used += columns;
        tabs.push(Span::styled(text, style));
    }
    out.push(DocLine::new(tabs));
    if let Some(first) = found.runs.problems.first() {
        let source = first.run.as_deref().unwrap_or(first.source);
        let more = match found.runs.problems.len() {
            1 => String::new(),
            count => format!(" (+{} more: bdm run list)", count - 1),
        };
        let text = text::truncate(&clean_line(&first.text), REASON);
        let text = format!("bdm cannot read {}: {text}{more}", clean_line(source));
        out.push(plain(text, theme::error(), 0));
    }
    if window.filter == Filter::QUEUED {
        out.extend(queue::header(&app.queue));
    }
    out.push(DocLine::blank());
    out
}

/// Why the list has no selected row, if so.
pub fn note(window: &Window, rows: &[Row<'_>]) -> Option<DocLine> {
    let text = match (rows.is_empty(), window.filter, window.only_bead) {
        (false, ..) if window.index(rows).is_some() => return None,
        (false, ..) => "The selected run is not in this list now. j selects the next one.",
        (true, Filter::ATTENTION, false) => "Nothing waits for you. i shows all questions.",
        (true, Filter::QUEUED, false) => "The queue is empty. + adds a bead.",
        (true, Filter::Group(_), _) => "No run here. ← → change the filter.",
        (true, Filter::All, true) => "No run on this bead. tab shows the project.",
        (true, Filter::All, false) => "No run in this project. t starts work.",
    };
    Some(plain(text, theme::dim(), 0))
}

/// The rows of the list, each with its lines.
pub fn list(app: &App, rows: &[Row<'_>], selected: Option<usize>) -> Vec<Vec<DocLine>> {
    let rows = rows.iter().enumerate();
    rows.map(|(at, row)| {
        let active = Some(at) == selected;
        let name = if active {
            theme::accent_bold()
        } else {
            Style::new()
        };
        let pointer = Span::styled(if active { "› " } else { "  " }, theme::accent_bold());
        match row {
            Row::Run(run) => run_lines(app, run, pointer, name),
            Row::Question(item) => question_lines(app, item, pointer, name),
        }
    })
    .collect()
}

fn run_lines(app: &App, run: &Run, pointer: Span<'static>, name: Style) -> Vec<DocLine> {
    let mut head = vec![
        pointer,
        Span::styled(work_cell(&run.scope), name),
        Span::raw(format!("  {}  ", clean_line(&run.title))),
        Span::styled(run.label(), style_of(run)),
    ];
    if run.simulation {
        head.push(Span::styled("  simulation", theme::faint()));
    }
    if is_closed(run) {
        head.push(Span::styled("  bead closed", theme::work()));
    }
    let mut lines = vec![DocLine::new(head).indented(4)];
    let mut place = place(run);
    if let Some(entry) = entry_text(app, run) {
        place = format!("{place} · {entry}");
    }
    lines.push(plain(place, theme::dim(), 4));
    if let Some(reason) = &run.reason {
        let reason = text::truncate(&clean_line(reason), REASON);
        lines.push(plain(reason, theme::dim(), 4));
    }
    lines
}

fn question_lines(
    app: &App,
    item: &Attention,
    pointer: Span<'static>,
    name: Style,
) -> Vec<DocLine> {
    let place = item.bead.as_ref().or(item.decision.as_ref());
    let place = place.map_or_else(|| "(project)".to_owned(), |id| clean_line(id));
    let mut head = vec![
        pointer,
        Span::styled(place, name),
        Span::raw("  Question  "),
        Span::styled(item.need.label(), theme::work()),
    ];
    let bead = item.bead.as_deref().map(BeadId::from);
    let bead = bead.and_then(|id| Some(app.tree.as_ref()?.bead(&id)?.status));
    if bead == Some(BeadStatus::Closed) {
        head.push(Span::styled("  bead closed", theme::work()));
    }
    let asked = match &item.session {
        Some(session) => format!("asked by {}", clean_line(session)),
        None => "no run of the list asked it".to_owned(),
    };
    let reason = text::truncate(&clean_line(&item.text), REASON);
    vec![
        DocLine::new(head).indented(4),
        plain(asked, theme::dim(), 4),
        plain(reason, theme::dim(), 4),
    ]
}

/// The beads of the run are closed, and the run did not end: for example, a
/// check is left.
fn is_closed(run: &Run) -> bool {
    let beads = &run.scope.beads;
    let closed = BeadStatus::Closed.as_str();
    run.outcome.is_none()
        && !beads.is_empty()
        && beads.iter().all(|bead| bead.status == Some(closed))
}

/// Who added the entry of a queued run, its agent and its stage. An agent can
/// write them.
fn entry_text(app: &App, run: &Run) -> Option<String> {
    let entry = app.queue.entry(&run.id)?;
    let stage = match &entry.workflow {
        Some(_) => String::new(),
        None => format!(" · agent {} · stage {}", agent_text(entry), entry.stage()),
    };
    let text = format!("added by {}{stage}", adder_text(&entry.added_by));
    Some(clean_line(&text))
}

/// One request, for example `bdtest-1 needs a decision: Page or API?`.
pub(super) fn request_text(item: &Attention) -> String {
    let bead = item.bead.as_ref();
    let bead = bead.map_or_else(String::new, |bead| format!("{bead} "));
    clean_line(&format!("{bead}{}: {}", item.need.label(), item.text))
}

/// The keys of a run, for example `a answer · p pause`.
fn keys_text(run: &Run, found: &Found) -> Option<String> {
    let keys = action_keys(run, found);
    let keys: Vec<String> = keys
        .iter()
        .map(|(key, label)| format!("{key} {label}"))
        .collect();
    (!keys.is_empty()).then(|| keys.join(" · "))
}

/// The next action of the operator for a run whose record does not name it.
fn next_key(run: &Run, found: &Found) -> Option<String> {
    let items = found.items_of(run);
    match items.first().and_then(|item| item.actions.first()) {
        Some(action) => Some(format!("{}: a. It {}", action.kind.label(), action.effect)),
        None if run.source == Source::Session && run.state == State::Idle => {
            Some("give the agent a prompt: s".to_owned())
        }
        None => None,
    }
}

/// The text for a run that is gone.
pub fn gone() -> Vec<DocLine> {
    vec![
        plain("This run is not in the list any more.", Style::new(), 0),
        plain(
            "When the queue starts a bead, its agent is a new run. esc shows the list.",
            theme::dim(),
            0,
        ),
    ]
}

/// The status, the steps, the agents and the history of one run.
pub fn detail(app: &App, run: &Run, found: &Found) -> Vec<DocLine> {
    let voyage = found.voyage(&run.id);
    let mut out = Vec::new();
    out.push(field("Work", &work_cell(&run.scope), theme::accent(), None));
    for bead in run.scope.beads.iter().take(BEADS) {
        let title = bead.title.as_deref().unwrap_or("(no title)");
        let status = bead.status.unwrap_or("unknown");
        let text = format!("{}  {title} · {status}", bead.id);
        out.push(field("", &text, theme::dim(), None));
    }
    let more = run.scope.beads.len().saturating_sub(BEADS);
    if more > 0 {
        let text = format!("and {more} more beads");
        out.push(field("", &text, theme::dim(), None));
    }
    out.push(field("Workflow", &run.title, Style::new(), None));
    let kind = if run.simulation { ", a simulation" } else { "" };
    let id = format!("{}{kind}", run.id);
    out.push(field("Run", &id, theme::dim(), None));
    out.push(field("State", run.label(), style_of(run), None));
    out.push(field("Now", &place(run), Style::new(), None));
    if let Some(reason) = &run.reason {
        out.push(field("Reason", reason, Style::new(), None));
    }
    if let Some(next) = run.next.clone().or_else(|| next_key(run, found)) {
        out.push(field("Next", &next, Style::new(), None));
    }
    if let Some(keys) = keys_text(run, found) {
        out.push(field("Keys", &keys, theme::accent(), None));
    }
    if let Some(entry) = entry_text(app, run) {
        out.push(field("Queue", &entry, Style::new(), None));
    }
    let status = voyage.map(Voyage::status);
    if let Some(text) = status.as_ref().and_then(|status| status.milestone()) {
        out.push(field("Result", &text, Style::new(), None));
    }
    let decision = run.requests.iter().find_map(|r| r.decision.clone());
    let status = status.as_ref();
    let links = [
        (
            "Branch",
            voyage.and_then(|v| v.progress.branch.clone()),
            None,
        ),
        ("Question", decision, Some("i")),
        ("Tests", status.and_then(|s| s.tests.clone()), None),
        ("CI", status.and_then(|s| s.ci.clone()), None),
        ("PR", run.pull_request.clone(), Some("y copies it")),
        ("Parent", run.parent.clone(), None),
        (
            "Combined",
            run.combined.as_ref().map(ToString::to_string),
            None,
        ),
    ];
    for (label, value, key) in links {
        if let Some(value) = value {
            out.push(field(label, &value, Style::new(), key));
        }
    }
    let mut listed = app.prs.all().iter();
    if let Some(pr) = listed.find(|pr| Some(&pr.url) == run.pull_request.as_ref()) {
        let (text, style) = checks_text(pr.checks);
        out.push(field("Checks", &text, style, None));
    }
    out.push(field("Started", &time(run.started_at), theme::dim(), None));

    let items = found.items_of(run);
    if !items.is_empty() {
        out.extend(heading("Needs attention"));
    }
    for item in items {
        out.push(plain(request_text(item), theme::work(), 2));
        let place = [
            item.step.as_ref().map(|step| clean_line(&step.name)),
            item.session.as_deref().map(clean_line),
            item.attempt.map(|number| format!("attempt {number}")),
        ];
        let place: Vec<String> = place.into_iter().flatten().collect();
        if !place.is_empty() {
            out.push(plain(place.join(" · "), theme::dim(), 4));
        }
        for action in &item.actions {
            let text = format!("{}: it {}", action.kind.label(), action.effect);
            out.push(plain(text, theme::dim(), 4));
        }
    }
    let question = voyage.and_then(|voyage| voyage.progress.question.as_ref());
    let is_asked = status.is_some_and(|status| status.need == Some(VoyageNeed::Decision));
    if let Some(question) = question.filter(|_| is_asked) {
        out.extend(heading("Question"));
        out.push(plain(clean_line(&question.text), Style::new(), 2));
        for item in &question.evidence {
            out.push(plain(
                format!("evidence: {}", clean_line(item)),
                theme::dim(),
                2,
            ));
        }
    }

    if !run.unavailable.is_empty() {
        out.extend(heading("Not possible now"));
    }
    for other in &run.unavailable {
        out.push(plain(clean_line(&refusal_text(other)), theme::dim(), 2));
    }
    out.extend(heading("Steps"));
    for (at, step) in run.steps.iter().enumerate() {
        let (glyph, style, note) = match step.state {
            StepState::Done => ("✓", theme::dim(), ""),
            StepState::Current if run.outcome.is_some() => {
                ("›", theme::accent_bold(), " · the last step")
            }
            StepState::Current => ("›", theme::accent_bold(), " · now"),
            StepState::Again => ("↻", Style::new(), " · runs again"),
            StepState::Ahead => ("○", Style::new(), ""),
        };
        let attempts = match step.attempts {
            0 => String::new(),
            1 => " · 1 attempt".to_owned(),
            n => format!(" · {n} attempts"),
        };
        let name = clean_line(&step.name);
        out.push(DocLine::new(vec![
            Span::styled(format!("  {glyph} "), style),
            Span::styled(format!("{}. {name}", at + 1), style),
            Span::styled(format!("{attempts}{note}"), theme::dim()),
        ]));
    }

    if !run.work.is_empty() {
        out.extend(heading("Results"));
    }
    for work in &run.work {
        out.push(plain(clean_line(&work_text(work)), Style::new(), 2));
    }
    if !run.agents.is_empty() {
        out.extend(heading("Agents"));
    }
    for agent in &run.agents {
        out.push(agent_line(agent));
    }
    if let Some(voyage) = voyage {
        out.extend(history(voyage));
    }
    out
}

fn agent_line(agent: &Agent) -> DocLine {
    let status = match agent.status {
        Some(status) => Span::styled(status.label(), theme::agent(status)),
        None => Span::styled("gone", theme::faint()),
    };
    let program = agent.agent.as_deref().map(clean_line);
    let program = program.map_or_else(String::new, |program| format!(" · {program}"));
    let bead = agent.bead.as_deref();
    let bead = bead.map_or_else(String::new, |bead| format!(" · {bead}"));
    let text = format!(
        "  {} {}{program}{bead} · ",
        agent.role.label(),
        clean_line(&agent.session)
    );
    let mut spans = vec![Span::raw(text), status];
    if agent.is_present {
        spans.push(Span::styled("  s", theme::accent()));
    }
    DocLine::new(spans).indented(4)
}

/// The attempts of a voyage and the changes of its steps.
fn history(voyage: &Voyage) -> Vec<DocLine> {
    let p = &voyage.progress;
    let mut out = Vec::new();
    out.extend(heading("Attempts, the newest first"));
    let past = voyage.past();
    if past.is_empty() {
        out.push(plain("No attempt yet.", theme::dim(), 2));
    }
    for attempt in past.iter().rev() {
        let style = match attempt.verdict {
            Verdict::Passed => theme::dim(),
            Verdict::Open | Verdict::Waiting => theme::accent(),
            Verdict::Dialog => theme::work(),
            Verdict::Defect | Verdict::Trouble | Verdict::Held | Verdict::Rejected => {
                theme::error()
            }
        };
        let mut head = vec![
            Span::raw(format!(
                "  {} #{} ",
                clean_line(&attempt.name),
                attempt.number
            )),
            Span::styled(attempt.verdict.label(), style),
        ];
        if let Some(then) = &attempt.then {
            head.push(Span::raw(format!(" → {}", clean_line(then))));
        }
        let at = time(attempt.finished_at.unwrap_or(attempt.started_at));
        head.push(Span::styled(format!("  {at}"), theme::faint()));
        out.push(DocLine::new(head).indented(4));
        if let Some(text) = &attempt.text {
            out.push(plain(clean_line(text), Style::new(), 4));
        }
        for item in &attempt.evidence {
            out.push(plain(
                format!("evidence: {}", clean_line(item)),
                theme::dim(),
                4,
            ));
        }
    }

    if !p.plans.is_empty() {
        out.extend(heading("Changes of the steps"));
    }
    for change in &p.plans {
        let mut text = format!("{} by {}", time(change.at), clean_line(&change.by));
        for scope in &change.authorized {
            text.push_str(&format!("; permitted: {}", clean_line(&scope.to_string())));
        }
        out.push(plain(text, theme::dim(), 2));
    }
    out
}

/// The runs of a bead in its details: those that are not finished, else the
/// last one.
pub fn bead_section(app: &App, id: &BeadId) -> Vec<DocLine> {
    let Some(found) = &app.runs else {
        return Vec::new();
    };
    let own = found.runs.runs.iter();
    let own: Vec<&Run> = own
        .filter(|run| super::has_bead(run, id.as_str()))
        .collect();
    let open = own.iter().filter(|run| run.group != Group::Finished);
    let count = open.count().max(1);
    let Some(first) = own.first() else {
        return Vec::new();
    };
    let mut out = heading("Runs").to_vec();
    for run in own.iter().take(count.min(BEAD_RUNS)) {
        out.push(DocLine::new(vec![
            Span::raw(format!("{} · ", clean_line(&run.title))),
            Span::styled(run.label(), style_of(run)),
            Span::styled(format!(" · {}", place(run)), theme::dim()),
            Span::styled("  W", theme::accent()),
        ]));
    }
    if count > BEAD_RUNS {
        let text = format!("and {} more", count - BEAD_RUNS);
        out.push(plain(text, theme::dim(), 0));
    }
    // With more runs, `W` tells the reasons.
    if count == 1 {
        if let Some(reason) = &first.reason {
            let reason = text::truncate(&clean_line(reason), REASON);
            out.push(plain(reason, Style::new(), 0));
        }
        if let Some(next) = first.next.clone().or_else(|| next_key(first, found)) {
            let text = format!("Next: {}", clean_line(&next));
            out.push(plain(text, theme::dim(), 0));
        }
        if let Some(keys) = keys_text(first, found) {
            out.push(plain(format!("W, then: {keys}"), theme::dim(), 0));
        }
    }
    out
}

/// The runs that are not finished, in the Activity view, with the key for what
/// needs the operator, else for the list.
pub fn activity_line(app: &App) -> Option<Line<'static>> {
    let found = app.runs.as_ref()?;
    let counts = found.runs.counts();
    let (running, queued) = (counts.running, counts.queued);
    let needs = found.needs();
    (needs + running + queued > 0).then(|| {
        let (noun, style, (key, label)) = match needs {
            0 => ("need", theme::dim(), ("W", " opens the list")),
            1 => ("needs", theme::work(), ("i", " shows it")),
            _ => ("need", theme::work(), ("i", " shows them")),
        };
        Line::from(vec![
            Span::styled("Runs", theme::heading()),
            Span::styled(format!(" · {needs} {noun} attention"), style),
            Span::styled(
                format!(" · {running} running · {queued} queued"),
                theme::dim(),
            ),
            Span::styled(format!("  {key}"), theme::accent()),
            Span::styled(label, theme::dim()),
        ])
    })
}
