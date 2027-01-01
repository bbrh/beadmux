//! The Delegate window (`O`, ARCHITECTURE 8.21): the delegated run of the
//! project. Without a run that is not ended, `O` opens the start window on
//! `Coordinate` ([`super::start`]).
//!
//! For a run that is not ended, the window shows the recovery summary. The
//! recovery actions read the state again and ask before they act. A deliver
//! run has no recovery for now (bdd-qqlz): the window shows its report.
//!
//! Each command has a number, and the window waits for the answer with the
//! number of its last command. Thus a late answer does not change another
//! window.

use beadmux_core::decisions::printable;
use beadmux_core::delegate::{Action, Reconciliation, RunMode, RunState, RunStatus};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::{App, Cmd, Level, Overlay};
use crate::delegate::DeliverOptions;
use crate::delegate::recovery::{
    NextStep, RecoveryPlan, RecoveryRequest, bead_steps, coordinator_steps, recovery_text, shown,
};
use crate::tui::app::start::RunsState;
use crate::tui::text::{self, DocLine};

/// The lines of one `PageUp` or `PageDown` in the report of a run.
const PAGE_LINES: usize = 10;
/// The largest width of the run view and of the start text, with the border.
pub const TEXT_WIDTH: u16 = 110;
/// The rows of the screen that a text of the window does not use: the border
/// of the window, the status bar and one row above and below the window.
pub const TEXT_MARGIN: u16 = 6;
/// The message of `y` while the end of the start text is hidden.
pub const READ_FIRST: &str = "Read the whole text first: scroll to its end, then press y.";
/// The message of `O` when the settings turn the delegated runs off.
pub const DELEGATE_OFF: &str =
    "Delegated runs are off for this project (delegate.enabled = false).";
/// The message of `O` without a run and without a bead.
pub const NO_SCOPE: &str =
    "This project has no delegated run. Select an epic or a bead, or pick beads, then press O.";

/// Why no run starts when all beads of the scope left the picked beads.
pub const NO_PICKS: &str = "No bead of the scope is picked.";
/// The message when the scope changes after `Enter` asked for the start text.
pub const SCOPE_CHANGED: &str = "The scope changed. Press Enter to read the new start text.";

/// The message of a recovery key for a bead when no bead is selected.
pub const NO_BEAD: &str = "Select a bead of the run in the tree, then press O.";
/// The message of a recovery key in a deliver run.
pub const NO_RECOVERY: &str =
    "bdm cannot recover a deliver run for now. Nothing changed. Use m, X or H.";

/// A command of the Delegate window. Each command other than `Open`
/// applies to the run of the project that is not ended.
#[derive(Debug, Clone, PartialEq)]
pub enum DelegateCmd {
    /// Reads the run of the project and the `bd` actor of the operator.
    Open,
    /// Pauses the run with this id. Each action names the run on the screen, so
    /// it never reaches a newer run.
    Pause(String),
    /// Continues the paused run with this id.
    Resume(String),
    /// Ends the run with this id. It stops no session.
    Handoff(String),
    /// Gives the bead `bead` of the run `run` to the operator.
    Takeover { run: String, bead: String },
    /// Reads the proposal of the plan run with this id and what an accept
    /// writes.
    Preview(String),
    /// Writes the beads of the proposal `text` of the run `run`.
    Apply { run: String, text: String },
    /// Ends the deliver run with this id, because the operator refuses its
    /// proposal. It removes nothing.
    Reject(String),
    /// Reads the state again and checks this recovery action. It changes
    /// nothing.
    PlanRecovery(RecoveryRequest),
    /// Does the recovery action that the operator confirmed. A new session
    /// gets the pane size `size`.
    Recover {
        plan: Box<RecoveryPlan>,
        size: (u16, u16),
    },
}

/// A run for the run view.
#[derive(Debug, Clone)]
pub struct RunData {
    pub status: RunStatus,
    /// The comparison with the machine. `None`: the run is ended, or it is a
    /// deliver run.
    pub found: Option<Reconciliation>,
}

/// The result of a [`DelegateCmd`].
#[derive(Debug, Clone)]
pub enum DelegateMsg {
    /// The answer to `Open`. `run` is the run that is not ended, else the
    /// newest run. `claimant` is the `bd` actor of the operator. `deliver`
    /// has the choices for a deliver run, when one can start.
    Opened {
        run: Option<Box<RunData>>,
        claimant: String,
        deliver: Option<DeliverOptions>,
    },
    /// A command did its work. `text` is the message. `run` is the run
    /// after the command.
    Done {
        text: String,
        run: Option<Box<RunData>>,
    },
    /// The answer to `Preview`: the proposal text, and what an accept of
    /// this text writes.
    Preview { text: String, summary: String },
    /// The answer to `PlanRecovery`: the action is possible.
    RecoveryPlanned(Box<RecoveryPlan>),
    /// A command that only reads the run failed.
    ReadFailed(String),
    /// A command failed.
    Failed(String),
    /// A confirmed recovery action failed, for example because the state
    /// changed after the question.
    RecoverFailed(String),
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
    /// Do the recovery action `plan`. `summary` is the text of the plan.
    Recover {
        plan: Box<RecoveryPlan>,
        summary: Vec<String>,
    },
}

/// A recovery action that is possible now, for the hints and the lines below
/// the summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryKey {
    pub key: &'static str,
    /// The hint of the status bar.
    pub hint: &'static str,
    /// What the action does.
    pub text: String,
}

/// The key and the hint of a recovery action.
fn recovery_key(action: Action) -> Option<(&'static str, &'static str)> {
    match action {
        Action::ReplaceCoordinator => Some(("c", "new coordinator")),
        Action::Restart => Some(("t", "start again")),
        Action::Adopt => Some(("w", "record the worker")),
        Action::Settle => Some(("s", "settle")),
        _ => None,
    }
}

/// The inner width of the run view and of the start text.
pub fn text_columns(screen: Rect) -> usize {
    let width = TEXT_WIDTH.min(screen.width.saturating_sub(4));
    usize::from(width.saturating_sub(4))
}

/// The rows of `lines` on the screen `screen`. A long line continues with
/// more indent, so the operator sees all of it.
pub(super) fn wrapped(lines: &[String], screen: Rect) -> Vec<Line<'static>> {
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
    /// The comparison with the machine. `None`: the run is ended, or it is a
    /// deliver run.
    pub found: Option<Reconciliation>,
    /// The lines of the recovery summary.
    summary: Vec<String>,
    /// The lines of the report of the run.
    pub lines: Vec<String>,
    /// `Tab` selected the report in place of the summary.
    pub report: bool,
    /// The visit of the operator for this summary is recorded.
    visited: bool,
    /// The first visible row of the wrapped lines.
    pub scroll: usize,
    /// The question that waits for `y` or `n`.
    pub ask: Option<Ask>,
    /// A command of the window runs.
    pub busy: bool,
}

impl RunView {
    /// The view of `data`. `report`: the operator selected the report.
    fn new(data: RunData, report: bool) -> Self {
        let RunData { status, found } = data;
        let summary = found.as_ref().map(recovery_text).unwrap_or_default();
        Self {
            summary: clean_lines(&summary),
            found,
            lines: clean_lines(&beadmux_core::delegate::report(&status)),
            report,
            visited: false,
            status,
            scroll: 0,
            ask: None,
            busy: false,
        }
    }

    /// The lines that the window shows: what the accept or the recovery
    /// action does while its question is open, else the recovery summary or
    /// the report.
    pub fn shown(&self) -> &[String] {
        match &self.ask {
            Some(Ask::Accept { summary, .. } | Ask::Recover { summary, .. }) => summary,
            _ if self.shows_summary() => &self.summary,
            _ => &self.lines,
        }
    }

    /// True while the window shows the recovery summary.
    fn shows_summary(&self) -> bool {
        let hidden = matches!(&self.ask, Some(Ask::Accept { .. } | Ask::Recover { .. }));
        self.found.is_some() && !self.report && !hidden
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
    /// A run.
    Run(Box<RunView>),
}

/// The state of the Delegate window.
#[derive(Debug, Clone)]
pub struct DelegateWindow {
    /// `O` found beads for a new run: picked beads or the selected bead.
    pub has_scope: bool,
    /// The bead of the selected row: the bead of a takeover.
    pub bead: Option<String>,
    pub view: DelegateView,
    /// The number of the command whose answer the window waits for.
    waits: Option<u64>,
    /// The window shows the run that the start window started.
    after_start: bool,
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

    /// The recovery actions that the summary permits for the run and for the
    /// bead of the selected row.
    pub fn recovery_keys(&self) -> Vec<RecoveryKey> {
        let DelegateView::Run(view) = &self.view else {
            return Vec::new();
        };
        let Some(found) = view.found.as_ref().filter(|_| view.is_open()) else {
            return Vec::new();
        };
        let of = |step: NextStep, prefix: &str| {
            let (key, hint) = recovery_key(step.action)?;
            let text = format!("{prefix}{}", step.text);
            Some(RecoveryKey { key, hint, text })
        };
        let run = coordinator_steps(found);
        let mut keys: Vec<RecoveryKey> = run.into_iter().filter_map(|s| of(s, "")).collect();
        let bead = self.bead.as_deref();
        if let Some(report) = found.beads.iter().find(|r| Some(r.bead.as_str()) == bead) {
            let prefix = format!("{}: ", shown(&report.bead));
            let steps = bead_steps(&found.run, report).into_iter();
            keys.extend(steps.filter_map(|step| of(step, &prefix)));
        }
        keys
    }

    /// True when the window has the comparison for the recovery of its run.
    pub fn has_recovery(&self) -> bool {
        matches!(&self.view, DelegateView::Run(view) if view.found.is_some())
    }

    /// True when a recovery action is possible on a bead of the run that is
    /// not the bead of the selected row.
    pub fn other_bead_recovers(&self) -> bool {
        let DelegateView::Run(view) = &self.view else {
            return false;
        };
        view.is_open()
            && view.found.as_ref().is_some_and(|found| {
                found.beads.iter().any(|report| {
                    Some(report.bead.as_str()) != self.bead.as_deref()
                        && report.actions.iter().any(|a| recovery_key(*a).is_some())
                })
            })
    }

    /// Shows the run `data`. A reload keeps the selection of `Tab`.
    fn show_run(&mut self, data: RunData) {
        let report = matches!(&self.view, DelegateView::Run(view) if view.report);
        self.view = DelegateView::Run(Box::new(RunView::new(data, report)));
    }

    /// Shows the question `ask` in the run view.
    fn ask(&mut self, ask: Ask) {
        if let DelegateView::Run(view) = &mut self.view {
            view.scroll = 0;
            view.ask = Some(ask);
        }
    }

    /// Sends `cmd` with a new number, and waits for its answer.
    fn send(&mut self, cmd: DelegateCmd, requests: &mut u64, cmds: &mut Vec<Cmd>) {
        *requests += 1;
        self.waits = Some(*requests);
        cmds.push(Cmd::Delegate(*requests, cmd));
    }

    /// The key hints of the status bar.
    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let view = match &self.view {
            DelegateView::Loading => return vec![("esc", "close")],
            DelegateView::Run(view) => view,
        };
        match &view.ask {
            Some(Ask::Handoff) => return vec![("y", "end the run"), ("n", "cancel")],
            Some(Ask::Takeover(_)) => return vec![("y", "take the bead over"), ("n", "cancel")],
            Some(Ask::Accept { .. }) => {
                return vec![("y", "write the beads"), ("j k", "scroll"), ("n", "cancel")];
            }
            Some(Ask::Recover { .. }) => {
                return vec![("y", "confirm"), ("j k", "scroll"), ("n", "cancel")];
            }
            Some(Ask::Reject) => return vec![("y", "reject the proposal"), ("n", "cancel")],
            None => {}
        }
        let mut hints = vec![("j k", "scroll"), ("r", "reload")];
        if view.found.is_some() {
            hints.push(("tab", if view.report { "summary" } else { "report" }));
        }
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
            // The window shows these actions too, so they can come last.
            let recovery = self.recovery_keys().into_iter();
            hints.extend(recovery.map(|action| (action.key, action.hint)));
        } else if self.has_scope {
            hints.push(("n", "new run"));
        }
        hints.push(("esc", "close"));
        hints
    }
}

/// The lines of `text` without control characters and without hidden
/// characters: a text of a run has parts from `bd` and from an agent. A line
/// separator in such a part does not make a line.
pub(super) fn clean_lines(text: &str) -> Vec<String> {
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
    /// `O`: opens the Delegate window. The executor then reads the run of the
    /// project, and without an open run the start window replaces this one. With the setting `delegate.enabled = false`, the key
    /// shows a message and opens nothing.
    pub(super) fn open_delegate(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.project.delegate.enabled {
            self.flash(Level::Info, DELEGATE_OFF);
            return;
        }
        if !self.require_tmux() {
            return;
        }
        let mut window = DelegateWindow {
            has_scope: self.picked_count() > 0 || self.selected_bead().is_some(),
            bead: self.selected_bead().map(|bead| bead.id.as_str().to_owned()),
            view: DelegateView::Loading,
            waits: None,
            after_start: false,
        };
        window.send(DelegateCmd::Open, &mut self.delegate_requests, cmds);
        self.overlay = Some(Overlay::Delegate(Box::new(window)));
    }

    /// Shows the run that the start window started.
    pub(super) fn show_started_run(&mut self, cmds: &mut Vec<Cmd>) {
        self.open_delegate(cmds);
        if let Some(Overlay::Delegate(window)) = &mut self.overlay {
            window.after_start = true;
        }
    }

    /// Looks for a run that needs the operator, one time after the start.
    /// The check comes after the first load of the beads, so its `bd` calls
    /// do not delay the tree. Without `O`, the notice has no use.
    pub(super) fn check_run(&mut self, cmds: &mut Vec<Cmd>) {
        if self.run_checked {
            return;
        }
        self.run_checked = true;
        if self.project.delegate.enabled && self.tmux.is_ok() {
            cmds.push(Cmd::CheckRun);
        }
    }

    /// The notice of a run that needs the operator. An open Delegate window
    /// shows the run already.
    pub(super) fn on_run_needs_attention(&mut self, run: &str) {
        if !matches!(self.overlay, Some(Overlay::Delegate(_))) {
            let text = format!("Press O: the delegated run {run} needs you.");
            self.notice(Level::Warn, text);
        }
    }

    /// Records the visit of the operator when the window shows a summary
    /// that has no recorded visit.
    pub(super) fn record_run_visit(&mut self, cmds: &mut Vec<Cmd>) {
        if let Some(Overlay::Delegate(window)) = &mut self.overlay
            && let DelegateView::Run(view) = &mut window.view
            && view.shows_summary()
            && !view.visited
            && let Some(found) = &view.found
        {
            view.visited = true;
            cmds.push(Cmd::RecordVisit(Box::new(found.clone())));
        }
    }

    /// The answer to the command `request`. The result of an action shows
    /// also when the window is closed. An answer that the window does not
    /// wait for changes nothing in it.
    pub(super) fn on_delegate_msg(&mut self, request: u64, msg: DelegateMsg, cmds: &mut Vec<Cmd>) {
        self.used_delegate(request, &msg);
        match &msg {
            DelegateMsg::Done { text, .. } => self.flash(Level::Info, text.as_str()),
            DelegateMsg::Failed(text) | DelegateMsg::RecoverFailed(text) => {
                self.flash(Level::Error, text.as_str());
            }
            _ => {}
        }
        if let Some(Overlay::StartForm(form)) = &mut self.overlay
            && let Some(team) = &mut form.coordinated
            && team.runs == RunsState::Reading(request)
        {
            match msg {
                DelegateMsg::Opened {
                    run,
                    claimant,
                    deliver,
                } => {
                    let open = run.filter(|run| run.status.run.is_open());
                    team.on_runs(open.map(|run| run.status.run.id), claimant, deliver);
                }
                DelegateMsg::ReadFailed(error) => team.runs = RunsState::Failed(error),
                _ => {}
            }
            return;
        }
        let Some(Overlay::Delegate(window)) = &mut self.overlay else {
            return;
        };
        if window.waits != Some(request) {
            return;
        }
        window.waits = None;
        if let DelegateView::Run(view) = &mut window.view {
            view.busy = false;
        }
        match msg {
            DelegateMsg::Opened {
                run,
                claimant,
                deliver,
            } => {
                // An ended run does not hide the start of a new run. A
                // reload of the run view shows the run again.
                let reload = window.after_start || matches!(window.view, DelegateView::Run(_));
                let shown =
                    run.filter(|run| reload || run.status.run.is_open() || !window.has_scope);
                if let Some(run) = shown {
                    window.show_run(*run);
                    if !reload {
                        self.used(Feature::DelegateShow);
                    }
                    return;
                }
                let bead = window.bead.take();
                self.overlay = None;
                if !self.open_coordinated(bead.as_deref(), cmds) {
                    self.flash(Level::Info, NO_SCOPE);
                } else if let Some(Overlay::StartForm(form)) = &mut self.overlay
                    && let Some(team) = &mut form.coordinated
                {
                    team.on_runs(None, claimant, deliver);
                }
            }
            DelegateMsg::Done { run, .. } => {
                if let Some(run) = run {
                    window.show_run(*run);
                }
            }
            DelegateMsg::Preview { text, summary } => {
                let summary = clean_lines(&summary);
                window.ask(Ask::Accept { text, summary });
            }
            DelegateMsg::RecoveryPlanned(plan) => {
                let summary = clean_lines(&plan.summary);
                window.ask(Ask::Recover { plan, summary });
            }
            DelegateMsg::RecoverFailed(_) => {
                // The summary is possibly not the state of the run now.
                if let DelegateView::Run(view) = &mut window.view {
                    view.busy = true;
                    window.send(DelegateCmd::Open, &mut self.delegate_requests, cmds);
                }
            }
            DelegateMsg::ReadFailed(text) => {
                if matches!(window.view, DelegateView::Loading) {
                    self.overlay = None;
                }
                self.flash(Level::Error, text);
            }
            DelegateMsg::Failed(_) => {}
        }
    }

    /// The keys of the Delegate window.
    ///
    /// In the run view, `j` `k` scroll, `r` reads the run again, `p` pauses
    /// or continues the run, `a` reads the proposal for an accept, `m`
    /// takes the bead of the selected row over, `X` rejects the proposal of
    /// a deliver run, and `H` ends the run. `Tab` changes between the recovery
    /// summary and the report. `c` gives the run a new coordinator. `t` starts
    /// a worker again on the bead of the selected row, `w` records its worker
    /// and `s` settles its stopped step. `a`, `m`, `X`, `H` and each recovery
    /// action ask first. In a deliver run, the recovery keys only tell that
    /// `bdm` cannot recover it.
    pub(super) fn on_delegate_key(
        &mut self,
        mut window: Box<DelegateWindow>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let takeover = window.takeover_bead().map(str::to_owned);
        let has_scope = window.has_scope;
        let screen = self.screen;
        let bead = window.bead.clone();
        let mut send = None;
        match &mut window.view {
            DelegateView::Loading => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                    return None;
                }
            }
            DelegateView::Run(view) => {
                let keys = RunKeys {
                    bead,
                    takeover,
                    size: self.pane_size(),
                    screen,
                };
                if let Some(cmd) = run_key(view, key.code, keys) {
                    match cmd {
                        RunKey::Close => return None,
                        RunKey::NewRun if has_scope => {
                            self.open_coordinated(window.bead.as_deref(), cmds);
                            return self.overlay.take();
                        }
                        RunKey::NewRun => {}
                        RunKey::NoBead => self.flash(Level::Info, NO_BEAD),
                        RunKey::NoRecovery => self.flash(Level::Info, NO_RECOVERY),
                        RunKey::Cmd(cmd) => {
                            view.busy = true;
                            send = Some(cmd);
                        }
                    }
                }
            }
        }
        if let Some(cmd) = send {
            window.send(cmd, &mut self.delegate_requests, cmds);
        }
        Some(Overlay::Delegate(window))
    }
}

/// What a key of the run view does, when it does more than a change of
/// the view.
enum RunKey {
    Close,
    /// Opens the start window in place of an ended run.
    NewRun,
    /// The key needs a bead, and no bead is selected.
    NoBead,
    /// The run is a deliver run, which has no recovery.
    NoRecovery,
    Cmd(DelegateCmd),
}

/// The values that the keys of the run view use.
struct RunKeys {
    /// The bead of the selected row.
    bead: Option<String>,
    /// The bead that `m` takes over.
    takeover: Option<String>,
    /// The pane size of a new session.
    size: (u16, u16),
    screen: Rect,
}

/// The keys of the run view.
fn run_key(view: &mut RunView, code: KeyCode, keys: RunKeys) -> Option<RunKey> {
    let id = view.status.run.id.clone();
    if let Some(ask) = view.ask.take() {
        return match code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => Some(RunKey::Cmd(match ask {
                Ask::Handoff => DelegateCmd::Handoff(id),
                Ask::Takeover(bead) => DelegateCmd::Takeover { run: id, bead },
                Ask::Accept { text, .. } => DelegateCmd::Apply { run: id, text },
                Ask::Reject => DelegateCmd::Reject(id),
                Ask::Recover { plan, .. } => DelegateCmd::Recover {
                    plan,
                    size: keys.size,
                },
            })),
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {
                view.scroll = 0;
                None
            }
            _ => {
                view.ask = Some(ask);
                scroll_key(view, code, keys.screen);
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
                RunState::Paused => DelegateCmd::Resume(id),
                RunState::Active | RunState::HandedOff => DelegateCmd::Pause(id),
            }));
        }
        KeyCode::Char('a') if open && run.mode == RunMode::Plan => {
            return Some(RunKey::Cmd(DelegateCmd::Preview(id)));
        }
        KeyCode::Char('X') if open && run.mode == RunMode::Deliver => {
            view.ask = Some(Ask::Reject);
        }
        KeyCode::Char('H') if open => view.ask = Some(Ask::Handoff),
        KeyCode::Char('m') if open => view.ask = keys.takeover.map(Ask::Takeover),
        KeyCode::Char('c' | 't' | 'w' | 's') if open && run.mode == RunMode::Deliver => {
            return Some(RunKey::NoRecovery);
        }
        KeyCode::Tab if view.found.is_some() => {
            view.report = !view.report;
            view.scroll = 0;
        }
        KeyCode::Char('c') if open => {
            let request = RecoveryRequest::ReplaceCoordinator;
            return Some(RunKey::Cmd(DelegateCmd::PlanRecovery(request)));
        }
        KeyCode::Char(c @ ('t' | 'w' | 's')) if open && run.mode == RunMode::Implement => {
            let request = match c {
                't' => RecoveryRequest::Restart,
                'w' => RecoveryRequest::Adopt,
                _ => RecoveryRequest::Settle,
            };
            return Some(match keys.bead {
                Some(bead) => RunKey::Cmd(DelegateCmd::PlanRecovery(request(bead))),
                None => RunKey::NoBead,
            });
        }
        _ => scroll_key(view, code, keys.screen),
    }
    None
}

/// The scroll keys of the run view.
fn scroll_key(view: &mut RunView, code: KeyCode, screen: Rect) {
    let last = view.rows(screen).len().saturating_sub(1);
    view.scroll = scrolled(code, view.scroll, last);
}

/// The scroll position after the key `code`. `last` is the largest position.
pub(super) fn scrolled(code: KeyCode, scroll: usize, last: usize) -> usize {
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
