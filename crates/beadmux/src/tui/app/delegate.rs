//! The Delegate window (`O`, ARCHITECTURE 8.21): starts a delegated run on
//! the selected epic, on the selected bead or on the picked beads, and
//! shows the run of the project. The window is the only way from the TUI
//! into a delegated run: the manual keys do not change.
//!
//! The window opens with the plan mode, the default goal, the default
//! agent and the limits of the settings. A limit can only go down.
//!
//! The form offers a deliver run when an implement run that is ended has
//! verified beads. Its start needs one more step: the window shows the start
//! text of `bdm delegate deliver`, and `y` starts exactly this plan.

use beadmux_beads::{Bead, BeadStatus};
use beadmux_core::decisions::printable;
use beadmux_core::delegate::deliver::PublishRemote;
use beadmux_core::delegate::{
    RunAgent, RunMode, RunScope, RunState, RunStatus, default_goal, report, scope_beads,
};
use beadmux_core::merged::host_branch;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use tui_input::Input;

use super::{App, Cmd, Level, Overlay};
use crate::delegate::{DeliverOptions, DeliverSource, PublishChoice, StartPlan, StartRequest};
use crate::tui::text::{self, DocLine};
use crate::tui::textarea;

/// The issue type of an epic.
const EPIC_TYPE: &str = "epic";
/// The lines of one `PageUp` or `PageDown` in the report of a run.
const PAGE_LINES: usize = 10;
/// The largest width of the run view and of the start text, with the border.
pub const TEXT_WIDTH: u16 = 110;
/// The rows of the screen that a text of the window does not use: the border
/// of the window, the status bar and one row above and below the window.
pub const TEXT_MARGIN: u16 = 6;
/// The rows below the start text: an empty row and the question, or the
/// number of hidden rows. Each text can use two rows.
const QUESTION_ROWS: u16 = 3;
/// The message of `y` while the end of the start text is hidden.
pub const READ_FIRST: &str = "Read the whole text first: scroll to its end, then press y.";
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
    /// Checks the request of a deliver run and gives its plan. It starts
    /// nothing.
    Plan(Box<StartRequest>),
    /// Starts the plan that the operator read and confirmed.
    StartPlan {
        plan: Box<StartPlan>,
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
    /// Ends the deliver run with this id, because the operator refuses its
    /// proposal. It removes nothing.
    Reject(String),
}

/// The result of a [`DelegateCmd`].
#[derive(Debug, Clone)]
pub enum DelegateMsg {
    /// The answer to `Open`. `run` is the run that is not ended, else the
    /// newest run. `claimant` is the `bd` actor of the operator. `deliver`
    /// has the choices for a deliver run, when one can start.
    Opened {
        run: Option<Box<RunStatus>>,
        claimant: String,
        deliver: Option<DeliverOptions>,
    },
    /// The answer to `Plan`.
    Planned(Box<StartPlan>),
    /// A command did its work. `text` is the message. `run` is the run
    /// after the command. `deliver` is as in `Opened`.
    Done {
        text: String,
        run: Option<Box<RunStatus>>,
        deliver: Option<DeliverOptions>,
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
    /// Plan, Implement or Deliver.
    Mode,
    /// Deliver: the implement run whose verified beads the run delivers.
    Source,
    /// The goal of the operator.
    Goal,
    /// Deliver: the base branch of the proposal.
    Base,
    /// The agent of the coordinator.
    Coordinator,
    /// The agent of the workers.
    Workers,
    /// Deliver: the agent of the reviews and of the checks.
    Reviews,
    /// The limit of workers at the same time.
    MaxWorkers,
    /// The limit of attempts for each bead.
    MaxAttempts,
    /// Deliver: off, or the remote that the run can publish to.
    Publishing,
    /// Deliver with publishing: the target branch of the pull request.
    Target,
}

impl DelegateField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mode => "Mode",
            Self::Source => "Source run",
            Self::Goal => "Goal",
            Self::Base => "Base branch",
            Self::Coordinator => "Coordinator",
            Self::Workers => "Workers",
            Self::Reviews => "Reviews",
            Self::MaxWorkers => "Max workers",
            Self::MaxAttempts => "Max attempts",
            Self::Publishing => "Publishing",
            Self::Target => "Target branch",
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

/// The values of the start form that only a deliver run has.
#[derive(Debug, Clone)]
pub struct DeliverForm {
    pub options: DeliverOptions,
    /// The index of the source run in the options.
    source: usize,
    /// The picked beads: the scope. Empty: each verified bead of the source.
    picked: Vec<String>,
    /// The base branch. Empty: the base of the options.
    base: Input,
    /// The index of the remote in the options. `None`: publishing is off.
    remote: Option<usize>,
    /// The target branch. Empty: the base branch.
    target: Input,
}

impl DeliverForm {
    fn new(options: DeliverOptions, picked: Vec<String>) -> Self {
        Self {
            options,
            source: 0,
            picked,
            base: Input::default(),
            remote: None,
            target: Input::default(),
        }
    }

    /// The source run with its number, from 1.
    pub fn source(&self) -> Option<(usize, &DeliverSource)> {
        let source = self.options.sources.get(self.source)?;
        Some((self.source + 1, source))
    }

    /// The remote that the run can publish to. `None`: publishing is off.
    pub fn remote(&self) -> Option<&PublishRemote> {
        self.options.remotes.get(self.remote?)
    }

    /// The scope of the run.
    fn scope(&self) -> RunScope {
        let beads = if self.picked.is_empty() {
            self.source().map(|(_, source)| source.beads.clone())
        } else {
            Some(self.picked.clone())
        };
        RunScope {
            epic: None,
            beads: beads.unwrap_or_default(),
        }
    }

    /// The target branch of an empty target field: the base branch without
    /// the name of the remote. Empty when the base is not known.
    fn default_target(&self) -> String {
        let base = match self.base.value().trim() {
            "" => self.options.base.as_deref().unwrap_or_default(),
            base => base,
        };
        host_branch(base).to_owned()
    }

    fn publish(&self) -> Option<PublishChoice> {
        let target = self.target.value().trim();
        Some(PublishChoice {
            remote: self.remote()?.name.clone(),
            target: if target.is_empty() {
                self.default_target()
            } else {
                target.to_owned()
            },
        })
    }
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
    /// The picked beads of the tree.
    picked: Vec<String>,
    /// The values of a deliver run. `None`: no deliver run can start, and
    /// the form does not offer the mode.
    deliver: Option<DeliverForm>,
}

impl DelegateForm {
    /// Sets the choices for a deliver run. The publishing is off again, and
    /// the form does not keep the mode `Deliver`.
    fn offer_deliver(&mut self, options: Option<DeliverOptions>) {
        if self.mode == RunMode::Deliver {
            self.mode = RunMode::Plan;
        }
        self.deliver = options.map(|options| DeliverForm::new(options, self.picked.clone()));
        self.check_field();
    }

    /// Selects the mode when the form does not show the active field.
    fn check_field(&mut self) {
        if !self.fields().contains(&self.field) {
            self.field = DelegateField::Mode;
        }
    }

    /// The modes that the form offers.
    pub fn modes(&self) -> Vec<RunMode> {
        let mut modes = vec![RunMode::Plan, RunMode::Implement];
        if self.deliver.is_some() {
            modes.push(RunMode::Deliver);
        }
        modes
    }

    /// The values of a deliver run, in the mode `Deliver`.
    pub fn delivers(&self) -> Option<&DeliverForm> {
        let deliver = self.deliver.as_ref();
        deliver.filter(|_| self.mode == RunMode::Deliver)
    }

    /// The scope of the run in the present mode.
    pub fn run_scope(&self) -> RunScope {
        match self.delivers() {
            Some(deliver) => deliver.scope(),
            None => self.scope.clone(),
        }
    }

    /// The input of the text field `field`, and the value that an empty
    /// input gives. `None`: the form has no such text field.
    pub fn text(&self, field: DelegateField) -> Option<(&Input, String)> {
        let deliver = self.delivers();
        match field {
            DelegateField::Goal => Some((&self.goal, self.default_goal())),
            DelegateField::Base => deliver.map(|deliver| {
                let base = deliver.options.base.clone();
                (&deliver.base, base.unwrap_or_default())
            }),
            DelegateField::Target => deliver.map(|d| (&d.target, d.default_target())),
            _ => None,
        }
    }

    /// The input of the active field, when it is a text field.
    fn input(&mut self) -> Option<&mut Input> {
        let deliver = self.deliver.as_mut();
        match self.field {
            DelegateField::Goal => Some(&mut self.goal),
            DelegateField::Base => deliver.map(|deliver| &mut deliver.base),
            DelegateField::Target => deliver.map(|deliver| &mut deliver.target),
            _ => None,
        }
    }

    /// The fields that the form shows, in their order. A plan run has no
    /// worker.
    pub fn fields(&self) -> Vec<DelegateField> {
        if let Some(deliver) = self.delivers() {
            let mut fields = vec![
                DelegateField::Mode,
                DelegateField::Source,
                DelegateField::Goal,
                DelegateField::Base,
                DelegateField::Coordinator,
                DelegateField::Reviews,
                DelegateField::MaxAttempts,
                DelegateField::Publishing,
            ];
            if deliver.remote.is_some() {
                fields.push(DelegateField::Target);
            }
            return fields;
        }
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
        default_goal(self.mode, &self.run_scope())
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
                let modes = self.modes();
                let index = modes.iter().position(|mode| *mode == self.mode);
                self.mode = modes[cycle(index.unwrap_or(0), modes.len())];
                // A change of the mode never keeps an authorization.
                if let Some(deliver) = &mut self.deliver {
                    deliver.remote = None;
                }
            }
            DelegateField::Source => {
                if let Some(deliver) = &mut self.deliver {
                    deliver.source = cycle(deliver.source, deliver.options.sources.len());
                }
            }
            // The first value is off, then the remotes.
            DelegateField::Publishing => {
                if let Some(deliver) = &mut self.deliver {
                    let index = deliver.remote.map_or(0, |remote| remote + 1);
                    let count = deliver.options.remotes.len() + 1;
                    deliver.remote = cycle(index, count).checked_sub(1);
                }
            }
            DelegateField::Coordinator => {
                self.coordinator = cycle(self.coordinator, self.agents.len());
            }
            DelegateField::Workers | DelegateField::Reviews => {
                self.worker = cycle(self.worker, self.agents.len());
            }
            DelegateField::MaxWorkers => self.max_workers = limit(self.max_workers, self.limits.0),
            DelegateField::MaxAttempts => {
                self.max_attempts = limit(self.max_attempts, self.limits.1);
            }
            DelegateField::Goal | DelegateField::Base | DelegateField::Target => {}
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
        let scope = self.run_scope();
        let deliver = self.delivers();
        let implement = self.mode == RunMode::Implement;
        // A plan run has no attempts and no other agent.
        let works = self.mode != RunMode::Plan;
        let lower = |used: bool, value: u8, max: u8| (used && value != max).then_some(value);
        let base = deliver.map(|deliver| deliver.base.value().trim());
        StartRequest {
            goal: (!goal.is_empty()).then(|| goal.to_owned()),
            epic: scope.epic,
            beads: scope.beads,
            max_workers: lower(implement, self.max_workers, self.limits.0),
            max_attempts: lower(works, self.max_attempts, self.limits.1),
            source: deliver.and_then(|d| Some(d.source()?.1.run.clone())),
            base: base.filter(|base| !base.is_empty()).map(str::to_owned),
            publish: deliver.and_then(DeliverForm::publish),
            coordinator: self.agent(self.coordinator),
            worker: if works {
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
    /// End the deliver run and refuse its proposal.
    Reject,
}

/// The start text of a deliver run with its question. `y` starts exactly the
/// plan `plan`, and only when the end of the text is visible.
#[derive(Debug, Clone)]
pub struct StartQuestion {
    pub plan: Box<StartPlan>,
    lines: Vec<String>,
    /// The first visible row of the wrapped text.
    pub scroll: usize,
}

impl StartQuestion {
    fn new(plan: Box<StartPlan>) -> Self {
        Self {
            lines: clean_lines(&plan.summary),
            plan,
            scroll: 0,
        }
    }

    /// The rows of the wrapped text on the screen `screen`.
    pub fn rows(&self, screen: Rect) -> Vec<Line<'static>> {
        wrapped(&self.lines, screen)
    }

    /// The rows of the text that are visible at the same time.
    pub fn page(screen: Rect) -> usize {
        let rows = screen.height.saturating_sub(TEXT_MARGIN + QUESTION_ROWS);
        usize::from(rows.max(1))
    }

    /// The largest scroll position: the end of the text is visible.
    pub fn last(&self, screen: Rect) -> usize {
        self.rows(screen).len().saturating_sub(Self::page(screen))
    }

    /// True when the end of the text is visible.
    fn at_end(&self, screen: Rect) -> bool {
        self.scroll >= self.last(screen)
    }
}

/// The inner width of the run view and of the start text.
pub fn text_columns(screen: Rect) -> usize {
    let width = TEXT_WIDTH.min(screen.width.saturating_sub(4));
    usize::from(width.saturating_sub(4))
}

/// The rows of `lines` on the screen `screen`. A long line continues with
/// more indent, so the operator sees all of it.
fn wrapped(lines: &[String], screen: Rect) -> Vec<Line<'static>> {
    let docs: Vec<DocLine> = lines
        .iter()
        .map(|line| {
            let indent = line.len() - line.trim_start().len();
            DocLine::new(vec![Span::raw(line.clone())]).indented(indent + 2)
        })
        .collect();
    text::wrap(&docs, text_columns(screen))
}

/// The run view of the Delegate window.
#[derive(Debug, Clone)]
pub struct RunView {
    pub status: RunStatus,
    /// The lines of the report of the run.
    pub lines: Vec<String>,
    /// The first visible row of the wrapped lines.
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

    /// The rows of [`RunView::shown`] on the screen `screen`.
    pub fn rows(&self, screen: Rect) -> Vec<Line<'static>> {
        wrapped(self.shown(), screen)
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
}

/// What the Delegate window shows.
#[derive(Debug, Clone)]
pub enum DelegateView {
    /// The executor reads the runs.
    Loading,
    /// The start form.
    Form,
    /// The executor checks the request of a deliver run.
    Checking,
    /// The start text of a deliver run waits for `y` or `n`.
    Confirm(Box<StartQuestion>),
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
    /// open implement run or deliver run has it.
    pub fn takeover_bead(&self) -> Option<&str> {
        let DelegateView::Run(view) = &self.view else {
            return None;
        };
        let bead = self.bead.as_deref()?;
        let works = view.status.run.mode != RunMode::Plan;
        (view.is_open() && works && view.has_bead(bead)).then_some(bead)
    }

    /// The text input that takes the keys.
    pub fn text_input(&mut self) -> Option<&mut Input> {
        match self.view {
            DelegateView::Form => self.form.as_mut()?.input(),
            _ => None,
        }
    }

    /// The key hints of the status bar on the screen `screen`.
    pub fn hints(&self, screen: Rect) -> Vec<(&'static str, &'static str)> {
        let view = match &self.view {
            DelegateView::Loading | DelegateView::Checking | DelegateView::Starting => {
                return vec![("esc", "close")];
            }
            DelegateView::Form => {
                let form = self.form.as_ref();
                let mut hints = Vec::new();
                if form.is_none_or(|form| form.text(form.field).is_none()) {
                    hints.push(("←→", "change"));
                }
                hints.push(("tab ↑↓", "field"));
                hints.push(if form.is_some_and(|form| form.delivers().is_some()) {
                    ("⏎", "show the start text")
                } else {
                    ("⏎", "start the run")
                });
                hints.push(("esc", "cancel"));
                return hints;
            }
            DelegateView::Confirm(question) if !question.at_end(screen) => {
                return vec![("j k", "scroll to the end"), ("n", "back to the form")];
            }
            DelegateView::Confirm(question) => {
                let start = if question.plan.publishes() {
                    "start and authorize"
                } else {
                    "start the run"
                };
                return vec![("y", start), ("j k", "scroll"), ("n", "back to the form")];
            }
            DelegateView::Run(view) => view,
        };
        match &view.ask {
            Some(Ask::Handoff) => return vec![("y", "end the run"), ("n", "cancel")],
            Some(Ask::Takeover(_)) => return vec![("y", "take the bead over"), ("n", "cancel")],
            Some(Ask::Accept { .. }) => {
                return vec![("y", "write the beads"), ("j k", "scroll"), ("n", "cancel")];
            }
            Some(Ask::Reject) => return vec![("y", "reject the proposal"), ("n", "cancel")],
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
            if run.mode == RunMode::Deliver {
                hints.push(("X", "reject"));
            }
            hints.push(("H", "end the run"));
        } else if self.form.is_some() {
            hints.push(("n", "new run"));
        }
        hints.push(("esc", "close"));
        hints
    }
}

/// The lines of `text` without control characters and without hidden
/// characters: a text of a run has parts from `bd` and from an agent. A line
/// separator in such a part does not make a line.
fn clean_lines(text: &str) -> Vec<String> {
    let visible = |c: char| {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            ' '
        } else {
            c
        }
    };
    text.lines()
        .map(|line| printable(&line.chars().map(visible).collect::<String>()))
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
            picked: self
                .picked_beads()
                .iter()
                .map(|bead| bead.id.as_str().to_owned())
                .collect(),
            deliver: None,
        })
    }

    /// The result of a command of the Delegate window. A message shows
    /// also when the window is closed.
    pub(super) fn on_delegate_msg(&mut self, msg: DelegateMsg) {
        match msg {
            DelegateMsg::Opened {
                run,
                claimant,
                deliver,
            } => {
                let Some(Overlay::Delegate(window)) = &mut self.overlay else {
                    return;
                };
                window.claimant = claimant;
                if let Some(form) = &mut window.form {
                    form.offer_deliver(deliver);
                }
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
            DelegateMsg::Planned(plan) => {
                // Without this state, the operator does not wait for a plan.
                if let Some(Overlay::Delegate(window)) = &mut self.overlay
                    && matches!(window.view, DelegateView::Checking)
                {
                    window.view = DelegateView::Confirm(Box::new(StartQuestion::new(plan)));
                }
            }
            DelegateMsg::Done { text, run, deliver } => {
                self.flash(Level::Info, text);
                let Some(Overlay::Delegate(window)) = &mut self.overlay else {
                    return;
                };
                if let Some(form) = &mut window.form {
                    form.offer_deliver(deliver);
                }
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
                    DelegateView::Checking | DelegateView::Starting => {
                        window.view = DelegateView::Form;
                    }
                    DelegateView::Run(view) => view.busy = false,
                    DelegateView::Form | DelegateView::Confirm(_) => {}
                }
            }
        }
    }

    /// The keys of the Delegate window.
    ///
    /// In the form, `Tab`, `↑` and `↓` select a field, `←` `→` change the
    /// value, `⏎` starts the run and `esc` closes the window. In a text
    /// field, the other keys go into the text. In the other fields, `h`
    /// `l` `j` `k` and space change the value too, and `q` closes the
    /// window. For a deliver run, `⏎` starts nothing: it reads the start
    /// text.
    ///
    /// In the start text, the scroll keys move the text, `n`, `q` and `esc`
    /// show the form again, and `y` starts the run when the end of the text
    /// is visible. `⏎` does nothing, so a second `⏎` authorizes nothing.
    ///
    /// In the run view, `j` `k` scroll, `r` reads the run again, `p` pauses
    /// or continues the run, `a` reads the proposal for an accept, `m`
    /// takes the bead of the selected row over, `X` rejects the proposal of
    /// a deliver run, and `H` ends the run. `a`, `m`, `X` and `H` ask first.
    pub(super) fn on_delegate_key(
        &mut self,
        mut window: Box<DelegateWindow>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let takeover = window.takeover_bead().map(str::to_owned);
        let has_form = window.form.is_some();
        let screen = self.screen;
        match &mut window.view {
            DelegateView::Loading | DelegateView::Checking | DelegateView::Starting => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                    return None;
                }
            }
            DelegateView::Form => {
                let form = window.form.as_mut()?;
                match key.code {
                    KeyCode::Esc => return None,
                    KeyCode::Enter if form.delivers().is_some() => {
                        let request = Box::new(form.request());
                        cmds.push(Cmd::Delegate(DelegateCmd::Plan(request)));
                        window.view = DelegateView::Checking;
                    }
                    KeyCode::Enter => {
                        cmds.push(Cmd::Delegate(DelegateCmd::Start {
                            request: Box::new(form.request()),
                            size: self.pane_size(),
                        }));
                        window.view = DelegateView::Starting;
                    }
                    KeyCode::Tab | KeyCode::Down => form.step(true),
                    KeyCode::BackTab | KeyCode::Up => form.step(false),
                    code => match (form.input(), code) {
                        (Some(input), _) => {
                            textarea::edit(input, key);
                        }
                        (None, KeyCode::Char('q')) => return None,
                        (None, KeyCode::Right | KeyCode::Char('l' | 'j' | ' ')) => {
                            form.change(true);
                        }
                        (None, KeyCode::Left | KeyCode::Char('h' | 'k')) => form.change(false),
                        (None, _) => {}
                    },
                }
                // The mode decides the fields.
                form.check_field();
            }
            DelegateView::Confirm(question) => match key.code {
                KeyCode::Char('y' | 'Y') if question.at_end(screen) => {
                    cmds.push(Cmd::Delegate(DelegateCmd::StartPlan {
                        plan: question.plan.clone(),
                        size: self.pane_size(),
                    }));
                    window.view = DelegateView::Starting;
                }
                KeyCode::Char('y' | 'Y') => self.flash(Level::Info, READ_FIRST),
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => window.view = DelegateView::Form,
                code => {
                    let last = question.last(screen);
                    question.scroll = scrolled(code, question.scroll, last);
                }
            },
            DelegateView::Run(view) => {
                if let Some(cmd) = run_key(view, key.code, takeover, screen) {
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
fn run_key(
    view: &mut RunView,
    code: KeyCode,
    takeover: Option<String>,
    screen: Rect,
) -> Option<RunKey> {
    if let Some(ask) = view.ask.take() {
        return match code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => Some(RunKey::Cmd(match ask {
                Ask::Handoff => DelegateCmd::Handoff,
                Ask::Takeover(bead) => DelegateCmd::Takeover(bead),
                Ask::Accept { text, .. } => DelegateCmd::Apply(text),
                Ask::Reject => DelegateCmd::Reject(view.status.run.id.clone()),
            })),
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {
                view.scroll = 0;
                None
            }
            _ => {
                view.ask = Some(ask);
                scroll_key(view, code, screen);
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
        KeyCode::Char('X') if open && run.mode == RunMode::Deliver => {
            view.ask = Some(Ask::Reject);
        }
        KeyCode::Char('H') if open => view.ask = Some(Ask::Handoff),
        KeyCode::Char('m') if open => view.ask = takeover.map(Ask::Takeover),
        _ => scroll_key(view, code, screen),
    }
    None
}

/// The scroll keys of the run view.
fn scroll_key(view: &mut RunView, code: KeyCode, screen: Rect) {
    let last = view.rows(screen).len().saturating_sub(1);
    view.scroll = scrolled(code, view.scroll, last);
}

/// The scroll position after the key `code`. `last` is the largest position.
fn scrolled(code: KeyCode, scroll: usize, last: usize) -> usize {
    // On a larger screen, the last position can be smaller than before.
    let scroll = scroll.min(last);
    let next = match code {
        KeyCode::Char('j') | KeyCode::Down => scroll + 1,
        KeyCode::Char('k') | KeyCode::Up => scroll.saturating_sub(1),
        KeyCode::PageDown => scroll + PAGE_LINES,
        KeyCode::PageUp => scroll.saturating_sub(PAGE_LINES),
        KeyCode::Char('g') | KeyCode::Home => 0,
        KeyCode::Char('G') | KeyCode::End => last,
        _ => scroll,
    };
    next.min(last)
}

#[cfg(test)]
mod tests;
