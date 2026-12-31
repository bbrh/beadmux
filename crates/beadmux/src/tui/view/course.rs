//! Draws the window Chart a course (ARCHITECTURE 9.17): the start list, the
//! editor, the form of a navpoint and the start question. The text of the
//! start question comes from the [`CheckedStart`] that `y` sends.

use std::ops::Range;

use beadmux_core::course::plan::CheckedPlan;
use beadmux_core::course::{
    CheckedStart, Course, Effect, Executor, Exhausted, Fact, Navpoint, NavpointDef, Route,
};
use beadmux_core::decisions::clean_line;
use beadmux_core::worktree;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::form::radio;
use super::overlay::{dialog, input_dialog, input_span, mark_hidden};
use crate::tui::course::{
    Ask, Change, Dialog, Editor, Issue, Machine, Row, Rule, StepField, StepForm, Window, recovery,
};
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The width of the window.
const WIDTH: u16 = 92;
/// The width of a question over the window.
const QUESTION_WIDTH: u16 = 76;
/// The columns of a label in the form of a navpoint.
const LABEL: usize = 16;
/// The most rows of the instructions.
const TEXT_ROWS: usize = 6;

/// The lines of the window.
struct Page {
    title: String,
    width: u16,
    inner: usize,
    lines: Vec<Line<'static>>,
    /// The lines of the selected row.
    active: Range<usize>,
    /// The line and the column of the cursor.
    cursor: Option<(usize, usize)>,
}

impl Page {
    fn new(title: String, width: u16, screen: Rect) -> Self {
        // The border and the padding of the dialog.
        let inner = usize::from(width.min(screen.width.saturating_sub(4))).saturating_sub(4);
        Self {
            title,
            width,
            inner: inner.max(1),
            lines: Vec::new(),
            active: 0..0,
            cursor: None,
        }
    }

    fn push(&mut self, spans: Vec<Span<'static>>, indent: usize) {
        let line = DocLine::new(spans).indented(indent);
        self.lines.extend(text::wrap(&[line], self.inner));
    }

    fn text(&mut self, text: impl Into<String>, style: Style) {
        self.push(vec![Span::styled(text.into(), style)], 0);
    }

    fn heading(&mut self, text: &str) {
        self.lines.push(Line::default());
        self.text(text.to_owned(), theme::heading());
    }

    /// Adds the lines of `add` and selects them when `active`.
    fn row(&mut self, active: bool, add: impl FnOnce(&mut Self)) {
        let start = self.lines.len();
        add(self);
        if active {
            self.active = start..self.lines.len();
        }
    }

    /// The first line on the screen: the line of `PgUp` and `PgDn`, else the
    /// line that shows the selected row from its start.
    fn top(&self, scroll: Option<usize>, height: usize) -> usize {
        let top = scroll.unwrap_or_else(|| {
            let end = self.active.end.saturating_sub(height);
            end.min(self.active.start)
        });
        top.min(self.lines.len().saturating_sub(height))
    }

    fn draw(&self, scroll: Option<usize>, area: Rect, buf: &mut Buffer) -> Option<Position> {
        let height = page_height(area);
        let top = self.top(scroll, height);
        let end = (top + height).min(self.lines.len());
        let color = theme::ACCENT_BRIGHT;
        let title = text::truncate(&self.title, usize::from(area.width.saturating_sub(8)));
        let shown = &self.lines[top..end];
        let inner = dialog(area, buf, &title, color, self.width, shown);
        mark_hidden(inner, buf, top, self.lines.len() - end);
        let (row, column) = self.cursor?;
        let row = u16::try_from(row.checked_sub(top)?).ok()?;
        let column = u16::try_from(column).ok()?;
        (row < inner.height && column <= inner.width)
            .then(|| Position::new(inner.x + column, inner.y + row))
    }
}

/// The most lines on the screen, without the border.
fn page_height(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(4)).max(1)
}

/// The page that `PgUp` and `PgDn` scroll: the top one.
fn page(window: &Window, machine: &Machine, screen: Rect) -> Page {
    match (&window.dialog, &window.editor) {
        (Some(Dialog::Confirm { start, issue }), _) => confirm(start, issue, screen),
        (Some(Dialog::Revise(plan)), _) => revise(plan, window.fixed(), screen),
        (Some(Dialog::Add(at)), _) => library(window, *at, screen),
        (Some(Dialog::Change(change)), Some(editor)) => question(editor, change, screen),
        (_, Some(editor)) => edit(window, editor, screen),
        (_, None) => list(window, machine, screen),
    }
}

/// The first line after `PgDn` (`down`) or `PgUp`. One line of the last page
/// stays.
pub fn scrolled(window: &Window, machine: &Machine, screen: Rect, down: bool) -> usize {
    let page = page(window, machine, screen);
    let height = page_height(screen);
    let top = page.top(window.scroll, height);
    let step = height.saturating_sub(1).max(1);
    if down {
        (top + step).min(page.lines.len().saturating_sub(height))
    } else {
        top.saturating_sub(step)
    }
}

/// Draws the window. Returns the cursor position of an input.
pub fn render(
    window: &Window,
    machine: &Machine,
    area: Rect,
    buf: &mut Buffer,
) -> Option<Position> {
    let position = page(window, machine, area).draw(window.scroll, area, buf);
    match &window.dialog {
        Some(Dialog::Input(ask, input)) => {
            let (title, hint, note) = match ask {
                Ask::Issue => (
                    " Issue ",
                    "A bead id, or ENG-123",
                    "Type a bead id, a Linear key or the address of a Linear issue.",
                ),
                Ask::Rename => (" Name of the course ", "Required", ""),
                Ask::SaveAs => (
                    " Save as ",
                    "Required",
                    "The library gets the navpoints and their settings: no issue and no value.",
                ),
                Ask::Value(Fact::Target) => (
                    " Target branch ",
                    "For example main",
                    "Only for this voyage. A save does not keep it.",
                ),
                Ask::Value(_) => (
                    " Start value ",
                    "A commit id or a reference",
                    "Only for this voyage. A save does not keep it.",
                ),
            };
            let title = match ask {
                Ask::Value(fact) if *fact != Fact::Target => format!(" Start value: {fact} "),
                _ => title.to_owned(),
            };
            let notes = match note {
                "" => Vec::new(),
                note => vec![Line::styled(note, theme::dim())],
            };
            Some(input_dialog(area, buf, &title, input, hint, notes))
        }
        Some(Dialog::Step(form)) => step(form, area).draw(None, area, buf),
        Some(Dialog::Discard) => {
            let line = Line::raw("Drop the changes of this course? y/n");
            let color = theme::ACCENT_BRIGHT;
            dialog(area, buf, " Changes ", color, QUESTION_WIDTH, &[line]);
            None
        }
        _ => position,
    }
}

fn pointer(active: bool) -> Span<'static> {
    Span::styled(if active { "› " } else { "  " }, theme::accent_bold())
}

fn name_style(active: bool) -> Style {
    if active {
        theme::accent_bold()
    } else {
        Style::new()
    }
}

fn issue_line(page: &mut Page, issue: &Issue) {
    let mut spans = vec![Span::styled("Issue   ", theme::dim())];
    match issue {
        Issue::None => spans.push(Span::styled("none: press i", theme::work())),
        Issue::Bead { id, title, .. } => {
            spans.push(Span::styled(clean_line(id), theme::accent()));
            spans.push(Span::raw(format!("  {title}")));
        }
        Issue::Linear(key) => {
            spans.push(Span::styled(key.clone(), theme::accent()));
            spans.push(Span::styled("  a Linear issue", theme::dim()));
        }
    }
    page.push(spans, 8);
    if let Some(problem) = issue.problem().filter(|_| *issue != Issue::None) {
        page.push(vec![Span::styled(problem, theme::error())], 8);
    }
}

fn steps_text(count: usize) -> String {
    match count {
        1 => "1 navpoint".to_owned(),
        count => format!("{count} navpoints"),
    }
}

fn list(window: &Window, machine: &Machine, screen: Rect) -> Page {
    let mut page = Page::new(" Chart a course ".to_owned(), WIDTH, screen);
    issue_line(&mut page, &window.issue);
    let rows = window.rows();
    let mut section = None;
    for (at, row) in rows.iter().enumerate() {
        if section.replace(row.section()) != Some(row.section()) {
            page.heading(row.section().title());
        }
        let active = at == window.cursor;
        page.row(active, |page| {
            let mut spans = vec![pointer(active)];
            if let Row::Run { voyage, .. } = row {
                let mark = if window.marked.contains(voyage) {
                    "[x] "
                } else {
                    "[ ] "
                };
                spans.push(Span::styled(mark, theme::picked()));
            }
            spans.push(Span::styled(row.name(), name_style(active)));
            let note = match row {
                Row::New => "  chart it from the navpoint library".to_owned(),
                Row::Example(course) | Row::Saved(course) => {
                    format!("  {}", steps_text(course.navpoints.len()))
                }
                Row::Recent(course, at) => format!(
                    "  {} · {}",
                    steps_text(course.navpoints.len()),
                    at.format("%Y-%m-%d %H:%M UTC")
                ),
                Row::Navpoint(def) if def.name == name_of_action(def) => String::new(),
                Row::Navpoint(def) => format!("  {}", clean_line(&def.action)),
                Row::Run { at, passed, .. } => format!(
                    "  {} · {}",
                    if *passed { "passed" } else { "did not pass" },
                    at.format("%Y-%m-%d %H:%M UTC")
                ),
            };
            spans.push(Span::styled(note, theme::dim()));
            page.push(spans, 4);
            if active {
                details(page, window, row, machine);
            }
        });
    }
    match &window.found {
        None => page.text("Loading the library…", theme::dim()),
        Some(Err(error)) => {
            let text = format!("Cannot read the library: {}", clean_line(error));
            page.text(text, theme::error());
        }
        Some(Ok(found)) => {
            if let Err(error) = &found.voyages {
                let text = format!("Cannot read the voyages: {}", clean_line(error));
                page.text(text, theme::error());
            }
        }
    }
    let runs = rows.iter().filter(|r| matches!(r, Row::Run { .. })).count();
    if runs > 1 {
        let text = "Space marks actions. s charts a new course from them.";
        page.text(text, theme::dim());
    }
    page
}

fn name_of_action(def: &NavpointDef) -> &str {
    def.action().map_or("", |action| action.title)
}

/// What the selected row of the start list does, and why it cannot start.
fn details(page: &mut Page, window: &Window, row: &Row, machine: &Machine) {
    let Some(course) = row.course() else {
        return;
    };
    let action = course.navpoints.first().and_then(|n| n.def.action());
    match action.filter(|_| course.is_standalone()) {
        Some(action) => {
            page.push(vec![Span::raw(format!("    {}", action.summary))], 4);
        }
        None => {
            let names = course.navpoints.iter().map(|n| clean_line(&n.def.name));
            let names = names.collect::<Vec<_>>().join(" → ");
            page.push(vec![Span::raw(format!("    {names}"))], 4);
        }
    }
    let (text, style) = match window.reason(row, machine) {
        Some(reason) => (format!("    Not ready: {reason}"), theme::work()),
        None => ("    Ready: r shows the start.".to_owned(), theme::dim()),
    };
    page.push(vec![Span::styled(text, style)], 4);
}

fn edit(window: &Window, editor: &Editor, screen: Rect) -> Page {
    let fixed = window.fixed();
    let title = if window.revision.is_some() {
        " Change the remaining steps "
    } else if editor.single {
        " Run one action "
    } else {
        " Chart a course "
    };
    let mut page = Page::new(title.to_owned(), WIDTH, screen);
    issue_line(&mut page, &window.issue);
    let course = &editor.course;
    let mut origin = format!("  {}", editor.origin);
    if editor.changed() {
        origin.push_str(", changed");
    }
    let label = if editor.single {
        "Action  "
    } else {
        "Course  "
    };
    page.push(
        vec![
            Span::styled(label, theme::dim()),
            Span::styled(clean_line(&course.name), theme::accent()),
            Span::styled(origin, theme::dim()),
        ],
        8,
    );
    page.lines.push(Line::default());
    if course.navpoints.is_empty() {
        page.text(
            "No navpoint. Press a to add one from the library.",
            theme::dim(),
        );
    }
    for (at, navpoint) in course.navpoints.iter().enumerate() {
        let active = at == editor.cursor;
        page.row(active, |page| {
            navpoint_lines(page, at, navpoint, active, editor.single);
            if at < fixed {
                let text = "     done or in work: it stays as it is";
                page.push(vec![Span::styled(text, theme::faint())], 5);
            }
        });
    }
    let asks = editor.asks();
    page.heading("Start values");
    let issue = if course.starts_with.contains(&Fact::LinearIssue) {
        "  a Linear issue: the issue above"
    } else {
        "  a bead: the issue above"
    };
    page.text(issue, theme::dim());
    for (at, fact) in asks.into_iter().enumerate() {
        let active = course.navpoints.len() + at == editor.cursor;
        let value = editor.values.get(&fact);
        page.row(active, |page| {
            let value = match value {
                Some(value) => Span::raw(value.clone()),
                None => Span::styled("missing: press enter", theme::work()),
            };
            let spans = vec![
                pointer(active),
                Span::styled(format!("{fact}: "), name_style(active)),
                value,
            ];
            page.push(spans, 4);
        });
    }
    // The start on a Linear issue has an import, so the checked start decides.
    let shown = editor.check.as_ref().map_or(course, |s| s.course());
    if shown.navpoints.len() > course.navpoints.len() {
        let text =
            "  The start on this Linear issue adds Import from Linear as the first navpoint.";
        page.text(text, theme::work());
    }
    leaves(&mut page, shown, window.revision.is_none());
    match &editor.check {
        Ok(_) => {
            page.heading("Ready");
            let text = match window.revision {
                Some(_) => "  s shows the change before the voyage gets it.",
                None => "  r shows the start before anything runs.",
            };
            page.text(text, theme::dim());
        }
        Err(problems) => {
            page.heading("Not ready");
            for problem in problems {
                page.push(
                    vec![Span::styled(format!("  {problem}"), theme::error())],
                    4,
                );
            }
        }
    }
    page
}

/// A navpoint: its settings, then its recovery.
fn navpoint_lines(page: &mut Page, at: usize, navpoint: &Navpoint, active: bool, single: bool) {
    let mut spans = vec![
        pointer(active),
        Span::styled(format!("{}. ", at + 1), theme::dim()),
        Span::styled(clean_line(&navpoint.def.name), name_style(active)),
        Span::styled(format!("  {}", settings(navpoint)), theme::dim()),
    ];
    if clean_line(&navpoint.def.name) != name_of_action(&navpoint.def) {
        let action = clean_line(&navpoint.def.action);
        spans.insert(3, Span::styled(format!(" ({action})"), theme::dim()));
    }
    page.push(spans, 5);
    if let Some(text) = &navpoint.def.settings.instructions {
        let line = format!("     “{}”", text::truncate(&clean_line(text), 160));
        page.push(vec![Span::styled(line, theme::dim())], 5);
    }
    let recovery = if single {
        "one attempt: each failure ends the voyage".to_owned()
    } else {
        recovery(&navpoint.on_failure)
    };
    page.push(
        vec![Span::styled(format!("     {recovery}"), theme::faint())],
        5,
    );
}

/// The id, the agent or the checks, and the time limit.
fn settings(navpoint: &Navpoint) -> String {
    let mut parts = vec![clean_line(&navpoint.id)];
    let settings = &navpoint.def.settings;
    match navpoint.def.action().map(|action| action.executor) {
        Some(Executor::Agent(_)) => {
            let choice = settings.agent.clone().unwrap_or_default();
            let mut agent = choice.agent.unwrap_or_else(|| "default agent".to_owned());
            for more in [choice.model, choice.effort].into_iter().flatten() {
                agent.push_str(&format!(" {more}"));
            }
            parts.push(clean_line(&agent));
        }
        Some(Executor::Checks) if settings.checks.is_empty() => parts.push("all checks".into()),
        Some(Executor::Checks) => parts.push(clean_line(&settings.checks.join(", "))),
        Some(Executor::Bdm) | None => {}
    }
    if let Some(minutes) = navpoint.time_limit() {
        parts.push(format!("{minutes} min"));
    }
    parts.join(" · ")
}

/// What can leave the machine.
fn leaves(page: &mut Page, course: &Course, simulates: bool) {
    if let Some(order) = course.ci_order() {
        page.heading("Order of the CI and the pull request");
        page.push(vec![Span::raw(format!("  {order}"))], 4);
        let needs = format!("  {}", order.needs());
        page.push(vec![Span::styled(needs, theme::dim())], 4);
    }
    page.heading("What may leave the machine");
    let mut agents = Vec::new();
    for navpoint in &course.navpoints {
        let Some(action) = navpoint.def.action() else {
            continue;
        };
        let id = clean_line(&navpoint.id);
        if matches!(action.executor, Executor::Agent(_)) {
            agents.push(id.clone());
        }
        let text = match action.effect {
            Effect::Local => continue,
            Effect::ReadsRemote => format!("  {id} reads a remote service."),
            Effect::Publishes => format!(
                "  {id} writes to a remote service. Each voyage needs your permission for it."
            ),
        };
        page.push(vec![Span::styled(text, theme::work())], 4);
    }
    if !agents.is_empty() {
        let text = format!(
            "  {}: the agent sends its instructions, the bead and the code that it reads to its \
             provider.",
            agents.join(", ")
        );
        page.push(vec![Span::raw(text)], 4);
    }
    if !simulates {
        return;
    }
    let text = "  This version only simulates: it starts no agent and no check, and nothing \
                leaves the machine.";
    page.push(vec![Span::styled(text, theme::dim())], 4);
}

/// The start question. It shows the plan of `start` and nothing else.
fn confirm(start: &CheckedStart, issue: &Issue, screen: Rect) -> Page {
    let course = start.course();
    let mut page = Page::new(" Start the voyage ".to_owned(), WIDTH, screen);
    let id = clean_line(issue.id().unwrap_or_default());
    page.push(
        vec![
            Span::raw("Start "),
            Span::styled(clean_line(&course.name), theme::accent()),
            Span::raw(" on "),
            Span::styled(id, theme::accent()),
            Span::raw("? y/n"),
        ],
        0,
    );
    page.text(
        "This is a simulation. Only this plan runs, one time.",
        theme::dim(),
    );
    page.lines.push(Line::default());
    issue_line(&mut page, issue);
    let branch = match start.inputs().get(&Fact::Bead) {
        Some(bead) => worktree::default_branch(bead),
        None => "after the import".to_owned(),
    };
    page.push(
        vec![Span::styled("Branch  ", theme::dim()), Span::raw(branch)],
        8,
    );
    for (fact, value) in start.inputs() {
        if !matches!(fact, Fact::Bead | Fact::LinearIssue) {
            page.push(vec![Span::raw(format!("        {fact}: {value}"))], 8);
        }
    }
    page.lines.push(Line::default());
    for (at, navpoint) in course.navpoints.iter().enumerate() {
        navpoint_lines(&mut page, at, navpoint, false, course.is_standalone());
    }
    leaves(&mut page, course, true);
    page
}

/// The question before a paused voyage gets new steps. It names each new
/// thing that leaves the machine.
fn revise(plan: &CheckedPlan, fixed: usize, screen: Rect) -> Page {
    let mut page = Page::new(" Save the remaining steps ".to_owned(), WIDTH, screen);
    if plan.scope().is_empty() {
        page.text("Give the voyage these steps? y/n", Style::new());
    } else {
        page.text("The new steps do more outside this machine:", theme::work());
        for change in plan.scope() {
            page.push(vec![Span::styled(format!("  {change}"), theme::work())], 4);
        }
        page.text(
            "A permits exactly this for this voyage and saves the steps. n goes back.",
            Style::new(),
        );
    }
    page.text(
        "The voyage stays paused. The completed steps and the attempts stay.",
        theme::dim(),
    );
    page.lines.push(Line::default());
    let steps = plan.course().navpoints.iter().enumerate().skip(fixed);
    for (at, navpoint) in steps {
        navpoint_lines(
            &mut page,
            at,
            navpoint,
            false,
            plan.course().is_standalone(),
        );
    }
    page
}

fn library(window: &Window, at: usize, screen: Rect) -> Page {
    let mut page = Page::new(" Add a navpoint ".to_owned(), QUESTION_WIDTH, screen);
    for (index, def) in window.navpoints().iter().enumerate() {
        let active = index == at;
        page.row(active, |page| {
            let mut spans = vec![
                pointer(active),
                Span::styled(clean_line(&def.name), name_style(active)),
            ];
            if def.name != name_of_action(def) {
                let action = format!("  {}", clean_line(&def.action));
                spans.push(Span::styled(action, theme::dim()));
            }
            page.push(spans, 4);
            if let Some(action) = def.action().filter(|_| active) {
                page.push(vec![Span::raw(format!("    {}", action.summary))], 4);
                let facts = |facts: &[Fact]| {
                    let texts: Vec<String> = facts.iter().map(ToString::to_string).collect();
                    texts.join(", ")
                };
                let text = format!(
                    "    Needs {}. Gives {}.",
                    facts(action.needs),
                    facts(action.gives)
                );
                page.push(vec![Span::styled(text, theme::dim())], 4);
            }
        });
    }
    page
}

/// The question before a change that gives a return another meaning.
fn question(editor: &Editor, change: &Change, screen: Rect) -> Page {
    let mut page = Page::new(" Change a return route ".to_owned(), QUESTION_WIDTH, screen);
    let removes = change.course.navpoints.len() < editor.course.navpoints.len();
    page.text(
        "This change gives a return another meaning. Make it? y/n",
        Style::new(),
    );
    for (old, new) in &change.routes {
        page.lines.push(Line::default());
        let head = format!("{}: {} → return to {}", old.from, old.on, old.to);
        page.text(head, theme::accent());
        page.push(vec![Span::raw(format!("  now    {}", way(old, false)))], 9);
        page.push(
            vec![Span::raw(format!("  after  {}", way(new, removes)))],
            9,
        );
    }
    page
}

fn way(route: &Route, removes: bool) -> String {
    if !route.repeats.is_empty() {
        return format!("runs {} again", route.repeats.join(", "));
    }
    let why = if removes {
        "is not in the course"
    } else {
        "is not earlier"
    };
    format!("not valid: {} {why}. Select another destination.", route.to)
}

/// The form of a navpoint.
fn step(form: &StepForm, screen: Rect) -> Page {
    let title = format!(" Navpoint {} ", clean_line(form.id()));
    let mut page = Page::new(title, WIDTH, screen);
    page.text(form.action.summary, theme::dim());
    if form.reviews() {
        let text = "The reviewer is always a fresh session, also with the agent of the work.";
        page.text(text, theme::dim());
    }
    let field = page.inner.saturating_sub(LABEL).max(1);
    for kind in form.fields() {
        let active = kind == form.field;
        let values = values(form, kind, field);
        if active {
            let column = |input: &tui_input::Input| {
                let scroll = input.visual_scroll(field);
                input.visual_cursor().saturating_sub(scroll)
            };
            page.cursor = form
                .input()
                .map(|input| (page.lines.len(), LABEL + column(input)));
            if kind == StepField::Instructions {
                let wrapped = form.instructions.wrap(field);
                let first = first_row(wrapped.cursor.0);
                let (row, column) = wrapped.cursor;
                page.cursor = Some((page.lines.len() + row - first, LABEL + column));
            }
        }
        page.row(active, |page| {
            for (at, value) in values.into_iter().enumerate() {
                let label = if at == 0 { kind.label() } else { "" };
                let style = if active {
                    theme::accent_bold()
                } else {
                    theme::dim()
                };
                let mut spans = vec![
                    pointer(active && at == 0),
                    Span::styled(text::pad(label, LABEL - 2), style),
                ];
                spans.extend(value);
                page.lines.push(Line::from(spans));
            }
        });
    }
    page
}

/// The first visible row of the instructions with the cursor in `row`.
fn first_row(row: usize) -> usize {
    row.saturating_sub(TEXT_ROWS - 1)
}

/// The rows of a value.
fn values(form: &StepForm, kind: StepField, field: usize) -> Vec<Vec<Span<'static>>> {
    let rule = |rule: &Rule| {
        let kinds = form.kinds();
        let names = kinds.iter().map(|kind| kind.label().to_owned());
        radio(names, |i| kinds[i] == rule.kind, field)
    };
    let to = |rule: &Rule| {
        let id = rule.to.clone().unwrap_or_default();
        let earlier = form.earlier.iter().enumerate();
        let found = earlier.clone().find(|(_, (other, _))| *other == id);
        let (text, style) = match found {
            Some((at, (_, name))) => (format!("‹ {}. {name} · {id} ›", at + 1), Style::new()),
            None => (format!("‹ {id}: not earlier ›"), theme::error()),
        };
        vec![vec![Span::styled(text::truncate(&text, field), style)]]
    };
    let times = |times: u32| vec![vec![Span::raw(format!("‹ {times} ›"))]];
    match kind {
        StepField::Name => vec![vec![input_span(&form.name, "Required", field)]],
        StepField::Agent => {
            let names = std::iter::once("Default".to_owned())
                .chain(form.agents.iter().map(|agent| agent.name.clone()));
            radio(names, |i| i == form.agent, field)
        }
        StepField::Model => {
            let hint = "Default: the model of the agent";
            vec![vec![input_span(&form.model, hint, field)]]
        }
        StepField::Effort => {
            let levels = form.efforts();
            let at = form.effort.as_ref();
            let at = at.and_then(|e| levels.iter().position(|l| l == e));
            let names = std::iter::once("Default".to_owned()).chain(levels);
            radio(names, |i| i == at.map_or(0, |at| at + 1), field)
        }
        StepField::Instructions if form.instructions.is_empty() => {
            let hint = "Optional: more instructions for the agent";
            let hint = text::truncate(hint, field);
            vec![vec![Span::styled(hint, theme::faint())]]
        }
        StepField::Instructions => {
            let wrapped = form.instructions.wrap(field);
            let first = if form.field == kind {
                first_row(wrapped.cursor.0)
            } else {
                0
            };
            let rows = wrapped.rows.into_iter().skip(first).take(TEXT_ROWS);
            rows.map(|row| vec![Span::raw(row)]).collect()
        }
        StepField::Checks if form.checks.is_empty() => vec![vec![Span::styled(
            text::truncate("no configured check ([[delegate.checks]])", field),
            theme::error(),
        )]],
        StepField::Checks => {
            let mut rows = Vec::new();
            if form.checks.iter().all(|(_, named)| !named) {
                rows.push(vec![Span::styled("all checks", theme::dim())]);
            }
            for (at, (name, named)) in form.checks.iter().enumerate() {
                let mark = if *named { "[x]" } else { "[ ]" };
                let text = text::truncate(&format!("{mark} {}", clean_line(name)), field);
                let selected = form.field == kind && at == form.check;
                rows.push(vec![Span::styled(text, name_style(selected))]);
            }
            rows
        }
        StepField::Time => {
            let hint = format!("Default: {}", form.action.timeout_minutes);
            vec![vec![input_span(&form.minutes, &hint, field)]]
        }
        StepField::Defect => rule(&form.defect),
        StepField::DefectTo => to(&form.defect),
        StepField::DefectTimes => times(form.defect.times),
        StepField::Trouble => rule(&form.trouble),
        StepField::TroubleTo => to(&form.trouble),
        StepField::TroubleTimes => times(form.trouble.times),
        StepField::Exhausted => {
            let names = ["Ask", "Stop"].map(str::to_owned).into_iter();
            radio(
                names,
                |i| (i == 1) == (form.exhausted == Exhausted::Stop),
                field,
            )
        }
    }
}
