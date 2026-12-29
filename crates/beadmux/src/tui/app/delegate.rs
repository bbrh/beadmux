//! The Delegate window (`O`, ARCHITECTURE 8.21): starts a delegated run on
//! the selected epic, on the selected bead or on the picked beads, and
//! shows the run of the project. The window is the only way from the TUI
//! into a delegated run: the manual keys do not change.
//!
//! The window opens with the plan mode, the default goal, the default
//! agent and the limits of the settings. A limit can only go down.

use beadmux_beads::{Bead, BeadStatus};
use beadmux_core::delegate::{
    RunAgent, RunMode, RunScope, RunState, RunStatus, default_goal, report, scope_beads,
};
use crossterm::event::{KeyCode, KeyEvent};
use tui_input::Input;

use super::{App, Cmd, Level, Overlay};
use crate::delegate::StartRequest;
use crate::tui::textarea;

/// The issue type of an epic.
const EPIC_TYPE: &str = "epic";
/// The lines of one `PageUp` or `PageDown` in the report of a run.
const PAGE_LINES: isize = 10;
/// The message of `O` when the settings turn the delegated runs off.
pub const DELEGATE_OFF: &str =
    "Delegated runs are off for this project (delegate.enabled = false).";
/// The message of `O` without a run and without a bead.
pub const NO_SCOPE: &str =
    "This project has no delegated run. Select an epic or a bead, or pick beads, then press O.";

/// A command of the Delegate window. Each command other than `Open` and
/// `Start` applies to the run of the project that is not ended.
#[derive(Debug, Clone, PartialEq)]
pub enum DelegateCmd {
    /// Reads the run of the project and the `bd` actor of the operator.
    Open,
    /// Checks the request and starts the run: the coordinator gets the
    /// pane size `size`.
    Start {
        request: Box<StartRequest>,
        size: (u16, u16),
    },
    /// Pauses the run.
    Pause,
    /// Continues the paused run.
    Resume,
    /// Ends the run. It stops no session.
    Handoff,
    /// Gives this bead of the run to the operator.
    Takeover(String),
    /// Reads the proposal of the plan run and what an accept writes.
    Preview,
    /// Writes the beads of the proposal with this text.
    Apply(String),
}

/// The result of a [`DelegateCmd`].
#[derive(Debug, Clone)]
pub enum DelegateMsg {
    /// The answer to `Open`. `run` is the run that is not ended, else the
    /// newest run. `claimant` is the `bd` actor of the operator.
    Opened {
        run: Option<Box<RunStatus>>,
        claimant: String,
    },
    /// A command did its work. `text` is the message. `run` is the run
    /// after the command.
    Done {
        text: String,
        run: Option<Box<RunStatus>>,
    },
    /// The answer to `Preview`: the proposal text, and what an accept of
    /// this text writes.
    Preview { text: String, summary: String },
    /// A command failed.
    Failed(String),
}

/// A field of the start form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegateField {
    /// Plan or Implement.
    Mode,
    /// The goal of the operator.
    Goal,
    /// The agent of the coordinator.
    Coordinator,
    /// The agent of the workers.
    Workers,
    /// The limit of workers at the same time.
    MaxWorkers,
    /// The limit of attempts for each bead.
    MaxAttempts,
}

impl DelegateField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mode => "Mode",
            Self::Goal => "Goal",
            Self::Coordinator => "Coordinator",
            Self::Workers => "Workers",
            Self::MaxWorkers => "Max workers",
            Self::MaxAttempts => "Max attempts",
        }
    }
}

/// An agent that the form can select.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormAgent {
    /// The id of the agent definition.
    pub id: String,
    /// The display name.
    pub name: String,
}

/// The start form of the Delegate window.
#[derive(Debug, Clone)]
pub struct DelegateForm {
    pub mode: RunMode,
    /// The scope: the selected epic or bead, or the picked beads.
    pub scope: RunScope,
    /// The beads that an implement run can work on: all of them, and those
    /// that are not closed.
    pub counts: (usize, usize),
    pub field: DelegateField,
    /// The goal. Empty: the default goal of the mode.
    pub goal: Input,
    pub agents: Vec<FormAgent>,
    /// The index of the agent of the coordinator in `agents`.
    pub coordinator: usize,
    /// The index of the agent of the workers in `agents`.
    pub worker: usize,
    /// The index of the agent of the setting `agent.default`.
    default_agent: usize,
    pub max_workers: u8,
    pub max_attempts: u8,
    /// The settings `delegate.max_workers` and `delegate.max_attempts`: the
    /// largest values of the two limits.
    pub limits: (u8, u8),
}

impl DelegateForm {
    /// The fields that the form shows, in their order. A plan run has no
    /// worker.
    pub fn fields(&self) -> Vec<DelegateField> {
        let mut fields = vec![
            DelegateField::Mode,
            DelegateField::Goal,
            DelegateField::Coordinator,
        ];
        if self.mode == RunMode::Implement {
            fields.extend([
                DelegateField::Workers,
                DelegateField::MaxWorkers,
                DelegateField::MaxAttempts,
            ]);
        }
        fields
    }

    /// The goal that the run gets when the goal field is empty.
    pub fn default_goal(&self) -> String {
        default_goal(self.mode, &self.scope)
    }

    /// Selects the next or the previous field. The order wraps around.
    fn step(&mut self, forward: bool) {
        let fields = self.fields();
        let count = fields.len();
        let index = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        let next = if forward {
            (index + 1) % count
        } else {
            (index + count - 1) % count
        };
        self.field = fields[next];
    }

    /// Selects the next or the previous value of the active field. The
    /// order wraps around.
    fn change(&mut self, forward: bool) {
        let cycle = |index: usize, count: usize| {
            if count == 0 {
                0
            } else if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            }
        };
        // A limit has the values 1 to the limit of the settings.
        let limit = |value: u8, max: u8| {
            let index = cycle(usize::from(value.saturating_sub(1)), usize::from(max));
            u8::try_from(index + 1).unwrap_or(max)
        };
        match self.field {
            DelegateField::Mode => {
                self.mode = match self.mode {
                    RunMode::Plan => RunMode::Implement,
                    RunMode::Implement | RunMode::Deliver => RunMode::Plan,
                };
            }
            DelegateField::Coordinator => {
                self.coordinator = cycle(self.coordinator, self.agents.len());
            }
            DelegateField::Workers => self.worker = cycle(self.worker, self.agents.len()),
            DelegateField::MaxWorkers => self.max_workers = limit(self.max_workers, self.limits.0),
            DelegateField::MaxAttempts => {
                self.max_attempts = limit(self.max_attempts, self.limits.1);
            }
            DelegateField::Goal => {}
        }
    }

    /// The agent choice for the index `index`. The default agent gives no
    /// id: the run uses the setting `agent.default`.
    fn agent(&self, index: usize) -> RunAgent {
        let agent = self
            .agents
            .get(index)
            .filter(|_| index != self.default_agent);
        RunAgent {
            agent: agent.map(|agent| agent.id.clone()),
            ..RunAgent::default()
        }
    }

    /// The start request of the form. A value that is the default gives
    /// `None`. A plan run gets no worker value.
    pub fn request(&self) -> StartRequest {
        let goal = self.goal.value().trim();
        let implement = self.mode == RunMode::Implement;
        let lower = |value: u8, max: u8| (implement && value != max).then_some(value);
        StartRequest {
            goal: (!goal.is_empty()).then(|| goal.to_owned()),
            epic: self.scope.epic.clone(),
            beads: self.scope.beads.clone(),
            max_workers: lower(self.max_workers, self.limits.0),
            max_attempts: lower(self.max_attempts, self.limits.1),
            coordinator: self.agent(self.coordinator),
            worker: if implement {
                self.agent(self.worker)
            } else {
                RunAgent::default()
            },
            ..StartRequest::new(self.mode)
        }
    }
}

/// A question of the run view. `y` gives its command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// End the run.
    Handoff,
    /// Take this bead over.
    Takeover(String),
    /// Write the beads of the proposal with the text `text`. `summary` is
    /// what the accept writes, one line for each element.
    Accept { text: String, summary: Vec<String> },
}

/// The run view of the Delegate window.
#[derive(Debug, Clone)]
pub struct RunView {
    pub status: RunStatus,
    /// The lines of the report of the run.
    pub lines: Vec<String>,
    /// The first visible line.
    pub scroll: usize,
    /// The question that waits for `y` or `n`.
    pub ask: Option<Ask>,
    /// A command of the window runs.
    pub busy: bool,
}

impl RunView {
    fn new(status: RunStatus) -> Self {
        Self {
            lines: clean_lines(&report(&status)),
            status,
            scroll: 0,
            ask: None,
            busy: false,
        }
    }

    /// The lines that the window shows: what the accept writes while the
    /// accept question is open, else the report.
    pub fn shown(&self) -> &[String] {
        match &self.ask {
            Some(Ask::Accept { summary, .. }) => summary,
            _ => &self.lines,
        }
    }

    /// True when the run is not ended.
    pub fn is_open(&self) -> bool {
        self.status.run.is_open()
    }

    /// True when the run has the bead `bead` in its scope or in its record.
    fn has_bead(&self, bead: &str) -> bool {
        let status = &self.status;
        status.workers.iter().any(|worker| worker.bead == bead)
            || status.selection.starts.iter().any(|s| s.bead == bead)
            || status.selection.held.iter().any(|held| held.bead == bead)
    }

    fn scroll_by(&mut self, delta: isize) {
        let last = self.shown().len().saturating_sub(1);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
    }
}

/// What the Delegate window shows.
#[derive(Debug, Clone)]
pub enum DelegateView {
    /// The executor reads the runs.
    Loading,
    /// The start form.
    Form,
    /// The start of the run is in progress.
    Starting,
    /// A run.
    Run(Box<RunView>),
}

/// The state of the Delegate window.
#[derive(Debug, Clone)]
pub struct DelegateWindow {
    /// The start form for the selected scope. `None`: no bead is selected
    /// and no bead is picked.
    pub form: Option<DelegateForm>,
    /// The bead of the selected row: the bead of a takeover.
    pub bead: Option<String>,
    pub view: DelegateView,
    /// The `bd` actor of the operator: the claimant of a new run.
    pub claimant: String,
}

impl DelegateWindow {
    /// The bead that `m` takes over: the bead of the selected row, when the
    /// open implement run has it.
    pub fn takeover_bead(&self) -> Option<&str> {
        let DelegateView::Run(view) = &self.view else {
            return None;
        };
        let bead = self.bead.as_deref()?;
        let implement = view.status.run.mode == RunMode::Implement;
        (view.is_open() && implement && view.has_bead(bead)).then_some(bead)
    }

    /// True while the goal field takes the keys.
    pub fn types_goal(&self) -> bool {
        matches!(self.view, DelegateView::Form)
            && self
                .form
                .as_ref()
                .is_some_and(|form| form.field == DelegateField::Goal)
    }

    /// The key hints of the status bar.
    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let view = match &self.view {
            DelegateView::Loading | DelegateView::Starting => return vec![("esc", "close")],
            DelegateView::Form if self.types_goal() => {
                return vec![
                    ("tab ↑↓", "field"),
                    ("⏎", "start the run"),
                    ("esc", "cancel"),
                ];
            }
            DelegateView::Form => {
                return vec![
                    ("←→", "change"),
                    ("tab ↑↓", "field"),
                    ("⏎", "start the run"),
                    ("esc", "cancel"),
                ];
            }
            DelegateView::Run(view) => view,
        };
        match &view.ask {
            Some(Ask::Handoff) => return vec![("y", "end the run"), ("n", "cancel")],
            Some(Ask::Takeover(_)) => return vec![("y", "take the bead over"), ("n", "cancel")],
            Some(Ask::Accept { .. }) => {
                return vec![("y", "write the beads"), ("j k", "scroll"), ("n", "cancel")];
            }
            None => {}
        }
        let mut hints = vec![("j k", "scroll"), ("r", "reload")];
        if view.is_open() {
            let run = &view.status.run;
            hints.push(match run.state {
                RunState::Paused => ("p", "continue the run"),
                RunState::Active | RunState::HandedOff => ("p", "pause"),
            });
            if run.mode == RunMode::Plan {
                hints.push(("a", "accept the proposal"));
            }
            if self.takeover_bead().is_some() {
                hints.push(("m", "take the bead over"));
            }
            hints.push(("H", "end the run"));
        } else if self.form.is_some() {
            hints.push(("n", "new run"));
        }
        hints.push(("esc", "close"));
        hints
    }
}

/// The lines of `text` without control characters: a text of a run has
/// parts from `bd` and from an agent.
fn clean_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            line.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect()
        })
        .collect()
}

impl App {
    /// `O`: opens the Delegate window. The executor then reads the run of
    /// the project. With the setting `delegate.enabled = false`, the key
    /// shows a message and opens nothing.
    pub(super) fn open_delegate(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.project.delegate.enabled {
            self.flash(Level::Info, DELEGATE_OFF);
            return;
        }
        if !self.require_tmux() {
            return;
        }
        let window = DelegateWindow {
            form: self.delegate_form(),
            bead: self.selected_bead().map(|bead| bead.id.as_str().to_owned()),
            view: DelegateView::Loading,
            claimant: String::new(),
        };
        self.overlay = Some(Overlay::Delegate(Box::new(window)));
        cmds.push(Cmd::Delegate(DelegateCmd::Open));
    }

    /// The scope of a new run: the picked beads, else the selected bead.
    /// The first epic is the epic of the run. `None` without a bead.
    fn delegate_scope(&self) -> Option<RunScope> {
        let picked = self.picked_beads();
        let chosen: Vec<&Bead> = if picked.is_empty() {
            self.selected_bead().into_iter().collect()
        } else {
            picked
        };
        if chosen.is_empty() {
            return None;
        }
        let epic = chosen.iter().find(|bead| bead.issue_type == EPIC_TYPE);
        let epic = epic.map(|bead| bead.id.as_str().to_owned());
        let beads = chosen
            .iter()
            .map(|bead| bead.id.as_str())
            .filter(|id| Some(*id) != epic.as_deref())
            .map(str::to_owned)
            .collect();
        Some(RunScope { epic, beads })
    }

    /// The start form with the default values, for the scope of the
    /// selection.
    fn delegate_form(&self) -> Option<DelegateForm> {
        let scope = self.delegate_scope()?;
        let all: Vec<Bead> = self
            .tree
            .as_ref()
            .map(|tree| tree.beads().cloned().collect())
            .unwrap_or_default();
        let in_scope = scope_beads(&scope, &all);
        let open = in_scope
            .iter()
            .filter(|bead| bead.status != BeadStatus::Closed);
        let counts = (in_scope.len(), open.count());
        let agents: Vec<FormAgent> = self
            .agents
            .iter()
            .map(|agent| FormAgent {
                id: agent.id.clone(),
                name: agent.name.clone(),
            })
            .collect();
        let default_agent = agents
            .iter()
            .position(|agent| agent.id == self.default_agent)
            .unwrap_or(0);
        let settings = &self.project.delegate;
        Some(DelegateForm {
            mode: RunMode::Plan,
            scope,
            counts,
            field: DelegateField::Mode,
            goal: Input::default(),
            agents,
            coordinator: default_agent,
            worker: default_agent,
            default_agent,
            max_workers: settings.max_workers,
            max_attempts: settings.max_attempts,
            limits: (settings.max_workers, settings.max_attempts),
        })
    }

    /// The result of a command of the Delegate window. A message shows
    /// also when the window is closed.
    pub(super) fn on_delegate_msg(&mut self, msg: DelegateMsg) {
        match msg {
            DelegateMsg::Opened { run, claimant } => {
                let Some(Overlay::Delegate(window)) = &mut self.overlay else {
                    return;
                };
                window.claimant = claimant;
                // An ended run does not hide the form of a new run. A
                // reload of the run view shows the run again.
                let reload = matches!(window.view, DelegateView::Run(_));
                let shown = run.filter(|run| reload || run.run.is_open() || window.form.is_none());
                match shown {
                    Some(run) => window.view = DelegateView::Run(Box::new(RunView::new(*run))),
                    None if window.form.is_some() => window.view = DelegateView::Form,
                    None => {
                        self.overlay = None;
                        self.flash(Level::Info, NO_SCOPE);
                    }
                }
            }
            DelegateMsg::Done { text, run } => {
                self.flash(Level::Info, text);
                let Some(Overlay::Delegate(window)) = &mut self.overlay else {
                    return;
                };
                match (run, &mut window.view) {
                    (Some(run), _) => {
                        window.view = DelegateView::Run(Box::new(RunView::new(*run)));
                    }
                    (None, DelegateView::Run(view)) => view.busy = false,
                    (None, _) => {}
                }
            }
            DelegateMsg::Preview { text, summary } => {
                if let Some(Overlay::Delegate(window)) = &mut self.overlay
                    && let DelegateView::Run(view) = &mut window.view
                {
                    view.busy = false;
                    view.scroll = 0;
                    view.ask = Some(Ask::Accept {
                        text,
                        summary: clean_lines(&summary),
                    });
                }
            }
            DelegateMsg::Failed(text) => {
                self.flash(Level::Error, text);
                let Some(Overlay::Delegate(window)) = &mut self.overlay else {
                    return;
                };
                match &mut window.view {
                    DelegateView::Loading => self.overlay = None,
                    DelegateView::Starting => window.view = DelegateView::Form,
                    DelegateView::Run(view) => view.busy = false,
                    DelegateView::Form => {}
                }
            }
        }
    }

    /// The keys of the Delegate window.
    ///
    /// In the form, `Tab`, `↑` and `↓` select a field, `←` `→` change the
    /// value, `⏎` starts the run and `esc` closes the window. In the goal
    /// field, the other keys go into the text. In the other fields, `h`
    /// `l` `j` `k` and space change the value too, and `q` closes the
    /// window.
    ///
    /// In the run view, `j` `k` scroll, `r` reads the run again, `p` pauses
    /// or continues the run, `a` reads the proposal for an accept, `m`
    /// takes the bead of the selected row over, and `H` ends the run. `a`,
    /// `m` and `H` ask first.
    pub(super) fn on_delegate_key(
        &mut self,
        mut window: Box<DelegateWindow>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let takeover = window.takeover_bead().map(str::to_owned);
        let has_form = window.form.is_some();
        match &mut window.view {
            DelegateView::Loading | DelegateView::Starting => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                    return None;
                }
            }
            DelegateView::Form => {
                let form = window.form.as_mut()?;
                match key.code {
                    KeyCode::Esc => return None,
                    KeyCode::Enter => {
                        cmds.push(Cmd::Delegate(DelegateCmd::Start {
                            request: Box::new(form.request()),
                            size: self.pane_size(),
                        }));
                        window.view = DelegateView::Starting;
                    }
                    KeyCode::Tab | KeyCode::Down => form.step(true),
                    KeyCode::BackTab | KeyCode::Up => form.step(false),
                    _ if form.field == DelegateField::Goal => {
                        textarea::edit(&mut form.goal, key);
                    }
                    KeyCode::Char('q') => return None,
                    KeyCode::Right | KeyCode::Char('l' | 'j' | ' ') => form.change(true),
                    KeyCode::Left | KeyCode::Char('h' | 'k') => form.change(false),
                    _ => {}
                }
                // The mode decides the fields.
                if !form.fields().contains(&form.field) {
                    form.field = DelegateField::Mode;
                }
            }
            DelegateView::Run(view) => {
                if let Some(cmd) = run_key(view, key.code, takeover) {
                    match cmd {
                        RunKey::Close => return None,
                        RunKey::NewRun if has_form => window.view = DelegateView::Form,
                        RunKey::NewRun => {}
                        RunKey::Cmd(cmd) => {
                            view.busy = true;
                            cmds.push(Cmd::Delegate(cmd));
                        }
                    }
                }
            }
        }
        Some(Overlay::Delegate(window))
    }
}

/// What a key of the run view does, when it does more than a change of
/// the view.
enum RunKey {
    Close,
    /// Shows the start form in place of an ended run.
    NewRun,
    Cmd(DelegateCmd),
}

/// The keys of the run view. `takeover` is the bead that `m` takes over.
fn run_key(view: &mut RunView, code: KeyCode, takeover: Option<String>) -> Option<RunKey> {
    if let Some(ask) = view.ask.take() {
        return match code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => Some(RunKey::Cmd(match ask {
                Ask::Handoff => DelegateCmd::Handoff,
                Ask::Takeover(bead) => DelegateCmd::Takeover(bead),
                Ask::Accept { text, .. } => DelegateCmd::Apply(text),
            })),
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {
                view.scroll = 0;
                None
            }
            _ => {
                view.ask = Some(ask);
                scroll_key(view, code);
                None
            }
        };
    }
    let open = view.is_open() && !view.busy;
    let run = &view.status.run;
    match code {
        KeyCode::Esc | KeyCode::Char('q') => return Some(RunKey::Close),
        KeyCode::Char('r') if !view.busy => return Some(RunKey::Cmd(DelegateCmd::Open)),
        KeyCode::Char('n') if !view.is_open() => return Some(RunKey::NewRun),
        KeyCode::Char('p') if open => {
            return Some(RunKey::Cmd(match run.state {
                RunState::Paused => DelegateCmd::Resume,
                RunState::Active | RunState::HandedOff => DelegateCmd::Pause,
            }));
        }
        KeyCode::Char('a') if open && run.mode == RunMode::Plan => {
            return Some(RunKey::Cmd(DelegateCmd::Preview));
        }
        KeyCode::Char('H') if open => view.ask = Some(Ask::Handoff),
        KeyCode::Char('m') if open => view.ask = takeover.map(Ask::Takeover),
        _ => scroll_key(view, code),
    }
    None
}

/// The scroll keys of the run view.
fn scroll_key(view: &mut RunView, code: KeyCode) {
    match code {
        KeyCode::Char('j') | KeyCode::Down => view.scroll_by(1),
        KeyCode::Char('k') | KeyCode::Up => view.scroll_by(-1),
        KeyCode::PageDown => view.scroll_by(PAGE_LINES),
        KeyCode::PageUp => view.scroll_by(-PAGE_LINES),
        KeyCode::Char('g') | KeyCode::Home => view.scroll = 0,
        KeyCode::Char('G') | KeyCode::End => view.scroll_by(isize::MAX),
        _ => {}
    }
}

#[cfg(test)]
mod tests;
