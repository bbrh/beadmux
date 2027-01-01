//! The report of a delegated run (ARCHITECTURE 8.21), which the runs open with
//! `c`: what is left of the run after a stop, and the repairs. The other
//! actions on the run are in the runs ([`super::runs`]).
//!
//! The repairs read the state again and ask before they act. The model tells
//! if the run has them ([`ActionKind::Recover`]).
//!
//! Each command has a number, and the window waits for the answer with the
//! number of its last command. Thus a late answer does not change another
//! window.

use beadmux_core::decisions::{clean_line, printable};
use beadmux_core::delegate::{Action, Reconciliation, RunMode, RunStatus};
use beadmux_core::runs::ActionKind;
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::{App, Cmd, Level, Overlay};
use crate::cli::runs::refusal_text;
use crate::delegate::DeliverOptions;
use crate::delegate::recovery::{
    NextStep, RecoveryPlan, RecoveryRequest, bead_steps, coordinator_steps, recovery_text, shown,
};
use crate::tui::app::start::RunsState;
use crate::tui::runs;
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

/// The message of a repair for a bead when no bead of the run has one.
pub const NO_BEAD: &str = "No bead of this run has a repair now.";

/// A command of the report, or of the start window.
#[derive(Debug, Clone, PartialEq)]
pub enum DelegateCmd {
    /// Reads this run, else the run of the project that is not ended or the
    /// newest one, and the `bd` actor of the operator.
    Open(Option<String>),
    /// Reads the state of this run again and checks the repair. It changes
    /// nothing.
    PlanRecovery {
        run: String,
        request: RecoveryRequest,
    },
    /// Does the repair that the operator confirmed. A new session gets the
    /// pane size `size`.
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
    /// The answer to `PlanRecovery`: the action is possible.
    RecoveryPlanned(Box<RecoveryPlan>),
    /// A command that only reads the run failed.
    ReadFailed(String),
    /// A confirmed recovery action failed, for example because the state
    /// changed after the question.
    RecoverFailed(String),
}

/// The question before a repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub plan: Box<RecoveryPlan>,
    /// The text of the plan.
    summary: Vec<String>,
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

    /// The lines that the window shows: what the repair does while its question
    /// is open, else the recovery summary or the report.
    pub fn shown(&self) -> &[String] {
        match &self.ask {
            Some(ask) => &ask.summary,
            None if self.shows_summary() => &self.summary,
            None => &self.lines,
        }
    }

    /// True while the window shows the recovery summary.
    fn shows_summary(&self) -> bool {
        self.found.is_some() && !self.report && self.ask.is_none()
    }

    /// The rows of [`RunView::shown`] on the screen `screen`.
    pub fn rows(&self, screen: Rect) -> Vec<Line<'static>> {
        wrapped(self.shown(), screen)
    }

    /// True when the run is not ended.
    pub fn is_open(&self) -> bool {
        self.status.run.is_open()
    }

    /// The beads of the run that have a repair, in the order of the summary.
    fn beads(&self) -> Vec<&str> {
        let found = self.found.iter().filter(|_| self.is_open());
        let reports = found.flat_map(|found| &found.beads);
        reports
            .filter(|report| report.actions.iter().any(|a| recovery_key(*a).is_some()))
            .map(|report| report.bead.as_str())
            .collect()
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

/// The report of a run.
#[derive(Debug, Clone)]
pub struct DelegateWindow {
    /// The id of the run. Each command names it.
    pub run: String,
    /// The bead of the repairs. `[` and `]` change it.
    pub bead: Option<String>,
    /// Why the run has no repair, if so.
    pub refusal: Option<String>,
    pub view: DelegateView,
    /// The number of the command whose answer the window waits for.
    waits: Option<u64>,
    /// The runs that opened the report. `Esc` goes back to them.
    back: Box<runs::Window>,
}

impl DelegateWindow {
    /// The recovery actions that the summary permits for the run and for the
    /// bead of the selected row.
    pub fn recovery_keys(&self) -> Vec<RecoveryKey> {
        let DelegateView::Run(view) = &self.view else {
            return Vec::new();
        };
        let found = view.found.as_ref().filter(|_| view.is_open());
        let Some(found) = found.filter(|_| self.refusal.is_none()) else {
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

    /// True when `[` and `]` go to another bead.
    pub fn has_other_bead(&self) -> bool {
        match &self.view {
            DelegateView::Run(view) => {
                let beads = view.beads();
                self.refusal.is_none()
                    && beads.iter().any(|bead| Some(*bead) != self.bead.as_deref())
            }
            DelegateView::Loading => false,
        }
    }

    /// Selects the next or the previous bead with a repair.
    fn change_bead(&mut self, forward: bool) {
        let DelegateView::Run(view) = &self.view else {
            return;
        };
        let beads = view.beads();
        let at = beads
            .iter()
            .position(|bead| Some(*bead) == self.bead.as_deref());
        let count = beads.len();
        let next = match at {
            _ if count == 0 => return,
            None => 0,
            Some(at) => (at + if forward { 1 } else { count - 1 }) % count,
        };
        self.bead = Some(beads[next].to_owned());
    }

    /// Shows the run `data`. A reload keeps the selection of `Tab`.
    fn show_run(&mut self, data: RunData) {
        let report = matches!(&self.view, DelegateView::Run(view) if view.report);
        let view = RunView::new(data, report);
        // When the operator came from no bead of the run, the first repair shows.
        let is_own = |bead: &String| view.status.run.beads.contains_key(bead);
        if !self.bead.as_ref().is_some_and(is_own) {
            self.bead = view.beads().first().map(|bead| (*bead).to_owned());
        }
        self.view = DelegateView::Run(Box::new(view));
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
        if view.ask.is_some() {
            return vec![("y", "confirm"), ("j k", "scroll"), ("n", "cancel")];
        }
        let mut hints = vec![("j k", "scroll"), ("r", "reload")];
        if view.found.is_some() {
            hints.push(("tab", if view.report { "summary" } else { "report" }));
        }
        // The window shows these actions too, so they can come last.
        let recovery = self.recovery_keys().into_iter();
        hints.extend(recovery.map(|action| (action.key, action.hint)));
        hints.extend(self.has_other_bead().then_some(("[ ]", "another bead")));
        hints.push(("esc", "back"));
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
    /// `O`: the details of the delegated run that is not ended, else the start
    /// window on `Coordinate`. With the setting `delegate.enabled = false`, the
    /// key shows a message and opens nothing.
    pub(super) fn open_delegate(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.project.delegate.enabled {
            self.flash(Level::Info, DELEGATE_OFF);
            return;
        }
        let found = self.runs.as_ref();
        if let Some(run) = found.and_then(runs::Found::open_team) {
            let id = run.id.clone();
            self.open_runs(Some(&id));
            self.used(Feature::DelegateShow);
            return;
        }
        if !self.require_tmux() {
            return;
        }
        let bead = self.selected_bead().map(|bead| bead.id.as_str().to_owned());
        if !self.open_coordinated(bead.as_deref(), cmds) {
            self.flash(Level::Info, NO_SCOPE);
        }
    }

    /// `c` in the runs: the report of the delegated run of `back`.
    pub(super) fn open_report(
        &mut self,
        back: Box<runs::Window>,
        bead: Option<String>,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let run = back.selected.clone().unwrap_or_default();
        let mut window = DelegateWindow {
            refusal: self.refusal(&run),
            bead,
            view: DelegateView::Loading,
            waits: None,
            back,
            run,
        };
        let open = DelegateCmd::Open(Some(window.run.clone()));
        window.send(open, &mut self.delegate_requests, cmds);
        Some(Overlay::Delegate(Box::new(window)))
    }

    /// Why the run `id` has no repair now, as the model tells it.
    fn refusal(&self, id: &str) -> Option<String> {
        let run = self.runs.as_ref().and_then(|found| found.run(id));
        let Some(run) = run else {
            return Some("This run is not in the list any more.".to_owned());
        };
        let other = run.action(ActionKind::Recover).err()?;
        Some(format!("Cannot {}.", refusal_text(&other)))
    }

    /// The runs changed: an open report asks the model again.
    pub(super) fn sync_report(&mut self) {
        let Some(Overlay::Delegate(window)) = &self.overlay else {
            return;
        };
        let refusal = self.refusal(&window.run);
        if let Some(Overlay::Delegate(window)) = &mut self.overlay {
            window.refusal = refusal;
        }
    }

    /// The notice of a delegated run that needs the operator, one time after
    /// the start. The model decides it.
    pub(super) fn notice_run(&mut self) {
        if std::mem::replace(&mut self.run_checked, true) || !self.project.delegate.enabled {
            return;
        }
        let found = self.runs.as_ref();
        let run = found.and_then(runs::Found::open_team);
        if let Some(run) = run.filter(|run| run.needs_attention()) {
            let text = format!("Press O: the delegated run {} needs you.", run.id);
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
            DelegateMsg::RecoverFailed(text) => {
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
            DelegateMsg::Opened { run, .. } | DelegateMsg::Done { run, .. } => {
                // The answer can be about another run only after an error.
                if let Some(run) = run.filter(|data| data.status.run.id == window.run) {
                    window.show_run(*run);
                }
            }
            DelegateMsg::RecoveryPlanned(plan) => {
                let summary = clean_lines(&plan.summary);
                window.ask(Ask { plan, summary });
            }
            DelegateMsg::RecoverFailed(_) => {
                // The summary is possibly not the state of the run now.
                if let DelegateView::Run(view) = &mut window.view {
                    view.busy = true;
                    let open = DelegateCmd::Open(Some(window.run.clone()));
                    window.send(open, &mut self.delegate_requests, cmds);
                }
            }
            DelegateMsg::ReadFailed(text) => {
                if matches!(window.view, DelegateView::Loading) {
                    let back = (*window.back).clone();
                    self.show_runs(back);
                }
                self.flash(Level::Error, text);
            }
        }
    }

    /// The keys of the report. `j` `k` scroll, `r` reads the run again, and `Tab`
    /// changes between the recovery summary and the report. `c` gives the run a
    /// new coordinator. `t` starts a worker again on the bead of the window,
    /// `w` records its worker and `s` settles its stopped step. Each repair asks
    /// first.
    pub(super) fn on_delegate_key(
        &mut self,
        mut window: Box<DelegateWindow>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let (screen, size) = (self.screen, self.pane_size());
        let run = window.run.clone();
        let is_close = matches!(key.code, KeyCode::Esc | KeyCode::Char('q'));
        let view = match &mut window.view {
            DelegateView::Run(view) => view,
            DelegateView::Loading if is_close => return self.back_to_runs(*window.back),
            DelegateView::Loading => return Some(Overlay::Delegate(window)),
        };
        let cmd = match (view.ask.take(), key.code) {
            (Some(ask), KeyCode::Char('y' | 'Y') | KeyCode::Enter) => {
                let plan = ask.plan;
                Some(DelegateCmd::Recover { plan, size })
            }
            (Some(_), KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc) => {
                view.scroll = 0;
                None
            }
            (Some(ask), code) => {
                view.ask = Some(ask);
                scroll_key(view, code, screen);
                None
            }
            (None, _) if is_close => return self.back_to_runs(*window.back),
            (None, KeyCode::Char('r')) if !view.busy => Some(DelegateCmd::Open(Some(run))),
            (None, KeyCode::Tab) if view.found.is_some() => {
                view.report = !view.report;
                view.scroll = 0;
                None
            }
            (None, KeyCode::Char(c @ ('c' | 't' | 'w' | 's'))) if !view.busy => {
                let is_plan = view.status.run.mode == RunMode::Plan;
                let request = match (c, window.bead.clone()) {
                    ('c', _) => Ok(RecoveryRequest::ReplaceCoordinator),
                    (_, None) => Err(NO_BEAD.to_owned()),
                    (_, Some(_)) if is_plan => Err(NO_BEAD.to_owned()),
                    ('t', Some(bead)) => Ok(RecoveryRequest::Restart(bead)),
                    ('w', Some(bead)) => Ok(RecoveryRequest::Adopt(bead)),
                    (_, Some(bead)) => Ok(RecoveryRequest::Settle(bead)),
                };
                match window.refusal.clone().map_or(request, Err) {
                    Ok(request) => Some(DelegateCmd::PlanRecovery { run, request }),
                    Err(text) => {
                        self.flash(Level::Info, clean_line(&text));
                        None
                    }
                }
            }
            (None, KeyCode::Char(c @ ('[' | ']'))) => {
                window.change_bead(c == ']');
                None
            }
            (None, code) => {
                scroll_key(view, code, screen);
                None
            }
        };
        if let Some(cmd) = cmd {
            if let DelegateView::Run(view) = &mut window.view {
                view.busy = true;
            }
            window.send(cmd, &mut self.delegate_requests, cmds);
        }
        Some(Overlay::Delegate(window))
    }

    fn back_to_runs(&mut self, window: runs::Window) -> Option<Overlay> {
        self.show_runs(window);
        self.overlay.take()
    }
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
