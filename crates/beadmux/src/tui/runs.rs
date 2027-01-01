//! The runs (`W`, ARCHITECTURE 9.18): the list of all work, the details of
//! one run, its controls, the queue and the requests that wait for the
//! operator.
//!
//! This module holds the state, the keys and the text. The model decides the
//! group of each run and which actions it has ([`Run::action`]), as for
//! `bdm run`. A key asks the model, and the window keeps the [`Action`] while
//! its question is open: an action that the run does not have any more closes
//! its question and sends nothing.

use beadmux_beads::BeadId;
use beadmux_core::course::control::Decided;
use beadmux_core::course::runner::Voyage;
use beadmux_core::course::status::Fleet;
use beadmux_core::queue::{ConfirmedStage, QueueEntry};
use beadmux_core::runs::{
    Action, ActionKind, Attention, Group, Need, Run, Runs, Source, Unavailable,
};
use beadmux_core::start::{Consent, Preview};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::Input;

use super::app::Level;
use super::fields::scroll_key;
use super::queue::Change;
use crate::cli::course::Control;
use crate::cli::runs::refusal_text;

mod dialog;
mod text;

pub use dialog::{Ask, Dialog, Menu, MenuRow, Pick, confirm_lines};
pub use text::{activity_line, bead_section, detail, gone, head, list, note};

/// The rows of a page in the list.
const PAGE: usize = 5;

/// The work of the project at one time.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub runs: Runs,
    /// The records of the voyages, for their controls and their attempts.
    pub fleet: Fleet,
    /// What waits for the operator, the most urgent first.
    attention: Vec<Attention>,
}

/// A row of the list.
#[derive(Debug, Clone, Copy)]
pub enum Row<'a> {
    Run(&'a Run),
    /// A question that no run of the list asked. Its bead can be closed or
    /// gone.
    Question(&'a Attention),
}

impl<'a> Row<'a> {
    pub fn id(self) -> &'a str {
        match self {
            Self::Run(run) => &run.id,
            Self::Question(item) => &item.id,
        }
    }

    pub fn run(self) -> Option<&'a Run> {
        match self {
            Self::Run(run) => Some(run),
            Self::Question(_) => None,
        }
    }

    fn has_bead(self, bead: &str) -> bool {
        match self {
            Self::Run(run) => has_bead(run, bead),
            Self::Question(item) => [&item.bead, &item.decision]
                .into_iter()
                .any(|id| id.as_deref() == Some(bead)),
        }
    }

    fn group(self) -> Group {
        match self {
            Self::Run(run) => run.group,
            Self::Question(_) => Group::NeedsAttention,
        }
    }
}

impl Found {
    pub fn new(runs: Runs, fleet: Fleet) -> Self {
        Self {
            attention: runs.attention(),
            runs,
            fleet,
        }
    }

    pub fn run(&self, id: &str) -> Option<&Run> {
        self.runs.runs.iter().find(|run| run.id == id)
    }

    pub fn voyage(&self, id: &str) -> Option<&Voyage> {
        self.fleet.voyages.iter().find(|v| v.start.id == id)
    }

    /// The runs in the order of the model, with the other questions after the
    /// runs that need the operator.
    fn rows(&self) -> impl Iterator<Item = Row<'_>> {
        let runs = self.runs.runs.as_slice();
        let urgent = runs.iter().take_while(|run| run.needs_attention()).count();
        let (urgent, others) = runs.split_at(urgent);
        let questions = self.attention.iter().filter(|item| item.run.is_none());
        let urgent = urgent.iter().map(Row::Run);
        urgent
            .chain(questions.map(Row::Question))
            .chain(others.iter().map(Row::Run))
    }

    /// The rows that need the operator, the most urgent first.
    fn urgent(&self) -> impl Iterator<Item = Row<'_>> {
        let rows = self.rows();
        rows.filter(|row| row.group() == Group::NeedsAttention)
    }

    /// The number of rows that need the operator.
    pub fn needs(&self) -> usize {
        self.urgent().count()
    }

    /// What the work on `bead` needs, for the hint of `W`. An agent that shows
    /// a dialog has its own hint.
    pub fn need_text(&self, bead: &str) -> Option<&'static str> {
        let rows = self.urgent().filter(|row| row.has_bead(bead));
        let mut needs = rows.filter_map(|row| match row {
            Row::Run(run) => run.requests.first().map(|request| request.need),
            Row::Question(item) => Some(item.need),
        });
        let need = needs.find(|need| *need != Need::Dialog)?;
        Some(match need {
            Need::Decision => "needs an answer",
            Need::Approval => "needs approval",
            Need::Dialog | Need::Escalation | Need::Inspect => "needs attention",
        })
    }

    /// True when a run with its own steps for the publishing works on `bead`.
    pub fn owns_work(&self, bead: &str) -> bool {
        let mut runs = self.runs.runs.iter();
        runs.any(|run| {
            matches!(run.source, Source::Voyage | Source::Delegated)
                && run.outcome.is_none()
                && has_bead(run, bead)
        })
    }

    fn item(&self, id: &str) -> Option<&Attention> {
        self.attention.iter().find(|item| item.id == id)
    }

    /// What `run` asks from the operator. Two runs can wait for one record.
    fn items_of(&self, run: &Run) -> Vec<&Attention> {
        let is_asked = |item: &Attention| {
            let mut requests = run.requests.iter();
            item.decision.is_some() && requests.any(|r| r.decision == item.decision)
        };
        let items = self.attention.iter();
        items
            .filter(|item| item.run.as_deref() == Some(&run.id) || is_asked(item))
            .collect()
    }

    /// The delegated run that did not end. A project has at most one.
    pub fn open_team(&self) -> Option<&Run> {
        let mut runs = self.runs.runs.iter();
        runs.find(|run| run.source == Source::Delegated && run.outcome.is_none())
    }
}

/// A change of a delegated run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamChange {
    Pause,
    Resume,
    /// Ends the run. It stops no session.
    HandOff,
    /// Gives this bead to the operator.
    TakeBead(String),
    /// Ends the deliver run, because the operator refuses its proposal.
    Reject,
}

/// What a plan is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanWork {
    /// The approval of a queue entry, as the operator saw it.
    Entry {
        seen: Box<QueueEntry>,
        /// `None`: the default agent.
        agent: Option<String>,
        /// The stage that the operator chose. `None`: the work stays local.
        confirmed: Option<ConfirmedStage>,
    },
    /// The start of a queue entry that publishes.
    Publish,
    /// The beads that a plan run proposes.
    Proposal,
}

/// A plan that the operator reads before the yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Entry {
        seen: Box<QueueEntry>,
        agent: Option<String>,
        confirmed: Option<ConfirmedStage>,
        text: String,
    },
    Publish {
        entry: Box<QueueEntry>,
        preview: Box<Preview>,
        text: String,
    },
    Proposal {
        /// The proposal. An accept writes exactly this text.
        proposal: String,
        text: String,
    },
}

impl Plan {
    pub fn text(&self) -> &str {
        match self {
            Self::Entry { text, .. } | Self::Publish { text, .. } | Self::Proposal { text, .. } => {
                text
            }
        }
    }

    pub fn question(&self) -> String {
        match self {
            Self::Entry { seen, .. } => format!("Permit this plan for {}?", seen.bead),
            Self::Publish { entry, .. } => format!(
                "Permit this plan for {}? It starts the work and permits this publishing.",
                entry.bead
            ),
            Self::Proposal { .. } => {
                "Write these beads and dependencies? The accept starts no session.".to_owned()
            }
        }
    }
}

/// The work of a request on one run. The executor checks the run and its
/// attempt again.
#[derive(Debug, Clone, PartialEq)]
pub enum Work {
    Voyage(Control),
    Team(TeamChange),
    /// A stop, a resume or a removal of an agent session, for the attempt of
    /// the action.
    Agent {
        action: Action,
        /// The pane size after a resume.
        size: (u16, u16),
    },
    /// The yes of the operator to a plan.
    Permit {
        plan: Box<Plan>,
        /// The permission to publish, for [`Plan::Publish`].
        consent: Option<Box<Consent>>,
    },
}

/// A command of the operator on the run `id`.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Do {
        id: String,
        work: Box<Work>,
    },
    /// Makes a plan. It changes nothing. `seq` is the number of the answer.
    Plan {
        id: String,
        seq: u64,
        work: PlanWork,
    },
}

/// A message from the executor.
#[derive(Debug, Clone)]
pub enum Event {
    Found(Found),
    /// The end of a command: the message for the operator.
    Done {
        id: String,
        result: Result<String, String>,
        /// The feature that a success used.
        used: Option<Feature>,
    },
    Planned {
        seq: u64,
        result: Result<Box<Plan>, String>,
    },
}

/// Which runs the list shows. The model decides the group of a run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Group(Group),
}

impl Filter {
    pub const ATTENTION: Self = Self::Group(Group::NeedsAttention);
    pub const QUEUED: Self = Self::Group(Group::Queued);
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::ATTENTION,
        Self::Group(Group::Running),
        Self::QUEUED,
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

    /// An entry of the queue that needs the operator is in two lists: the
    /// operator orders the whole queue in one place.
    fn shows(self, row: Row<'_>) -> bool {
        let is_entry = row.run().is_some_and(|run| run.source == Source::Queue);
        match self {
            Self::All => true,
            Self::QUEUED if is_entry => true,
            Self::Group(group) => row.group() == group,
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
    /// The id of the selected row. It can be an id that is not in the list
    /// any more: the selection never goes to another run without a key.
    pub selected: Option<String>,
    /// The last place of the selected row in the list.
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
    /// A command on this run runs.
    pub busy: Option<String>,
}

/// What a key asks from the application.
#[derive(Debug)]
pub enum Effect {
    Close,
    Send(Work),
    Say(Level, String),
    /// Shows the output of this agent session.
    Session(String),
    /// Attaches the whole screen to this agent session.
    Attach(String),
    /// Stops, resumes or removes an agent session.
    Agent(Action),
    /// The decision record of a question.
    Record(BeadId),
    /// All decision records.
    History,
    /// The plan of an approval.
    Approve(Action),
    /// What is left of a delegated run, and its repairs for this bead.
    Report(Option<String>),
    Queue(Change),
    /// Moves the entry of this run one place down or up.
    Move {
        down: bool,
    },
    PauseQueue,
    /// The start window.
    Start,
    /// The start window with the queue.
    Add,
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

/// Why the run does not have an action, and what is possible instead.
fn refuse(other: &Unavailable) -> Option<Effect> {
    say(format!("Cannot {}.", refusal_text(other)))
}

/// True when `run` works on `bead`. A coordinated run works on its epic and
/// on each of its beads.
fn has_bead(run: &Run, bead: &str) -> bool {
    run.scope.epic.as_deref() == Some(bead) || run.scope.beads.iter().any(|b| b.id == bead)
}

const BUSY: &str = "The last command still runs. Press the key again.";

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

    /// The runs of the project with this filter, at the run `id` if the list
    /// has it.
    pub fn of_filter(bead: Option<String>, filter: Filter, id: Option<String>) -> Self {
        Self {
            selected: id,
            is_placed: true,
            filter,
            ..Self::new(bead)
        }
    }

    /// The rows of the present scope, without the filter.
    fn scoped<'a>(&self, found: &'a Found) -> impl Iterator<Item = Row<'a>> {
        let bead = self.bead.clone().filter(|_| self.only_bead);
        let rows = found.rows();
        rows.filter(move |row| bead.as_ref().is_none_or(|bead| row.has_bead(bead)))
    }

    /// The rows of the list, in the order of the model. The queue has the order
    /// of its positions.
    pub fn rows<'a>(&self, found: &'a Found) -> Vec<Row<'a>> {
        let filter = self.filter;
        let rows = self.scoped(found).filter(|row| filter.shows(*row));
        let mut rows: Vec<Row<'a>> = rows.collect();
        if filter == Filter::QUEUED {
            let position = |run: &Run| run.queue.as_ref().map(|queue| queue.position);
            rows.sort_by_key(|row| row.run().and_then(position));
        }
        rows
    }

    /// The place of the selected row in the list.
    pub fn index(&self, rows: &[Row<'_>]) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        rows.iter().position(|row| row.id() == selected)
    }

    /// The row that the keys act on. In the list, this is only a row that the
    /// operator sees.
    pub fn row<'a>(&self, found: &'a Found) -> Option<Row<'a>> {
        if self.detail {
            return found.run(self.selected.as_deref()?).map(Row::Run);
        }
        let rows = self.rows(found);
        self.index(&rows).map(|at| rows[at])
    }

    /// The run of [`Window::row`].
    pub fn target<'a>(&self, found: &'a Found) -> Option<&'a Run> {
        self.row(found)?.run()
    }

    fn select(&mut self, rows: &[Row<'_>], at: usize) {
        self.selected = rows.get(at).map(|row| row.id().to_owned());
        self.at = at;
    }

    /// The operator changed the filter or the scope.
    fn reselect(&mut self, found: Option<&Found>) {
        let Some(found) = found else { return };
        let rows = self.rows(found);
        let at = self.index(&rows).unwrap_or_default();
        self.select(&rows, at);
    }

    /// The list of the project with this filter.
    fn show(&mut self, filter: Filter, found: Option<&Found>) {
        (self.detail, self.only_bead, self.filter) = (false, false, filter);
        self.reselect(found);
    }

    /// The active input, for a paste.
    pub fn input(&mut self) -> Option<&mut Input> {
        match &mut self.dialog {
            Some(Dialog::Input(_, _, input)) => Some(input),
            _ => None,
        }
    }

    /// The hints of the keys that do something now. The last one stays on a
    /// narrow screen.
    pub fn hints(&self, found: Option<&Found>, paused: bool) -> Vec<(&'static str, &'static str)> {
        if let Some(dialog) = &self.dialog {
            return dialog.hints().to_vec();
        }
        let mut hints = Vec::new();
        match found.and_then(|found| Some((found, self.row(found)?))) {
            Some((found, Row::Run(run))) => {
                hints.extend((!self.detail).then_some(("⏎", "details")));
                hints.extend(action_keys(run, found));
                if run.agents.iter().any(|agent| agent.is_present) {
                    hints.push(("s", "agent"));
                }
                hints.push(("b", "bead"));
            }
            Some((_, Row::Question(_))) => hints.extend([("a", "answer"), ("b", "bead")]),
            None => {}
        }
        if self.detail {
            hints.extend([("y", "copy the result"), ("j k", "scroll"), ("esc", "list")]);
            return hints;
        }
        hints.push(("←→", "filter"));
        hints.extend(self.bead.is_some().then_some(("tab", "bead or project")));
        if self.filter == Filter::QUEUED {
            let pause = match paused {
                true => "continue the queue",
                false => "pause the queue",
            };
            hints.extend([("P", pause), ("+", "add")]);
        }
        hints.extend([("t", "start"), ("i", "all questions"), ("esc", "close")]);
        hints
    }

    /// The runs changed. A question about an old state closes. Returns the
    /// message for the operator.
    pub fn sync(&mut self, found: &Found) -> Option<String> {
        if !self.is_placed {
            self.is_placed = true;
            let bead = self.bead.as_deref();
            let mut rows = found.rows();
            self.only_bead = bead.is_some_and(|bead| rows.any(|row| row.has_bead(bead)));
        }
        let rows = self.rows(found);
        match self.index(&rows) {
            Some(at) => self.at = at,
            None if self.selected.is_none() => self.select(&rows, 0),
            None => {}
        }
        let run = self.selected.as_deref().and_then(|id| found.run(id));
        let is_present = match (&self.dialog, run) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(dialog), Some(run)) => dialog.is_valid(run, found),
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
            let found = found?;
            let run = found.run(self.selected.as_deref()?)?;
            return self.on_dialog_key(dialog, key, run, found);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let code = match key.code {
            KeyCode::Char('d') if ctrl => KeyCode::PageDown,
            KeyCode::Char('u') if ctrl => KeyCode::PageUp,
            _ if ctrl || key.modifiers.contains(KeyModifiers::ALT) => return None,
            KeyCode::Down if shift => KeyCode::Char('J'),
            KeyCode::Up if shift => KeyCode::Char('K'),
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
                return None;
            }
            KeyCode::Esc | KeyCode::Char('q' | 'W') => return Some(Effect::Close),
            KeyCode::Tab if !self.detail && self.bead.is_none() => {
                return say("The tree has no selected bead.");
            }
            KeyCode::Char('Q') if self.filter == Filter::QUEUED && !self.detail => {
                return Some(Effect::Close);
            }
            KeyCode::Char('Q') => {
                self.show(Filter::QUEUED, found);
                return None;
            }
            KeyCode::Char('P') if self.filter == Filter::QUEUED => return Some(Effect::PauseQueue),
            KeyCode::Char('P') => return say("P pauses the whole queue. Press Q first."),
            KeyCode::Char('+') => return Some(Effect::Add),
            KeyCode::Char('t') => return Some(Effect::Start),
            _ => {}
        }
        match found.and_then(|found| Some((found, self.row(found)?))) {
            Some((found, Row::Run(run))) => self.on_run_key(code, run, found),
            Some((_, Row::Question(item))) => on_question_key(code, item),
            // No other run gets the key of a run that is gone.
            None if code == KeyCode::Char('i') => Some(Effect::History),
            None => None,
        }
    }

    fn on_scroll_key(&mut self, code: KeyCode, max: usize, page: usize) -> bool {
        let Some(scroll) = scroll_key(code, self.scroll, page, max) else {
            return false;
        };
        self.scroll = scroll;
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

    fn on_run_key(&mut self, code: KeyCode, run: &Run, found: &Found) -> Option<Effect> {
        let voyage = found.voyage(&run.id);
        let kind = match code {
            KeyCode::Enter if !self.detail => {
                (self.detail, self.scroll) = (true, 0);
                return None;
            }
            KeyCode::Char('a') => return self.on_next_key(run, found),
            KeyCode::Char('s') => return self.show_agent(run),
            KeyCode::Char('e') => return edit(run, voyage),
            KeyCode::Char('i') => {
                let asked = run.requests.iter().find_map(|r| r.decision.clone());
                let asked = asked.or_else(|| voyage.and_then(|v| v.status().decision));
                let record = asked.map(|record| Effect::Record(BeadId::new(record)));
                return Some(record.unwrap_or(Effect::History));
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
            KeyCode::Char('J' | 'K') if run.source != Source::Queue => {
                return say("This run is not in the queue, so it has no place to change.");
            }
            KeyCode::Char('J') => return Some(Effect::Move { down: true }),
            KeyCode::Char('K') => return Some(Effect::Move { down: false }),
            // The report also tells about a run that needs no repair.
            KeyCode::Char('c') if run.source == Source::Delegated => {
                let bead = self.bead.clone().filter(|bead| has_bead(run, bead));
                return Some(Effect::Report(bead));
            }
            KeyCode::Char('p') => ActionKind::Pause,
            KeyCode::Char('r') => ActionKind::Resume,
            KeyCode::Char('R') => ActionKind::Retry,
            KeyCode::Char('c') => ActionKind::Recover,
            KeyCode::Char('T') => ActionKind::TakeOver,
            KeyCode::Char('x') if run.source == Source::Queue => ActionKind::Remove,
            KeyCode::Char('x') => return self.stop(run),
            KeyCode::Char('D') => ActionKind::Remove,
            KeyCode::Char('f') => ActionKind::Attach,
            _ => return None,
        };
        match run.action(kind) {
            Ok(action) if kind == ActionKind::Attach => action.session.clone().map(Effect::Attach),
            Ok(action) => self.begin(action.clone(), run),
            Err(other) => {
                let is_asked = kind == ActionKind::Resume && run.action(ActionKind::Answer).is_ok();
                let text = format!("Cannot {}.", refusal_text(&other));
                match is_asked {
                    true => say(format!("{text} Press a to answer it.")),
                    false => say(text),
                }
            }
        }
    }

    /// `a`: the next action for what the run asks.
    fn on_next_key(&mut self, run: &Run, found: &Found) -> Option<Effect> {
        match found.items_of(run)[..] {
            [] => match direct(run) {
                Some(action) => self.begin(action.clone(), run),
                None => say("This run asks for nothing."),
            },
            [item] => self.take_up(item, run),
            ref items => {
                let rows = items.iter().map(|item| MenuRow {
                    label: text::request_text(item),
                    note: None,
                    pick: Pick::Item(item.id.clone()),
                });
                self.dialog = Some(Dialog::Menu(Menu {
                    title: " Needs attention ",
                    notes: Vec::new(),
                    rows: rows.collect(),
                    at: 0,
                }));
                None
            }
        }
    }

    /// The answer to one request. A dialog, a question and an approval have one
    /// direct answer. For the others, the operator selects the action.
    fn take_up(&mut self, item: &Attention, run: &Run) -> Option<Effect> {
        let first = item.actions.first();
        let is_direct = |action: &&Action| match item.need {
            Need::Dialog => action.kind == ActionKind::Attach,
            _ => matches!(action.kind, ActionKind::Answer | ActionKind::Approve),
        };
        if let Some(action) = first.filter(is_direct) {
            return self.begin(action.clone(), run);
        }
        let others = item.unavailable.iter();
        let others = others.map(|other| format!("Not possible: {}", refusal_text(other)));
        let rows = item.actions.iter().map(|action| MenuRow {
            label: action.kind.label().to_owned(),
            note: Some(action.effect.to_owned()),
            pick: Pick::Act(action.clone(), item.bead.clone()),
        });
        self.dialog = Some(Dialog::Menu(Menu {
            title: " Next action ",
            notes: std::iter::once(text::request_text(item))
                .chain(others)
                .collect(),
            rows: rows.collect(),
            at: 0,
        }));
        None
    }

    /// `x`: each live agent has its own stop.
    fn stop(&mut self, run: &Run) -> Option<Effect> {
        let stops = run.actions.iter().filter(|a| a.kind == ActionKind::Stop);
        let stops: Vec<&Action> = stops.collect();
        match stops[..] {
            [] => match run.action(ActionKind::Stop) {
                Ok(_) => None,
                Err(other) => refuse(&other),
            },
            [action] => self.begin(action.clone(), run),
            ref all => {
                let rows = all.iter().map(|action| MenuRow {
                    label: action.session.clone().unwrap_or_default(),
                    note: None,
                    pick: Pick::Act((*action).clone(), None),
                });
                self.dialog = Some(Dialog::Menu(Menu {
                    title: " Stop one agent ",
                    notes: vec![all[0].effect.to_owned()],
                    rows: rows.collect(),
                    at: 0,
                }));
                None
            }
        }
    }

    /// `s`: a name without its session can be the name of a later agent, so it
    /// does not count.
    fn show_agent(&mut self, run: &Run) -> Option<Effect> {
        let present = run.agents.iter().filter(|agent| agent.is_present);
        let mut names: Vec<&str> = present.map(|agent| agent.session.as_str()).collect();
        // The agent of the present step is first.
        let attach = run.action(ActionKind::Attach).ok();
        let first = attach.and_then(|action| action.session.as_deref());
        names.sort_by_key(|name| Some(*name) != first);
        names.dedup();
        match names[..] {
            [] => say("This run has no agent session now."),
            [name] => Some(Effect::Session(name.to_owned())),
            ref names => {
                let rows = names.iter().map(|name| MenuRow {
                    label: (*name).to_owned(),
                    note: None,
                    pick: Pick::Show((*name).to_owned()),
                });
                self.dialog = Some(Dialog::Menu(Menu {
                    title: " Show one agent ",
                    notes: Vec::new(),
                    rows: rows.collect(),
                    at: 0,
                }));
                None
            }
        }
    }
}

/// The keys on a question that no run asked.
fn on_question_key(code: KeyCode, item: &Attention) -> Option<Effect> {
    let record = item.decision.as_ref();
    match code {
        KeyCode::Enter | KeyCode::Char('a' | 'i') => {
            record.map(|record| Effect::Record(BeadId::new(record.clone())))
        }
        KeyCode::Char('b') => match item.bead.as_ref().or(record) {
            Some(bead) => Some(Effect::Bead(BeadId::new(bead.clone()))),
            None => say("This question has no bead."),
        },
        KeyCode::Char('p' | 'r' | 'R' | 'T' | 'x' | 'D' | 'c' | 's' | 'f' | 'e' | 'J' | 'K') => {
            say("No run of the list asked this question. Press a to answer it.")
        }
        _ => None,
    }
}

/// `e`: the model of the voyage tells if its remaining steps can change.
fn edit(run: &Run, voyage: Option<&Voyage>) -> Option<Effect> {
    match voyage {
        Some(voyage) => match voyage.plan_problem() {
            None => Some(Effect::Edit),
            Some(problem) => say(format!("The steps cannot change: {problem}.")),
        },
        None if run.source == Source::Voyage => say("bdm cannot read the steps of this run now."),
        None => say("The steps of this run are fixed."),
    }
}

/// The question or the approval of a run that does not wait for the operator:
/// for example, the publishing of a queue entry or a deferred question.
fn direct(run: &Run) -> Option<&Action> {
    let kinds = [ActionKind::Answer, ActionKind::Approve];
    kinds.into_iter().find_map(|kind| run.action(kind).ok())
}

/// The keys of the actions that `run` has now, with their labels. The model
/// gives the actions.
pub fn action_keys(run: &Run, found: &Found) -> Vec<(&'static str, &'static str)> {
    let mut keys = Vec::new();
    let next = match found.items_of(run)[..] {
        [] => direct(run).map(|action| action.kind.label()),
        [item] => Some(match item.need {
            Need::Dialog => "open the dialog",
            Need::Decision => "answer",
            Need::Approval => "approve",
            Need::Escalation | Need::Inspect => "next action",
        }),
        _ => Some("requests"),
    };
    keys.extend(next.map(|label| ("a", label)));
    for action in &run.actions {
        let key = match action.kind {
            ActionKind::Answer | ActionKind::Approve | ActionKind::Inspect => continue,
            ActionKind::Attach => "f",
            ActionKind::Pause => "p",
            ActionKind::Resume => "r",
            ActionKind::Retry => "R",
            ActionKind::Recover => "c",
            ActionKind::TakeOver => "T",
            ActionKind::Stop => "x",
            ActionKind::Remove if run.source == Source::Queue => "x",
            ActionKind::Remove => "D",
        };
        if !keys.iter().any(|(other, _)| *other == key) {
            keys.push((key, action.kind.label()));
        }
    }
    if run.source == Source::Delegated && run.action(ActionKind::Recover).is_err() {
        keys.push(("c", "report"));
    }
    let voyage = found.voyage(&run.id);
    if voyage.is_some_and(|voyage| voyage.plan_problem().is_none()) {
        keys.push(("e", "edit steps"));
    }
    if run.source == Source::Queue {
        keys.push(("J K", "order"));
    }
    keys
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

#[cfg(test)]
mod tests;
