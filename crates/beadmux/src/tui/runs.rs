//! The runs (`W`, ARCHITECTURE 9.18): the list of all work, the details of
//! one run, and the controls of a voyage.
//!
//! This module holds the state, the keys and the text. [`Runs`] gives the
//! status and the group of each run, as for `bdm run`. To open the window or
//! to read it sends no command: only the keys of the controls do.

use beadmux_beads::BeadId;
use beadmux_core::course::control::Decided;
use beadmux_core::course::question::{Choice, Place, Question};
use beadmux_core::course::runner::{Outcome as Ended, State, Voyage};
use beadmux_core::course::status::{Fleet, Need as VoyageNeed, Verdict};
use beadmux_core::decisions::clean_line;
use beadmux_core::runs::{
    self, Agent, Counts, Group, Need, Outcome, Run, Runs, Source, StepState, Unit,
};
use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use tui_input::Input;
use uuid::Uuid;

use super::app::{App, Level};
use super::pr_details::checks_text;
use super::text::{self, DocLine};
use super::{keymap, textarea, theme};
use crate::cli::course::Control;
use crate::cli::runs::{progress_cell, work_cell, work_text};

/// The columns of a label.
const LABEL: usize = 10;
/// The longest reason in the list, in columns.
const REASON: usize = 200;
/// The rows of a page in the list.
const PAGE: usize = 5;
/// The most beads of a run in its details.
const BEADS: usize = 8;
/// The most runs of a bead in the details of the bead.
const BEAD_RUNS: usize = 3;

/// The work of the project at one time.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub runs: Runs,
    /// The records of the voyages, for their controls and their attempts.
    pub fleet: Fleet,
}

impl Found {
    fn run(&self, id: &str) -> Option<&Run> {
        self.runs.runs.iter().find(|run| run.id == id)
    }

    pub fn voyage(&self, id: &str) -> Option<&Voyage> {
        self.fleet.voyages.iter().find(|v| v.start.id == id)
    }
}

/// A command of the operator on the voyage `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub id: String,
    pub control: Control,
}

/// A message from the executor.
#[derive(Debug, Clone)]
pub enum Event {
    Found(Found),
    /// The end of a command: the message for the operator.
    Done {
        id: String,
        result: Result<String, String>,
    },
}

/// Something that the operator types.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    PauseReason,
    TakeOverReason,
    /// The note of an answer.
    Note(Uuid, Choice),
}

/// A question over the window. It is for one voyage.
#[derive(Debug, Clone)]
pub enum Dialog {
    Input(Ask, Input),
    /// Resume at the navpoint with this id.
    Resume(String),
    /// Run this navpoint one more time.
    Retry(String),
    /// The options of a question, and the selected one.
    Choose(Uuid, usize),
}

/// Which runs the list shows. The model decides the group of a run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Group(Group),
}

impl Filter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Group(Group::NeedsAttention),
        Self::Group(Group::Running),
        Self::Group(Group::Queued),
        Self::Group(Group::Finished),
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Group(Group::NeedsAttention) => "Needs attention",
            Self::Group(Group::Running) => "Running",
            Self::Group(Group::Queued) => "Queued",
            Self::Group(Group::Finished) => "Finished",
        }
    }

    fn shows(self, run: &Run) -> bool {
        match self {
            Self::All => true,
            Self::Group(group) => run.group == group,
        }
    }

    fn step(self, by: usize) -> Self {
        let at = Self::ALL.iter().position(|filter| *filter == self);
        Self::ALL[(at.unwrap_or_default() + by) % Self::ALL.len()]
    }
}

/// The window.
#[derive(Debug, Clone, Default)]
pub struct Window {
    /// The id of the selected run. It can be an id that is not in the list
    /// any more: the selection never goes to another run without a key.
    pub selected: Option<String>,
    /// The last place of the selected run in the list.
    at: usize,
    /// The bead that the tree had selected.
    pub bead: Option<String>,
    /// The list has only the runs of `bead`.
    pub only_bead: bool,
    /// The first read of the runs selected a row.
    is_placed: bool,
    pub filter: Filter,
    /// True: the details of the selected run.
    pub detail: bool,
    pub scroll: usize,
    pub dialog: Option<Dialog>,
    /// A command on this voyage runs.
    pub busy: Option<String>,
}

/// What a key asks from the application.
#[derive(Debug)]
pub enum Effect {
    Close,
    Send(Control),
    Say(Level, String),
    Session(String),
    Inbox(BeadId),
    /// The Queue panel with this bead.
    Queue(String),
    /// The Delegate window.
    Delegate,
    /// The bead in the tree.
    Bead(BeadId),
    Edit,
    Copy {
        text: String,
        label: &'static str,
    },
}

fn say(text: impl Into<String>) -> Option<Effect> {
    Some(Effect::Say(Level::Info, text.into()))
}

/// True when `run` works on `bead`. A coordinated run works on its epic and
/// on each of its beads.
fn has_bead(run: &Run, bead: &str) -> bool {
    run.scope.epic.as_deref() == Some(bead) || run.scope.beads.iter().any(|b| b.id == bead)
}

impl Window {
    /// The window for the selected bead of the tree, if any.
    pub fn new(bead: Option<String>) -> Self {
        Self {
            bead,
            ..Self::default()
        }
    }

    /// The details of the run `id`.
    pub fn of_run(bead: Option<String>, id: &str) -> Self {
        Self {
            selected: Some(id.to_owned()),
            detail: true,
            is_placed: true,
            ..Self::new(bead)
        }
    }

    /// The runs of the present scope, without the filter.
    fn scoped<'a>(&self, found: &'a Found) -> impl Iterator<Item = &'a Run> {
        let bead = self.bead.clone().filter(|_| self.only_bead);
        let runs = found.runs.runs.iter();
        runs.filter(move |run| bead.as_ref().is_none_or(|bead| has_bead(run, bead)))
    }

    /// The runs in the list, in the order of the model.
    pub fn rows<'a>(&self, found: &'a Found) -> Vec<&'a Run> {
        let filter = self.filter;
        self.scoped(found).filter(|run| filter.shows(run)).collect()
    }

    /// The place of the selected run in the list.
    pub fn index(&self, rows: &[&Run]) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        rows.iter().position(|run| run.id == selected)
    }

    /// The run that the keys act on. In the list, this is only a run that the
    /// operator sees.
    pub fn target<'a>(&self, found: &'a Found) -> Option<&'a Run> {
        if self.detail {
            return found.run(self.selected.as_deref()?);
        }
        let rows = self.rows(found);
        self.index(&rows).map(|at| rows[at])
    }

    fn voyage<'a>(&self, found: &'a Found) -> Option<&'a Voyage> {
        found.voyage(self.selected.as_deref()?)
    }

    fn select(&mut self, rows: &[&Run], at: usize) {
        self.selected = rows.get(at).map(|run| run.id.clone());
        self.at = at;
    }

    /// The operator changed the filter or the scope.
    fn reselect(&mut self, found: Option<&Found>) {
        let Some(found) = found else { return };
        let rows = self.rows(found);
        let at = self.index(&rows).unwrap_or_default();
        self.select(&rows, at);
    }

    /// The active input, for a paste.
    pub fn input(&mut self) -> Option<&mut Input> {
        match &mut self.dialog {
            Some(Dialog::Input(_, input)) => Some(input),
            _ => None,
        }
    }

    pub fn hints(&self, found: Option<&Found>) -> Vec<(&'static str, &'static str)> {
        let run = found.and_then(|found| self.target(found));
        let is_voyage = run.is_some_and(|run| run.source == Source::Voyage);
        let set = match &self.dialog {
            Some(Dialog::Input(..)) => keymap::VOYAGE_INPUT_HINTS,
            Some(Dialog::Resume(_) | Dialog::Retry(_)) => keymap::VOYAGE_CONFIRM_HINTS,
            Some(Dialog::Choose(..)) => keymap::VOYAGE_CHOICE_HINTS,
            None if self.detail && is_voyage => keymap::RUN_VOYAGE_HINTS,
            None if self.detail => keymap::RUN_HINTS,
            None if is_voyage => keymap::RUNS_VOYAGE_HINTS,
            None => keymap::RUNS_HINTS,
        };
        set.to_vec()
    }

    /// The runs changed. A question about an old state closes. Returns the
    /// message for the operator.
    pub fn sync(&mut self, found: &Found) -> Option<String> {
        if !self.is_placed {
            self.is_placed = true;
            let bead = self.bead.as_deref();
            let mut runs = found.runs.runs.iter();
            self.only_bead = bead.is_some_and(|bead| runs.any(|run| has_bead(run, bead)));
        }
        let rows = self.rows(found);
        match self.index(&rows) {
            Some(at) => self.at = at,
            None if self.selected.is_none() => self.select(&rows, 0),
            None => {}
        }
        let is_present = match (&self.dialog, self.voyage(found)) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(Dialog::Resume(step)), Some(v)) => v.progress.current == *step,
            (Some(Dialog::Retry(step)), Some(v)) => failed_step(v) == Some(step.as_str()),
            (Some(Dialog::Choose(id, _) | Dialog::Input(Ask::Note(id, _), _)), Some(v)) => {
                open_question(v).is_some_and(|question| question.id == *id)
            }
            (Some(Dialog::Input(..)), Some(v)) => v.progress.is_active() || is_held(v),
        };
        (!is_present).then(|| {
            self.dialog = None;
            "The run changed, so bdm sent nothing.".to_owned()
        })
    }

    /// A key of the window. `max` is the largest first line and `page` the
    /// height of a page.
    pub fn on_key(
        &mut self,
        key: KeyEvent,
        found: Option<&Found>,
        max: usize,
        page: usize,
    ) -> Option<Effect> {
        if let Some(dialog) = self.dialog.take() {
            let voyage = found.and_then(|found| self.voyage(found));
            return self.on_dialog_key(dialog, key, voyage);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let code = match key.code {
            KeyCode::Char('d') if ctrl => KeyCode::PageDown,
            KeyCode::Char('u') if ctrl => KeyCode::PageUp,
            _ if ctrl => return None,
            code => code,
        };
        let is_handled = match self.detail {
            true => self.on_scroll_key(code, max, page),
            false => self.on_list_key(code, found),
        };
        if is_handled {
            return None;
        }
        match code {
            KeyCode::Esc | KeyCode::Char('q') if self.detail => {
                (self.detail, self.scroll) = (false, 0);
                None
            }
            KeyCode::Esc | KeyCode::Char('q' | 'W') => Some(Effect::Close),
            KeyCode::Tab if !self.detail && self.bead.is_none() => {
                say("The tree has no selected bead.")
            }
            code => {
                let found = found?;
                match self.target(found) {
                    Some(run) => self.on_run_key(code, run, found.voyage(&run.id)),
                    None => None,
                }
            }
        }
    }

    fn on_scroll_key(&mut self, code: KeyCode, max: usize, page: usize) -> bool {
        let scroll = self.scroll;
        let to = match code {
            KeyCode::PageDown => scroll + page,
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::Down | KeyCode::Char('j') => scroll + 1,
            KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => max,
            _ => return false,
        };
        self.scroll = to.min(max);
        true
    }

    fn on_list_key(&mut self, code: KeyCode, found: Option<&Found>) -> bool {
        match code {
            KeyCode::Right | KeyCode::Char('l') => self.filter = self.filter.step(1),
            KeyCode::Left | KeyCode::Char('h') => {
                self.filter = self.filter.step(Filter::ALL.len() - 1);
            }
            KeyCode::Tab if self.bead.is_some() => self.only_bead = !self.only_bead,
            _ => return self.on_move_key(code, found),
        }
        self.reselect(found);
        true
    }

    fn on_move_key(&mut self, code: KeyCode, found: Option<&Found>) -> bool {
        let rows = found.map(|found| self.rows(found)).unwrap_or_default();
        let last = rows.len().saturating_sub(1);
        // Without the selected run, its old place has the next run.
        let (at, by) = match self.index(&rows) {
            Some(at) => (at, 1),
            None => (self.at.min(last), 0),
        };
        let to = match code {
            KeyCode::Down | KeyCode::Char('j') => at + by,
            KeyCode::Up | KeyCode::Char('k') => at.saturating_sub(by),
            KeyCode::PageDown => at + by * PAGE,
            KeyCode::PageUp => at.saturating_sub(by * PAGE),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            _ => return false,
        };
        self.select(&rows, to.min(last));
        true
    }

    fn on_run_key(&mut self, code: KeyCode, run: &Run, voyage: Option<&Voyage>) -> Option<Effect> {
        match code {
            KeyCode::Enter if !self.detail => (self.detail, self.scroll) = (true, 0),
            KeyCode::Char('a') => {
                if let Some(question) = voyage.and_then(open_question) {
                    if self.busy.is_some() {
                        return say(BUSY);
                    }
                    self.dialog = Some(Dialog::Choose(question.id, 0));
                    return None;
                }
                return answer(run);
            }
            KeyCode::Char('o') => return controls(run),
            KeyCode::Char('p' | 'r' | 'R' | 'T' | 'e') => {
                return match (run.source, voyage) {
                    (Source::Voyage, Some(voyage)) => self.on_control_key(code, voyage),
                    (Source::Voyage, None) => say("bdm cannot read the steps of this run now."),
                    _ if run.outcome.is_some() => say(ended(run)),
                    (Source::Queue, _) => say("The queue has the keys for this run: press o."),
                    (Source::Delegated, _) => {
                        say("The Delegate window has the keys for this run: press o.")
                    }
                    (Source::Session, _) => say("The agent has the keys for this run: press s."),
                };
            }
            KeyCode::Char('s') => {
                return match session_of(run, voyage) {
                    Some(session) => Some(Effect::Session(session)),
                    None => say("This run has no agent session now."),
                };
            }
            KeyCode::Char('i') => {
                let asked = run.requests.iter().find_map(|r| r.decision.clone());
                let asked = asked.or_else(|| voyage.and_then(|v| v.status().decision));
                return match asked {
                    Some(record) => Some(Effect::Inbox(BeadId::new(record))),
                    None => say("This run has no decision in the inbox."),
                };
            }
            KeyCode::Char('b') => {
                let own = self.bead.as_ref().filter(|bead| has_bead(run, bead));
                let first = || run.scope.beads.first().map(|bead| &bead.id);
                let bead = own.or(run.scope.epic.as_ref()).or_else(first);
                return match bead {
                    Some(bead) => Some(Effect::Bead(BeadId::new(bead.clone()))),
                    None => say("This run has no bead."),
                };
            }
            KeyCode::Char('y') => return copy(run, voyage),
            _ => {}
        }
        None
    }

    /// The controls of a voyage. Each one asks before it sends a command.
    fn on_control_key(&mut self, code: KeyCode, voyage: &Voyage) -> Option<Effect> {
        if self.busy.is_some() {
            return say(BUSY);
        }
        let status = voyage.status();
        match code {
            KeyCode::Char('p' | 'T') if !voyage.progress.is_active() && !is_held(voyage) => {
                return say(format!("{} is {}.", status.id, status.label()));
            }
            KeyCode::Char('p') if voyage.hold.is_some() => {
                return say(format!("{} has a pause already.", status.id));
            }
            KeyCode::Char('p') => {
                self.dialog = Some(Dialog::Input(Ask::PauseReason, Input::default()));
            }
            KeyCode::Char('T') => {
                self.dialog = Some(Dialog::Input(Ask::TakeOverReason, Input::default()));
            }
            KeyCode::Char('r') if open_question(voyage).is_some() => {
                return say("It has an open question. Press a to answer it.");
            }
            KeyCode::Char('r') if voyage.hold.is_some() || status.need.is_some() => {
                if status.need == Some(VoyageNeed::Dialog) && voyage.hold.is_none() {
                    return say(format!("Resume cannot help: {}.", status.next));
                }
                self.dialog = Some(Dialog::Resume(voyage.progress.current.clone()));
            }
            KeyCode::Char('r') => {
                return say(format!("{} is {}.", status.id, status.label()));
            }
            KeyCode::Char('R') => match failed_step(voyage) {
                Some(step) => self.dialog = Some(Dialog::Retry(step.to_owned())),
                None => return say("Only the action that failed last can run again."),
            },
            KeyCode::Char('e') => match voyage.plan_problem() {
                None => return Some(Effect::Edit),
                Some(problem) => return say(format!("The steps cannot change: {problem}.")),
            },
            _ => {}
        }
        None
    }

    fn on_dialog_key(
        &mut self,
        dialog: Dialog,
        key: KeyEvent,
        voyage: Option<&Voyage>,
    ) -> Option<Effect> {
        let voyage = voyage?;
        let yes = matches!(key.code, KeyCode::Char('y' | 'Y'));
        let no = matches!(key.code, KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc);
        match dialog {
            Dialog::Input(ask, input) => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => {
                    let text = input.value().trim();
                    let text = (!text.is_empty()).then(|| text.to_owned());
                    Some(Effect::Send(match ask {
                        Ask::PauseReason => Control::Pause { reason: text },
                        Ask::TakeOverReason => Control::TakeOver { reason: text },
                        Ask::Note(question, choice) => Control::Answer(Decided {
                            question,
                            choice,
                            text,
                        }),
                    }))
                }
                _ => {
                    let mut input = input;
                    textarea::edit(&mut input, key);
                    self.dialog = Some(Dialog::Input(ask, input));
                    None
                }
            },
            Dialog::Resume(_) if yes => Some(Effect::Send(Control::Resume)),
            Dialog::Retry(navpoint) if yes => Some(Effect::Send(Control::Retry { navpoint })),
            Dialog::Choose(id, at) => {
                let last = Choice::ALL.len() - 1;
                self.dialog = match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => None,
                    KeyCode::Enter => open_question(voyage)
                        .map(|_| Dialog::Input(Ask::Note(id, Choice::ALL[at]), Input::default())),
                    KeyCode::Down | KeyCode::Char('j') => {
                        Some(Dialog::Choose(id, (at + 1).min(last)))
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        Some(Dialog::Choose(id, at.saturating_sub(1)))
                    }
                    _ => Some(Dialog::Choose(id, at)),
                };
                None
            }
            _ if no => None,
            dialog => {
                self.dialog = Some(dialog);
                None
            }
        }
    }
}

/// The operator can still command a voyage in these states.
fn is_held(voyage: &Voyage) -> bool {
    matches!(
        voyage.progress.state,
        State::Paused | State::Decision | State::Interrupted
    )
}

/// The question that has its answer here and not in the inbox.
fn open_question(voyage: &Voyage) -> Option<&Question> {
    let question = voyage.progress.question.as_ref()?;
    let is_here = matches!(question.place, Place::Voyage | Place::Pending);
    (voyage.progress.state == State::Decision && is_here && question.answer.is_none())
        .then_some(question)
}

/// The navpoint that a retry can run again.
fn failed_step(voyage: &Voyage) -> Option<&str> {
    let p = &voyage.progress;
    let last = p.attempts.last()?;
    let is_failure = matches!(
        last.outcome,
        Some(Ended::Failed(..) | Ended::Rejected(_) | Ended::Held(_))
    );
    let is_stopped = matches!(
        p.state,
        State::Failed | State::Decision | State::Interrupted
    );
    (is_failure && is_stopped && p.outstanding.is_none()).then_some(last.navpoint.as_str())
}

const BUSY: &str = "The last command still runs. Press the key again.";

fn ended(run: &Run) -> String {
    format!("This run ended: {}.", run.label())
}

/// The place where the operator answers the most urgent request.
fn answer(run: &Run) -> Option<Effect> {
    let Some(request) = run.requests.first() else {
        return say("This run asks for nothing.");
    };
    match (request.need, &request.session, &request.decision) {
        // The answer of a dialog is a key in its session.
        (Need::Dialog, Some(session), _) => Some(Effect::Session(session.clone())),
        (Need::Decision, _, Some(record)) => Some(Effect::Inbox(BeadId::new(record.clone()))),
        _ if run.source == Source::Voyage => say("This run has no open question."),
        _ => controls(run),
    }
}

/// The place that has the controls of `run` today.
fn controls(run: &Run) -> Option<Effect> {
    match run.source {
        Source::Voyage => say("The keys for this run are in this window."),
        Source::Queue => {
            let bead = run.scope.beads.first()?;
            Some(Effect::Queue(bead.id.clone()))
        }
        Source::Delegated if run.outcome.is_some() => say(ended(run)),
        Source::Delegated => Some(Effect::Delegate),
        Source::Session => session_of(run, None).map(Effect::Session),
    }
}

/// The session to look at: the one with a dialog, the one of the last attempt,
/// else the first agent. A name without its session can be the name of a
/// later agent, so it does not count.
fn session_of(run: &Run, voyage: Option<&Voyage>) -> Option<String> {
    if let Some(session) = run.requests.iter().find_map(|r| r.session.clone()) {
        return Some(session);
    }
    let present: Vec<&Agent> = run.agents.iter().filter(|a| a.is_present).collect();
    let last = voyage.and_then(|voyage| voyage.status().session);
    let last = present.iter().find(|a| Some(&a.session) == last.as_ref());
    let agent = last
        .or_else(|| present.iter().find(|agent| agent.is_live()))
        .or(present.first());
    agent.map(|agent| agent.session.clone())
}

fn copy(run: &Run, voyage: Option<&Voyage>) -> Option<Effect> {
    let last = voyage.and_then(|voyage| voyage.progress.attempts.last());
    let evidence = last.and_then(|attempt| attempt.evidence.first().cloned());
    let found = [
        (run.pull_request.clone(), "the pull request"),
        (evidence, "the evidence of the last attempt"),
        (voyage.and_then(|v| v.status().tests), "the test result"),
    ];
    let mut found = found.into_iter();
    match found.find_map(|(text, label)| Some((text?, label))) {
        Some((text, label)) => Some(Effect::Copy { text, label }),
        None => say("This run has no pull request and no evidence."),
    }
}

fn style_of(run: &Run) -> Style {
    match (run.group, run.outcome, run.state) {
        (Group::NeedsAttention, ..) | (_, _, runs::State::Paused) => theme::work(),
        (_, Some(Outcome::Failed), _) => theme::error(),
        (Group::Finished | Group::Queued, ..) => theme::dim(),
        (_, _, runs::State::Idle | runs::State::Unknown) => Style::new(),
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
        Span::styled(super::text::pad(label, LABEL), theme::dim()),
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
pub fn head(window: &Window, found: &Found, room: usize) -> Vec<DocLine> {
    let mut scope = Vec::new();
    match (&window.bead, window.only_bead) {
        (Some(bead), true) => {
            scope.push(Span::styled(clean_line(bead), theme::accent()));
            scope.push(Span::styled("  tab: the project", theme::dim()));
            // The project can need the operator while the bead does not.
            let needs = found.runs.counts().needs_attention;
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
        let count = window.scoped(found).filter(|run| filter.shows(run)).count();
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
    out.push(DocLine::blank());
    out
}

/// Why the list has no selected row, if so.
pub fn note(window: &Window, rows: &[&Run]) -> Option<DocLine> {
    let text = match (rows.is_empty(), window.filter, window.only_bead) {
        (false, ..) if window.index(rows).is_some() => return None,
        (false, ..) => "The selected run is not in this list now. j selects the next one.",
        (true, Filter::Group(_), _) => "No run here. ← → change the filter.",
        (true, Filter::All, true) => "No run on this bead. tab shows the project.",
        (true, Filter::All, false) => {
            "No run in this project. t starts an agent, V charts a course."
        }
    };
    Some(plain(text, theme::dim(), 0))
}

/// The rows of the list, each with its lines.
pub fn list(rows: &[&Run], selected: Option<usize>) -> Vec<Vec<DocLine>> {
    let rows = rows.iter().enumerate();
    rows.map(|(at, run)| {
        let active = Some(at) == selected;
        let name = if active {
            theme::accent_bold()
        } else {
            Style::new()
        };
        let mut head = vec![
            Span::styled(if active { "› " } else { "  " }, theme::accent_bold()),
            Span::styled(work_cell(&run.scope), name),
            Span::raw(format!("  {}  ", clean_line(&run.title))),
            Span::styled(run.label(), style_of(run)),
        ];
        if run.simulation {
            head.push(Span::styled("  simulation", theme::faint()));
        }
        let mut lines = vec![DocLine::new(head).indented(4)];
        lines.push(plain(place(run), theme::dim(), 4));
        if let Some(reason) = &run.reason {
            let reason = text::truncate(&clean_line(reason), REASON);
            lines.push(plain(reason, theme::dim(), 4));
        }
        lines
    })
    .collect()
}

/// The next action of the operator for a run whose record does not name it.
fn next_key(run: &Run) -> Option<&'static str> {
    let need = run.requests.first().map(|request| request.need);
    match (need, run.source) {
        (Some(Need::Dialog), _) => Some("answer the dialog in its session: a"),
        (Some(Need::Decision), _) => Some("answer the question in the inbox: a"),
        (Some(_), Source::Queue) => Some("look at the entry in the queue: o"),
        (Some(_), Source::Delegated) => Some("look at the run in the Delegate window: o"),
        (None, Source::Session) if run.state == runs::State::Idle => {
            Some("give the agent a prompt: s")
        }
        _ => None,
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
pub fn detail(app: &App, run: &Run, voyage: Option<&Voyage>) -> Vec<DocLine> {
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
    let next = run.next.as_deref().or_else(|| next_key(run));
    if let Some(next) = next {
        out.push(field("Next", next, Style::new(), None));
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
        ("Decision", decision, Some("i")),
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
    let actions: Vec<&str> = run.actions.iter().map(|a| a.kind.label()).collect();
    if !actions.is_empty() {
        out.push(field("Possible", &actions.join(" · "), theme::dim(), None));
    }
    out.push(field("Started", &time(run.started_at), theme::dim(), None));

    // One request is the reason already.
    if run.requests.len() > 1 {
        out.extend(heading("Needs attention"));
        for request in &run.requests {
            let bead = request.bead.as_ref();
            let bead = bead.map_or_else(String::new, |bead| format!("{bead} "));
            let text = clean_line(&request.text);
            let text = format!("{bead}{}: {text}", request.need.label());
            out.push(plain(text, Style::new(), 2));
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
    let shown = session_of(run, voyage);
    for agent in &run.agents {
        out.push(agent_line(agent, shown.as_deref()));
    }
    if let Some(voyage) = voyage {
        out.extend(history(voyage));
    }
    out
}

/// `shown` is the session that `s` opens.
fn agent_line(agent: &Agent, shown: Option<&str>) -> DocLine {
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
    if agent.is_present && shown == Some(agent.session.as_str()) {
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
    let own: Vec<&Run> = own.filter(|run| has_bead(run, id.as_str())).collect();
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
        if let Some(next) = first.next.as_deref().or_else(|| next_key(first)) {
            let text = format!("Next: {}", clean_line(next));
            out.push(plain(text, theme::dim(), 0));
        }
    }
    out
}

/// The runs that are not finished, in the Activity view. The dialogs and the
/// decisions have their own line, so this one does not call for the operator.
pub fn activity_line(app: &App) -> Option<Line<'static>> {
    let Counts {
        needs_attention,
        running,
        queued,
        ..
    } = app.runs.as_ref()?.runs.counts();
    (needs_attention + running + queued > 0).then(|| {
        let text =
            format!(" · {needs_attention} need attention · {running} running · {queued} queued");
        Line::from(vec![
            Span::styled("Runs", theme::heading()),
            Span::styled(text, theme::dim()),
            Span::styled("  W", theme::accent()),
            Span::styled(" opens the list", theme::dim()),
        ])
    })
}

#[cfg(test)]
mod tests;
