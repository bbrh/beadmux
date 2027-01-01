//! The uses of the features (ARCHITECTURE 8.34). [`update`] adds a use where
//! an action of the operator takes effect. It does no I/O: the main loop takes
//! the uses with [`App::take_uses`] and counts them.
//!
//! An action with a later result counts when its success comes. Such a result
//! can also come from the background, for example a reload, the queue or a
//! promotion. So it counts only when the operator asked for it: the message
//! names the feature ([`Msg::ActionUsed`]), or [`Uses`] knows the request.
//!
//! [`update`]: super::update

use std::collections::HashMap;

use beadmux_beads::{BeadId, BeadTree, NewBead, TreeState};
use beadmux_core::delegate::RunMode;
use beadmux_core::runtime::SessionView;
use beadmux_core::start::Request as Work;
use beadmux_core::usage::Feature;

use super::start::StartChoice;
use super::{App, BeadAction, Cmd, DelegateCmd, DelegateMsg, Overlay, PROJECT_ID};
use crate::delegate::recovery::RecoveryRequest;
use crate::tui::history::{Event, Request};
use crate::tui::mark::AgentMark;
use crate::tui::start::{Order, Request as Plan, Timing};

/// The uses that the main loop did not count yet, and the requests of the
/// operator without a result.
#[derive(Debug, Default)]
pub(super) struct Uses {
    /// The uses, in their order.
    done: Vec<Feature>,
    /// The starts of agents, by the row key of the new agent.
    starts: HashMap<BeadId, Start>,
    /// The number of the last start command.
    start_commands: u64,
    /// The features of the next successful resume, by the session name.
    resumes: HashMap<String, &'static [Feature]>,
    /// The new start uses a profile, until its command is there.
    profile: bool,
    /// The features of the commands of the Delegate window, by their number.
    delegate: HashMap<u64, &'static [Feature]>,
    /// The features of the accepted plans of the start window.
    plans: HashMap<u64, &'static [Feature]>,
    /// `R` waits for the beads.
    reload: bool,
    /// The number of the list request of a search in the history.
    search: Option<u64>,
    /// The query of the filter when the filter input opened.
    pub(super) old_query: String,
    /// The drag of the separator changed the width and has its use.
    pub(super) drag_counted: bool,
}

/// The start of an agent.
#[derive(Debug)]
struct Start {
    /// The number of its command. A start of some picked beads is one command
    /// and one use.
    command: u64,
    /// `None`: the directory of the new agent decides.
    feature: Option<Feature>,
    /// The start asks for a project session without its lock.
    unlock: bool,
    /// The start uses a named profile.
    profile: bool,
}

/// The features of the start of a run. `routes`: the run selects a profile for
/// each bead.
fn run_features(mode: RunMode, routes: bool) -> &'static [Feature] {
    match mode {
        RunMode::Plan => &[Feature::DelegatePlan],
        RunMode::Implement if routes => {
            &[Feature::DelegateImplement, Feature::DelegateRouteWorkers]
        }
        RunMode::Implement => &[Feature::DelegateImplement],
        RunMode::Deliver => &[Feature::DelegateDeliver],
    }
}

/// The features of the start of `order`. A workflow that starts now has none.
fn plan_features(order: &Order) -> &'static [Feature] {
    match &order.work {
        Work::Coordinated(run) => run_features(run.mode, run.route_workers),
        _ if order.timing == Timing::Queue => &[Feature::QueueAdd],
        Work::Agent(_) | Work::Workflow(_) => &[],
    }
}

/// The features of a command of the Delegate window. Empty: it only reads.
fn delegate_features(cmd: &DelegateCmd) -> &'static [Feature] {
    match cmd {
        DelegateCmd::Open | DelegateCmd::Preview(_) | DelegateCmd::PlanRecovery(_) => &[],
        DelegateCmd::Pause(_) => &[Feature::DelegatePause],
        DelegateCmd::Resume(_) => &[Feature::DelegateResume],
        DelegateCmd::Handoff(_) => &[Feature::DelegateHandoff],
        DelegateCmd::Takeover { .. } => &[Feature::DelegateTakeover],
        DelegateCmd::Apply { .. } => &[Feature::DelegateApply],
        DelegateCmd::Reject(_) => &[Feature::DelegateReject],
        DelegateCmd::Recover { plan, .. } => match plan.request() {
            RecoveryRequest::ReplaceCoordinator => &[Feature::DelegateReplaceCoordinator],
            RecoveryRequest::Restart(_) => &[Feature::DelegateRestart],
            RecoveryRequest::Adopt(_) => &[Feature::DelegateAdopt],
            RecoveryRequest::Settle(_) => &[Feature::DelegateSettle],
        },
    }
}

impl App {
    /// The uses since the last call.
    pub fn take_uses(&mut self) -> Vec<Feature> {
        std::mem::take(&mut self.uses.done)
    }

    /// Adds one use of `feature`.
    pub(in crate::tui) fn used(&mut self, feature: Feature) {
        self.uses.done.push(feature);
    }

    /// Remembers the requests in the new commands `cmds` whose results count.
    /// `next`: the commands come from the ready beads of `S`.
    pub(super) fn expect_uses(&mut self, cmds: &[Cmd], next: bool) {
        let profile = std::mem::take(&mut self.uses.profile);
        for cmd in cmds {
            match cmd {
                Cmd::StartAgent { bead, .. } => {
                    let feature = next.then_some(Feature::AgentStartNext);
                    self.expect_start([bead], feature, false, profile);
                }
                Cmd::StartAgents { beads, .. } => {
                    self.expect_start(beads.iter().map(|(id, _)| id), None, false, profile);
                }
                Cmd::StartReview { key, .. } => {
                    self.expect_start([key], Some(Feature::ReviewPullRequest), false, profile);
                }
                Cmd::StartProject { unlock, .. } => {
                    self.expect_start(
                        [&PROJECT_ID],
                        Some(Feature::AgentStartProject),
                        *unlock,
                        profile,
                    );
                }
                Cmd::ResumeAgent { name, .. } => {
                    self.uses
                        .resumes
                        .insert(name.clone(), &[Feature::SessionResume]);
                }
                Cmd::UnlockSession { name, .. } => {
                    // bdm stops and continues a live session only to unlock it.
                    let live = |view: &SessionView| view.session.name == *name && view.is_live();
                    let features: &[Feature] = if self.sessions.iter().any(live) {
                        &[Feature::SessionUnlock]
                    } else {
                        &[Feature::SessionResume, Feature::SessionUnlock]
                    };
                    self.uses.resumes.insert(name.clone(), features);
                }
                Cmd::Delegate(request, cmd) => {
                    let features = delegate_features(cmd);
                    if !features.is_empty() {
                        self.uses.delegate.insert(*request, features);
                    }
                }
                Cmd::Start(Plan::Start { id, order, .. }) => {
                    self.uses.plans.insert(*id, plan_features(order));
                }
                _ => {}
            }
        }
    }

    fn expect_start<'a>(
        &mut self,
        keys: impl IntoIterator<Item = &'a BeadId>,
        feature: Option<Feature>,
        unlock: bool,
        profile: bool,
    ) {
        self.uses.start_commands += 1;
        let command = self.uses.start_commands;
        for key in keys {
            let start = Start {
                command,
                feature,
                unlock,
                profile,
            };
            self.uses.starts.insert(key.clone(), start);
        }
    }

    /// The agent `view` of the row key `key` started or resumed. A failed
    /// request leaves its entry: the next request on the row or on the session
    /// replaces it.
    pub(super) fn used_start(&mut self, key: &BeadId, view: &SessionView) {
        if view.session.resumed_at.is_some() {
            let features = self.uses.resumes.remove(&view.session.name);
            self.uses.done.extend(features.unwrap_or_default());
            return;
        }
        let Some(start) = self.uses.starts.remove(key) else {
            return;
        };
        let other = |_: &BeadId, other: &mut Start| other.command != start.command;
        self.uses.starts.retain(other);
        self.used(match (start.feature, &view.session.worktree) {
            (Some(feature), _) => feature,
            (None, Some(_)) => Feature::AgentStart,
            (None, None) => Feature::AgentStartInRoot,
        });
        if start.profile {
            self.used(Feature::AgentStartProfile);
        }
        if start.unlock {
            self.used(Feature::SessionUnlock);
        }
    }

    /// The operator confirmed a start with `choice`. Call it before the
    /// command of the start.
    pub(super) fn expect_profile(&mut self, choice: &StartChoice) {
        self.uses.profile = choice.profile;
    }

    /// The start window shows an answer for a task. The later answers of the
    /// same window do not count.
    pub(super) fn used_recommendation(&mut self) {
        let Some(Overlay::StartForm(form)) = &mut self.overlay else {
            return;
        };
        let waits = form.task.as_ref().is_some_and(|task| !task.counted);
        if !waits || form.recommendation().is_none() {
            return;
        }
        if let Some(task) = &mut form.task {
            task.counted = true;
        }
        self.used(Feature::RoutingRecommend);
    }

    /// `R` asked for the data.
    pub(super) fn expect_reload(&mut self) {
        self.uses.reload = true;
    }

    /// A load of the beads ended.
    pub(super) fn used_reload(&mut self, loaded: bool) {
        if std::mem::take(&mut self.uses.reload) && loaded {
            self.used(Feature::ScreenReload);
        }
    }

    /// The change `action` of a bead or of the picked beads is complete.
    pub(super) fn used_bead_action(&mut self, action: &BeadAction) {
        self.used(match action {
            BeadAction::Claim(_) => Feature::BeadClaim,
            BeadAction::SetStatus(..) => Feature::BeadStatus,
            BeadAction::Close { .. } => Feature::BeadClose,
            BeadAction::Reopen(_) => Feature::BeadReopen,
            BeadAction::Edit { .. } => Feature::BeadEdit,
        });
        // The form writes only the promotion and the paths as metadata.
        if matches!(action, BeadAction::Edit { edit, .. } if !edit.metadata.is_empty()) {
            self.used(Feature::BeadPromotion);
        }
    }

    /// The form created `bead`.
    pub(super) fn used_create(&mut self, bead: &NewBead) {
        self.used(Feature::BeadCreate);
        if !bead.metadata.is_empty() {
            self.used(Feature::BeadPromotion);
        }
    }

    /// Enter in the filter input keeps the query. An empty query and the old
    /// query do not count.
    pub(super) fn used_filter(&mut self) {
        let query = self.filter.query.trim();
        if !query.is_empty() && query != self.uses.old_query.trim() {
            self.used(Feature::TreeFilter);
        }
    }

    /// Enter or a click gave the live focus, if the agent or the terminal
    /// could get it. `Alt-Tab` and a new terminal give it without this use.
    pub(super) fn used_focus(&mut self) {
        if self.focus.is_some() {
            self.used(Feature::SessionFocus);
        }
    }

    /// Changes the state of the tree with `change`, and adds the use of
    /// `feature` when a bead collapsed or expanded. While a filter narrows the
    /// tree, the tree shows all matches, so nothing collapses.
    pub(super) fn fold(
        &mut self,
        feature: Feature,
        change: impl FnOnce(&mut TreeState, &BeadTree<AgentMark>),
    ) {
        let Some(tree) = &self.tree else {
            return;
        };
        let folds = |state: &TreeState| -> Vec<bool> {
            tree.beads()
                .map(|bead| state.is_expanded(&bead.id))
                .collect()
        };
        let before = folds(&self.tree_state);
        change(&mut self.tree_state, tree);
        if !tree.filter().is_narrowing() && folds(&self.tree_state) != before {
            self.used(feature);
        }
    }

    /// Gives the focus to the Activity panel: Enter, or a click on the row
    /// `click` of the screen.
    pub(super) fn open_activity(&mut self, click: Option<u16>) {
        let had_focus = self.activity.focus;
        self.highlight_activity(click);
        if self.activity.focus && !had_focus {
            self.used(Feature::ActivityOpen);
        }
    }

    /// As [`App::open_activity`], for the Deployments panel. `click` is a
    /// column and a row of the screen.
    pub(super) fn open_deployments(&mut self, click: Option<(u16, u16)>) {
        let had_focus = self.deployments.focus;
        self.highlight_deployment(click);
        if self.deployments.focus && !had_focus {
            self.used(Feature::DeploymentsOpen);
        }
    }

    /// As [`App::open_activity`], for the Queue panel.
    pub(super) fn focus_queue(&mut self, click: Option<u16>) {
        let had_focus = self.queue.focus;
        self.highlight_queue(click);
        if self.queue.focus && !had_focus {
            self.used(Feature::QueueList);
        }
    }

    /// The answer `msg` to the command `request` of the Delegate window. The
    /// window can be closed.
    pub(super) fn used_delegate(&mut self, request: u64, msg: &DelegateMsg) {
        let features = self.uses.delegate.remove(&request);
        if let (Some(features), DelegateMsg::Done { .. }) = (features, msg) {
            self.uses.done.extend(features);
        }
    }

    /// The start of the accepted plan `id` ended.
    pub(super) fn used_plan(&mut self, id: u64, started: bool) {
        let features = self.uses.plans.remove(&id).unwrap_or_default();
        if started {
            self.uses.done.extend(features);
        }
    }

    /// The browser of the history opened, and `requests` are its first
    /// requests. With the history off, it has none.
    pub(super) fn used_history(&mut self, requests: &[Request]) {
        self.uses.search = None;
        if !requests.is_empty() {
            self.used(Feature::HistoryOpen);
        }
    }

    /// The new `requests` of the browser of the history. `search`: Enter in
    /// the search input made them. A filter that changes during a search
    /// starts the search again with a new number.
    pub(super) fn expect_search(&mut self, requests: &[Request], search: bool) {
        for request in requests {
            if let Request::List { seq, query, .. } = request {
                let wanted = query.is_some() && (search || self.uses.search.is_some());
                self.uses.search = wanted.then_some(*seq);
            }
        }
    }

    /// The answer `event` for the browser of the history.
    pub(super) fn used_history_event(&mut self, event: &Event) {
        match event {
            Event::Listed { seq, result } if self.uses.search == Some(*seq) => {
                self.uses.search = None;
                if result.is_ok() {
                    self.used(Feature::HistorySearch);
                }
            }
            Event::Shared { result: Ok(()), .. } => self.used(Feature::HistoryShare),
            _ => {}
        }
    }
}
