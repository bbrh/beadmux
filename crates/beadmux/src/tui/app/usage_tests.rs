//! The uses of the features (ARCHITECTURE 8.34): the policy of each key and
//! mouse action, and what counts as one use.

use std::collections::BTreeSet;

use beadmux_beads::fake::bead;
use beadmux_core::capacity::Report;
use beadmux_core::delegate::{RunMode, RunState};
use beadmux_core::deployments::{DeploymentState, Environment};
use beadmux_core::diff::split;
use beadmux_core::expected::SessionPaths;
use beadmux_core::history::{Author, Conversation, Entry, Link, Loaded, Place, Provider};
use beadmux_core::queue::{Adder, QueueEntry, QueueRecord};
use beadmux_core::routing::RoutingMode;
use beadmux_core::start::{CoordinatedRequest, Preview, Request as Work};
use beadmux_core::usage::Policy;
use beadmux_core::{LockState, Review, WorktreeCounts};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::capacity::tests::full;
use crate::delegate::fixtures::{
    deliver_options, deliver_plan, deliver_status, implement_status, plan_status, reconciliation,
    recovery_plan,
};
use crate::recommend::tests::{fix_routing, one_free};
use crate::tui::decisions::fixture;
use crate::tui::history::{Browser, Event, ListEnd, Request, Row, Setting};
use crate::tui::keymap::{
    CAPACITY_HINTS, DECISIONS_HINTS, EVERYDAY, EXIT_KEY as EXIT, FULL_SCREEN_KEY as FULL, MORE,
    START_TASK_HINTS, When,
};
use crate::tui::queue;
use crate::tui::runs::{self, Plan as Accepted, PlanWork, TeamChange};
use crate::tui::start::{Event as Planned, Order, Request as Plan, Timing};
use crate::tui::testutil::{
    self, beads, clock, ctrl, extra_session, key, loaded, session, with_deliver_run, with_queue,
    with_team_run,
};
use Feature::*;

const fn counts(features: &'static [Feature]) -> Policy {
    Policy::Counts(features)
}

const MOVE: Policy = Policy::NotCounted("It only moves the selection or the text.");
const BACK: Policy = Policy::NotCounted("It only goes back, or cancels.");

/// The policy of each row of the help, by its group, its keys and its
/// condition. A key that opens a window has the features of the window.
const KEYS: &[(&str, &str, When, Policy)] = &[
    (
        "The selected work",
        "t",
        When::StartWindow,
        counts(&[
            AgentStart,
            AgentStartInRoot,
            AgentStartProject,
            AgentStartProfile,
            RoutingRecommend,
            RoutingAccept,
            SessionUnlock,
            TerminalStart,
        ]),
    ),
    (
        "The selected work",
        "⏎",
        When::Pane,
        counts(&[SessionFocus]),
    ),
    ("The selected work", EXIT, When::Pane, BACK),
    (
        "The selected work",
        "tab",
        When::Views,
        counts(&[ScreenPanelView]),
    ),
    ("The selected work", "x", When::Pane, counts(&[SessionStop])),
    (
        "The selected work",
        "r",
        When::Exited,
        counts(&[SessionResume]),
    ),
    (
        "The selected work",
        "u",
        When::PullRequest,
        counts(&[PullRequestOpen]),
    ),
    (
        "The selected work",
        "D",
        When::Exited,
        counts(&[SessionRemove]),
    ),
    (
        "The selected work",
        "C",
        When::OpenBead,
        counts(&[BeadClose]),
    ),
    (
        "Runs",
        "W",
        When::Always,
        Policy::NotCounted("It only opens the runs."),
    ),
    ("Runs", "i", When::Always, counts(&[DecisionsOpen])),
    ("Beads", "j k  ↓ ↑", When::Always, MOVE),
    ("Beads", "h l  ← →", When::Bead, counts(&[TreeExpand])),
    ("Beads", "/", When::Always, counts(&[TreeFilter])),
    (
        "Beads",
        "+",
        When::Always,
        counts(&[BeadCreate, BeadPromotion]),
    ),
    ("Beads", "e", When::Bead, counts(&[BeadEdit, BeadPromotion])),
    ("bdm", "?", When::Always, counts(&[ScreenHelp])),
    ("bdm", "q", When::Always, BACK),
    ("Secondary views", "Q", When::Always, counts(&[QueueList])),
    (
        "Secondary views",
        "O",
        When::Tmux,
        counts(&[
            DelegateShow,
            DelegatePlan,
            DelegateImplement,
            DelegateRouteWorkers,
            DelegateDeliver,
        ]),
    ),
    (
        "Secondary views",
        "V",
        When::Always,
        Policy::NotCounted("Courses have no counter yet."),
    ),
    ("Secondary views", "B", When::Always, counts(&[HistoryOpen])),
    (
        "Secondary views",
        "%",
        When::Always,
        counts(&[MachineCapacity]),
    ),
    ("Secondary views", "d", When::Diff, counts(&[DiffShow])),
    (
        "More for agents",
        "w",
        When::Start,
        counts(&[AgentStartInRoot, AgentStartProject]),
    ),
    (
        "More for agents",
        "S",
        When::Tmux,
        counts(&[AgentStartNext]),
    ),
    (
        "More for agents",
        "P",
        When::Tmux,
        counts(&[AgentStartProject]),
    ),
    (
        "More for agents",
        "T",
        When::Tmux,
        counts(&[TerminalStart, TerminalWindow]),
    ),
    (
        "More for agents",
        "n N",
        When::Waiting,
        counts(&[TreeWaitingAgent]),
    ),
    (
        "More for agents",
        "[ ]",
        When::TwoAgents,
        counts(&[TreeNextAgent]),
    ),
    ("More for agents", "f", When::Pane, counts(&[SessionAttach])),
    (
        "More for agents",
        "E",
        When::Rename,
        counts(&[SessionRename]),
    ),
    (
        "More for agents",
        "U",
        When::Unlock,
        counts(&[SessionUnlock, SessionResume]),
    ),
    ("More for agents", "F", When::RootPull, counts(&[RootPull])),
    (
        "More for agents",
        "p",
        When::Paths,
        counts(&[PathsShow, PathsAccept]),
    ),
    (
        "More for agents",
        "Y",
        When::Always,
        counts(&[SessionCopyPath]),
    ),
    (
        "More for beads",
        "space",
        When::BeadRow,
        counts(&[BeadPick]),
    ),
    ("More for beads", "esc", When::Picked, BACK),
    ("More for beads", "c", When::OpenBead, counts(&[BeadClaim])),
    ("More for beads", "m", When::OpenBead, counts(&[BeadStatus])),
    (
        "More for beads",
        "o",
        When::ClosedBead,
        counts(&[BeadReopen]),
    ),
    (
        "More for beads",
        "y",
        When::BeadOrPicked,
        counts(&[BeadCopyId]),
    ),
    ("More for beads", "R", When::Always, counts(&[ScreenReload])),
    (
        "Pull requests",
        "M",
        When::PrList,
        counts(&[PullRequestScope]),
    ),
    (
        "Pull requests",
        "h l  space",
        When::PrSection,
        counts(&[PullRequestSection]),
    ),
    (
        "Pull requests",
        "t",
        When::Review,
        counts(&[ReviewPullRequest]),
    ),
    ("Move and view", "J K  ⇧↓ ⇧↑", When::Always, MOVE),
    ("Move and view", "g G", When::Always, MOVE),
    (
        "Move and view",
        "⌥0",
        When::Always,
        counts(&[TreeNumberKeys]),
    ),
    (
        "Move and view",
        "⌥1-⌥9",
        When::Always,
        counts(&[TreeNumberKeys]),
    ),
    (
        "Move and view",
        "H L  ⇧← ⇧→",
        When::Always,
        counts(&[TreeExpandAll]),
    ),
    (
        "Move and view",
        "⌥tab",
        When::LastPane,
        counts(&[TreeLastPane]),
    ),
    ("Move and view", "a", When::Always, counts(&[TreeClosed])),
    ("Move and view", "A", When::Always, counts(&[TreeWithAgent])),
    ("Move and view", "s", When::Always, counts(&[TreeSort])),
    (
        "Move and view",
        "< >",
        When::Wide,
        counts(&[ScreenPanelWidth]),
    ),
    (
        "Move and view",
        FULL,
        When::FullScreen,
        counts(&[ScreenFull]),
    ),
    ("Move and view", "PgUp PgDn", When::Always, MOVE),
    ("Move and view", "^u ^d", When::Always, MOVE),
    ("Move and view", "esc", When::Always, BACK),
    ("Move and view", "^g", When::Always, counts(&[BeadEditor])),
    ("Move and view", "^c", When::Always, BACK),
    ("In the runs", "⏎", When::Always, MOVE),
    (
        "In the runs",
        "a",
        When::Always,
        counts(&[DelegateApply, QueueApprove]),
    ),
    (
        "In the runs",
        "p r",
        When::Always,
        counts(&[
            DelegatePause,
            DelegateResume,
            QueuePause,
            QueueResume,
            SessionResume,
        ]),
    ),
    (
        "In the runs",
        "R",
        When::Always,
        Policy::NotCounted("Courses have no counter yet."),
    ),
    (
        "In the runs",
        "T",
        When::Always,
        counts(&[DelegateHandoff, DelegateReject, DelegateTakeover]),
    ),
    (
        "In the runs",
        "x",
        When::Always,
        counts(&[QueueRemove, SessionStop]),
    ),
    ("In the runs", "D", When::Always, counts(&[SessionRemove])),
    (
        "In the runs",
        "c",
        When::Always,
        Policy::NotCounted("The show of the run counts, and not each part of it."),
    ),
    (
        "In the runs",
        "e",
        When::Always,
        Policy::NotCounted("Courses have no counter yet."),
    ),
    ("In the runs", "s f", When::Always, counts(&[SessionAttach])),
    (
        "In the runs",
        "J K  ⇧↓ ⇧↑",
        When::Always,
        counts(&[QueueMove]),
    ),
    (
        "In the runs",
        "P",
        When::Always,
        counts(&[QueuePause, QueueResume]),
    ),
    ("In the runs", "+", When::Always, counts(&[QueueAdd])),
    ("In the runs", "b", When::Always, counts(&[QueueSource])),
    ("In the runs", "i", When::Always, counts(&[DecisionsOpen])),
    ("In the runs", "← →", When::Always, MOVE),
    ("In the runs", "tab", When::Always, MOVE),
    (
        "In the report of a coordinated run",
        "tab",
        When::Tmux,
        Policy::NotCounted("The show of the run counts, and not each part of it."),
    ),
    (
        "In the report of a coordinated run",
        "c",
        When::Tmux,
        counts(&[DelegateReplaceCoordinator]),
    ),
    (
        "In the report of a coordinated run",
        "t",
        When::Tmux,
        counts(&[DelegateRestart]),
    ),
    (
        "In the report of a coordinated run",
        "w",
        When::Tmux,
        counts(&[DelegateAdopt]),
    ),
    (
        "In the report of a coordinated run",
        "s",
        When::Tmux,
        counts(&[DelegateSettle]),
    ),
    ("In the diff", "j k  ↓ ↑", When::DiffOpen, MOVE),
    ("In the diff", "g G", When::DiffOpen, MOVE),
    ("In the diff", "[ ]", When::DiffOpen, counts(&[DiffFile])),
    ("In the diff", "d  esc", When::DiffOpen, BACK),
    ("Activity", "⏎", When::ActivityRow, counts(&[ActivityOpen])),
    ("Activity", "j k  ↓ ↑", When::ActivityFocus, MOVE),
    (
        "Activity",
        "⏎",
        When::ActivityFocus,
        counts(&[ActivitySelect]),
    ),
    ("Activity", "v", When::Activity, counts(&[ActivityView])),
    ("Activity", "[ ]", When::Activity, counts(&[ActivityPeriod])),
    ("Activity", "esc", When::ActivityFocus, BACK),
    ("Activity", EXIT, When::ActivityFocus, BACK),
    ("Queue", "⏎", When::QueueRow, counts(&[QueueList])),
    (
        "Deployments",
        "⏎",
        When::DeploymentsRow,
        counts(&[DeploymentsOpen]),
    ),
    ("Deployments", "j k  ↓ ↑", When::DeploymentsFocus, MOVE),
    (
        "Deployments",
        "h l  space",
        When::DeploymentsFocus,
        counts(&[DeploymentsSection]),
    ),
    (
        "Deployments",
        "⏎",
        When::DeploymentsHeading,
        counts(&[DeploymentsSection]),
    ),
    (
        "Deployments",
        "⏎",
        When::DeploymentsItem,
        counts(&[DeploymentsSelect]),
    ),
    (
        "Deployments",
        "y",
        When::DeploymentsItem,
        counts(&[DeploymentsCopyUrl]),
    ),
    (
        "Deployments",
        "Y",
        When::DeploymentsItem,
        counts(&[DeploymentsCopyUrl]),
    ),
    ("Deployments", "esc", When::DeploymentsFocus, BACK),
    ("Deployments", EXIT, When::DeploymentsFocus, BACK),
];

const LOADS: Policy = Policy::NotCounted("The show of the window counts, and not a new load.");
const TEXT: Policy = Policy::NotCounted("It only opens an input. The words never count.");

/// The policy of each key in the hints of the decision inbox.
const INBOX: &[(&str, Policy)] = &[
    ("1-9", counts(&[DecisionsAnswer])),
    ("a", counts(&[DecisionsAnswer])),
    ("d", counts(&[DecisionsDefer])),
    ("u", counts(&[DecisionsResume])),
    ("x", counts(&[DecisionsReject])),
    ("t", counts(&[DecisionsTakeOver])),
    ("⏎", counts(&[DecisionsSource])),
    ("esc", BACK),
    ("s", counts(&[DecisionsSource])),
    ("tab", MOVE),
    ("j k", MOVE),
    ("PgUp PgDn", MOVE),
    ("R", LOADS),
];

/// The policy of each key in the hints of the list of the history.
const HISTORY: &[(&str, Policy)] = &[
    ("⏎", counts(&[HistoryShow, HistorySearch, HistoryShare])),
    ("/", TEXT),
    ("p", counts(&[HistoryFilter])),
    ("b", counts(&[HistoryFilter])),
    ("d", counts(&[HistoryFilter])),
    ("r", LOADS),
    ("esc", BACK),
];

/// The policy of each key in the hints of the Capacity window.
const CAPACITY: &[(&str, Policy)] = &[("j k", MOVE), ("PgUp PgDn", MOVE), ("esc", BACK)];

/// The policy of each key in the hints of the task in the start window.
const START_TASK: &[(&str, Policy)] = &[
    ("←→", counts(&[RoutingRecommend])),
    ("a", counts(&[RoutingAccept])),
    ("tab ↑↓", MOVE),
    (
        "⏎",
        counts(&[
            AgentStart,
            AgentStartInRoot,
            AgentStartProject,
            AgentStartProfile,
            ReviewPullRequest,
            SessionUnlock,
        ]),
    ),
    ("esc", BACK),
];

/// The policy of a left click on `target`. A new target does not compile
/// without a policy.
fn click_policy(target: &Target) -> Policy {
    match target {
        Target::ProjectTitle
        | Target::ProjectSession(_)
        | Target::ProjectStart
        | Target::Activity
        | Target::Queue
        | Target::Deployments
        | Target::Session { .. }
        | Target::Terminal { .. }
        | Target::Pr { .. }
        | Target::PrTitle { arrow: false }
        | Target::Bead { arrow: false, .. } => MOVE,
        Target::PrTitle { arrow: true } => counts(&[PullRequestSection]),
        Target::Bead { arrow: true, .. } => counts(&[TreeExpand]),
        Target::Tab(_) => counts(&[ScreenPanelView]),
        Target::Separator => counts(&[ScreenPanelWidth]),
        Target::Panel(Panel::Right) => {
            counts(&[SessionFocus, ActivityOpen, QueueList, DeploymentsOpen])
        }
        Target::Panel(Panel::Tree) | Target::Outside => {
            Policy::NotCounted("The click has no effect.")
        }
    }
}

/// The features without a key: the start of the TUI, and a drag over a text.
const OTHER_ROUTES: &[Feature] = &[ScreenOpen, ScreenCopyText];

/// The features that only a command can use.
const ONLY_COMMANDS: &[Feature] = &[
    ReviewBranch,
    SessionList,
    SessionSend,
    SessionWait,
    SessionResult,
    WorkPromote,
    PullRequestList,
    DecisionsWithdraw,
    HistoryStatus,
    DelegateRelease,
    DelegateProposal,
    DelegateStep,
    MachineSlots,
    MachineHeavy,
    MachineResources,
    BeadCounts,
    MachineDoctor,
];

/// The features of the policies of the TUI.
fn tui_features() -> BTreeSet<Feature> {
    let keys = KEYS.iter().map(|(.., policy)| policy);
    let windows = [INBOX, HISTORY, CAPACITY, START_TASK];
    let windows = windows.into_iter().flatten().map(|(_, policy)| policy);
    let mut all: BTreeSet<Feature> = OTHER_ROUTES.iter().copied().collect();
    for policy in keys.chain(windows) {
        if let Policy::Counts(features) = policy {
            all.extend(*features);
        }
    }
    all
}

/// A row of the help: its group, its keys and its condition.
type HelpRow = (&'static str, &'static str, When);

fn help_rows() -> Vec<HelpRow> {
    let mut help = Vec::new();
    for (group, rows) in EVERYDAY.iter().chain(MORE) {
        help.extend(rows.iter().map(|(keys, _, when)| (*group, *keys, *when)));
    }
    help
}

fn policy_rows() -> Vec<HelpRow> {
    KEYS.iter().map(|(g, k, w, _)| (*g, *k, *w)).collect()
}

/// The rows of `help` without a policy.
fn without_policy(help: &[HelpRow]) -> Vec<HelpRow> {
    let policies = policy_rows();
    let new = help.iter().filter(|row| !policies.contains(row));
    new.copied().collect()
}

#[test]
fn the_audit_finds_a_new_key() {
    let mut help = help_rows();
    // A new key, and a known key with a new condition.
    let new = [("Agents", "Z", When::Always), ("Beads", "c", When::Always)];
    help.extend(new);
    assert_eq!(without_policy(&help), new);
}

#[test]
fn each_key_of_the_help_and_of_the_windows_has_a_policy() {
    let (help, policies) = (help_rows(), policy_rows());
    let new = without_policy(&help);
    assert!(new.is_empty(), "these keys have no policy in KEYS: {new:?}");
    assert_eq!(
        policies, help,
        "KEYS has the rows of the help, in its order"
    );

    let keys = |hints: &[(&'static str, &str)]| -> Vec<&str> {
        hints.iter().map(|(keys, _)| *keys).collect()
    };
    let known = |policies: &[(&'static str, Policy)]| -> Vec<&str> {
        policies.iter().map(|(keys, _)| *keys).collect()
    };
    assert_eq!(known(INBOX), keys(DECISIONS_HINTS));
    assert_eq!(known(HISTORY), keys(Browser::default().hints()));
    assert_eq!(known(CAPACITY), keys(CAPACITY_HINTS));
    assert_eq!(known(START_TASK), keys(START_TASK_HINTS));
}

#[test]
fn each_feature_is_for_the_tui_or_only_for_the_commands() {
    let tui = tui_features();
    for feature in Feature::ALL {
        let command = ONLY_COMMANDS.contains(feature);
        assert_ne!(tui.contains(feature), command, "{}", feature.id());
    }
    let targets = [
        Target::PrTitle { arrow: true },
        Target::Bead {
            id: BeadId::from("x"),
            arrow: true,
        },
        Target::Tab(PanelView::Agent),
        Target::Separator,
        Target::Panel(Panel::Right),
    ];
    for target in targets {
        let Policy::Counts(features) = click_policy(&target) else {
            panic!("{target:?}");
        };
        // A click has the feature of the equivalent key.
        assert!(features.iter().all(|f| tui.contains(f)), "{target:?}");
    }
}

/// The TUI with an executor that answers each command at once.
struct Tui {
    app: App,
    /// The executor answers with errors.
    fails: bool,
    /// The number of the last new session.
    started: u32,
    ready: Vec<Bead>,
    records: Vec<Inspection>,
    /// The run of the project.
    run: Option<RunData>,
    /// All uses.
    seen: BTreeSet<Feature>,
}

const FAILED: &str = "The executor failed.";

impl Tui {
    fn new(app: App) -> Self {
        Self {
            app,
            fails: false,
            started: 1,
            ready: Vec::new(),
            records: Vec::new(),
            run: None,
            seen: BTreeSet::new(),
        }
    }

    fn send(&mut self, msg: Msg) {
        let mut queue: VecDeque<Cmd> = update(&mut self.app, msg).into();
        while let Some(cmd) = queue.pop_front() {
            for msg in self.answers(cmd) {
                queue.extend(update(&mut self.app, msg));
            }
        }
    }

    fn keys(&mut self, keys: &str) {
        for c in keys.chars() {
            self.send(key(KeyCode::Char(c)));
        }
    }

    fn enter(&mut self) {
        self.send(key(KeyCode::Enter));
    }

    fn esc(&mut self) {
        self.send(key(KeyCode::Esc));
    }

    fn alt(&mut self, code: KeyCode) {
        self.send(Msg::Key(KeyEvent::new(code, KeyModifiers::ALT)));
    }

    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
        self.send(Msg::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn click(&mut self, at: (u16, u16)) {
        self.mouse(MouseEventKind::Down(MouseButton::Left), at);
    }

    fn drag(&mut self, at: (u16, u16)) {
        self.mouse(MouseEventKind::Drag(MouseButton::Left), at);
    }

    fn release(&mut self, at: (u16, u16)) {
        self.mouse(MouseEventKind::Up(MouseButton::Left), at);
    }

    /// The first position of `text` on the screen in `area`.
    fn locate(&self, text: &str, area: Rect) -> (u16, u16) {
        let backend = TestBackend::new(self.app.screen.width, self.app.screen.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                view::render(&self.app, frame);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let end = area.right().min(x + 40);
                let row: String = (x..end).map(|x| buffer[(x, y)].symbol()).collect();
                if row.starts_with(text) {
                    return (x, y);
                }
            }
        }
        panic!("{text} is not on the screen");
    }

    /// Selects a bead without the number keys.
    fn select(&mut self, id: &str) {
        testutil::select(&mut self.app, id);
    }

    fn sessions(&mut self, list: Vec<SessionView>) {
        self.send(Msg::Sessions(Arc::new(list)));
    }

    /// Checks the uses since the last check.
    #[track_caller]
    fn used(&mut self, features: &[Feature]) {
        let uses = self.app.take_uses();
        assert_eq!(uses, features);
        self.seen.extend(uses);
    }

    fn result<T>(&self, value: T) -> Result<T, String> {
        if self.fails {
            Err(FAILED.to_owned())
        } else {
            Ok(value)
        }
    }

    /// As the executor: only a success names the feature.
    fn done(&self, feature: Feature) -> Vec<Msg> {
        vec![match self.result(()) {
            Ok(()) => Msg::ActionUsed(feature, "Done.".to_owned()),
            Err(error) => Msg::ActionFailed(error),
        }]
    }

    fn started(&mut self, bead: &BeadId, options: &StartOptions) -> Msg {
        self.started += 1;
        let mut view = extra_session(bead.as_str(), AgentStatus::Idle, self.started);
        if options.worktree == Some(false) {
            view.session.worktree = None;
        }
        agent_started(view)
    }

    fn start_failed(bead: &BeadId) -> Msg {
        Msg::AgentFailed {
            bead: bead.clone(),
            error: FAILED.to_owned(),
        }
    }

    fn resumed(&self, name: &str) -> Vec<Msg> {
        if self.fails {
            return vec![Msg::ActionFailed(FAILED.to_owned())];
        }
        let sessions = &self.app.sessions;
        let mut view = sessions
            .iter()
            .find(|view| view.session.name == name)
            .unwrap()
            .clone();
        view.status = AgentStatus::Idle;
        view.session.resumed_at = Some(clock());
        vec![agent_started(view)]
    }

    fn answers(&mut self, cmd: Cmd) -> Vec<Msg> {
        match cmd {
            Cmd::ReloadBeads => vec![Msg::BeadsLoaded(if self.fails {
                Err(BeadsError::NotFound(BeadId::from("x")))
            } else {
                Ok(beads())
            })],
            Cmd::StartAgent { bead, .. } if self.fails => vec![Self::start_failed(&bead)],
            Cmd::StartAgent { bead, options, .. } => vec![self.started(&bead, &options)],
            Cmd::StartAgents { beads, options, .. } => {
                // The first start fails.
                let mut answers: Vec<Msg> = beads[1..]
                    .iter()
                    .map(|(bead, _)| self.started(bead, &options))
                    .collect();
                let failures = vec![(beads[0].0.clone(), FAILED.to_owned())];
                answers.push(Msg::AgentsFailed { failures });
                answers
            }
            Cmd::StartReview { key, .. } if self.fails => vec![Self::start_failed(&key)],
            Cmd::StartReview { review, .. } => {
                let mut view = extra_session("", AgentStatus::Idle, 9);
                view.session.name = format!("bdm-pr{}-demo", review.number);
                view.session.review = Some(Review {
                    number: review.number,
                    url: String::new(),
                    head_oid: review.head_oid,
                });
                vec![agent_started(view)]
            }
            Cmd::StartProject { .. } if self.fails => vec![Self::start_failed(&PROJECT_ID)],
            Cmd::StartProject { .. } => vec![agent_started(project(AgentStatus::Idle))],
            Cmd::ResumeAgent { name, .. } | Cmd::UnlockSession { name, .. } => self.resumed(&name),
            Cmd::ApproveRootPull(_) | Cmd::RefuseRootPull(_) => self.done(RootPull),
            Cmd::StopAgent(_) | Cmd::StopTerminal(_) => self.done(SessionStop),
            Cmd::ForgetSession(_) => self.done(SessionRemove),
            Cmd::Attach(_) => self.done(SessionAttach),
            Cmd::OpenWindow { .. } => self.done(TerminalWindow),
            Cmd::Rename { .. } => self.done(SessionRename),
            Cmd::AcceptPaths { .. } => self.done(PathsAccept),
            Cmd::Copy { feature, .. } => self.done(feature),
            Cmd::RemoveWorktree { name, .. } => {
                let removed = RemovedWorktree {
                    worktree: Worktree {
                        path: PathBuf::from("/work/x"),
                        branch: "bead/x".to_owned(),
                        chosen: false,
                    },
                    branch: beadmux_core::runtime::BranchOutcome::Kept,
                    terminals: 0,
                };
                let result = self.result(removed);
                vec![Msg::WorktreeRemoved { name, result }]
            }
            Cmd::OpenEditor { target, .. } => {
                let result = if self.fails {
                    EditResult::Failed(FAILED.to_owned())
                } else {
                    EditResult::Text("A text from the editor.\n".to_owned())
                };
                vec![Msg::EditorClosed { target, result }]
            }
            Cmd::Bead(action) => vec![Msg::BeadActionDone(action, self.result(()))],
            Cmd::CreateBead(bead) => {
                vec![Msg::BeadCreated(
                    bead,
                    self.result(BeadId::from("bdtest-new")),
                )]
            }
            Cmd::LoadReady => vec![Msg::ReadyLoaded(Ok(self.ready.clone()))],
            Cmd::LoadTerminalDirs => vec![Msg::TerminalDirs {
                dirs: testutil::terminal_dirs(),
                error: None,
            }],
            Cmd::StartTerminal { .. } if self.fails => vec![Msg::ActionFailed(FAILED.to_owned())],
            Cmd::StartTerminal { .. } => {
                let dir = "/home/test/demo";
                let view = testutil::terminal("bdmsh-demo-1", None, dir, "zsh", 9);
                vec![Msg::TerminalStarted(view)]
            }
            Cmd::LoadPrBases {
                bead, name, branch, ..
            } => {
                let main = BaseBranch {
                    name: "main".to_owned(),
                    local: true,
                    remote: true,
                };
                vec![Msg::PrBases {
                    bead,
                    name,
                    branch,
                    result: Ok(vec![main]),
                }]
            }
            Cmd::OpenPullRequest { bead, branch, .. } => {
                let done = pull_request::Done {
                    opened: beadmux_core::pull_request::Opened {
                        url: "https://example.test/pull/7".to_owned(),
                        created: true,
                        commits: 1,
                    },
                    comment: CommentOutcome::Added,
                };
                vec![Msg::PullRequestDone {
                    bead,
                    branch,
                    result: self.result(done),
                }]
            }
            Cmd::LoadDecisions => vec![Msg::DecisionsLoaded(Ok(self.records.clone()))],
            Cmd::Decision(action) => vec![Msg::DecisionDone {
                feature: action.feature(),
                result: self.result("Done.".to_owned()),
            }],
            Cmd::Delegate(request, cmd) => vec![Msg::Delegate(request, self.delegated(cmd))],
            Cmd::Start(Plan::Preview { id, .. }) => {
                let plan = Preview::Coordinated(Box::new(deliver_plan(true, |_| {})));
                let result = Ok(Box::new(plan));
                vec![Msg::Start(Box::new(Planned::Previewed { id, result }))]
            }
            Cmd::Start(Plan::Start { id, .. }) => {
                let result = self.result("Done.".to_owned());
                let run = None;
                vec![Msg::Start(Box::new(Planned::Started { id, result, run }))]
            }
            Cmd::Runs(request) => vec![Msg::Runs(Box::new(self.runs(request)))],
            Cmd::History(request) => self.history(request),
            Cmd::Queue(request) => vec![Msg::Queue(Box::new(self.queue(request)))],
            _ => Vec::new(),
        }
    }

    fn delegated(&self, cmd: DelegateCmd) -> DelegateMsg {
        let run = self.run.clone().map(Box::new);
        match cmd {
            DelegateCmd::Open(_) => DelegateMsg::Opened {
                run,
                claimant: "Operator".to_owned(),
                deliver: Some(deliver_options()),
            },
            DelegateCmd::PlanRecovery { request, .. } => {
                let plan = recovery_plan(&reconciliation(), request);
                DelegateMsg::RecoveryPlanned(Box::new(plan))
            }
            DelegateCmd::Recover { .. } if self.fails => {
                DelegateMsg::RecoverFailed(FAILED.to_owned())
            }
            DelegateCmd::Recover { .. } => DelegateMsg::Done {
                text: "Done.".to_owned(),
                run,
            },
        }
    }

    /// As the executor. The records stay the same.
    fn runs(&self, request: runs::Request) -> runs::Event {
        let text = "The plan.".to_owned();
        let (id, work) = match request {
            runs::Request::Plan { seq, work, .. } => {
                let plan = match work {
                    PlanWork::Entry {
                        seen,
                        agent,
                        confirmed,
                    } => Accepted::Entry {
                        seen,
                        agent,
                        confirmed,
                        text,
                    },
                    _ => Accepted::Proposal {
                        proposal: String::new(),
                        text,
                    },
                };
                let result = Ok(Box::new(plan));
                return runs::Event::Planned { seq, result };
            }
            runs::Request::Do { id, work } => (id, work),
        };
        let used = match *work {
            runs::Work::Team(TeamChange::Pause) => DelegatePause,
            runs::Work::Team(TeamChange::Resume) => DelegateResume,
            runs::Work::Team(TeamChange::HandOff) => DelegateHandoff,
            runs::Work::Team(TeamChange::TakeBead(_)) => DelegateTakeover,
            runs::Work::Team(TeamChange::Reject) => DelegateReject,
            runs::Work::Permit { plan, .. } => match *plan {
                Accepted::Entry { .. } => QueueApprove,
                _ => DelegateApply,
            },
            other => panic!("{other:?}"),
        };
        let result = self.result("Done.".to_owned());
        let used = result.is_ok().then_some(used);
        runs::Event::Done { id, result, used }
    }

    /// As the executor. The record stays the same.
    fn queue(&self, request: queue::Request) -> queue::Event {
        let queue::Request::Change(change) = request else {
            return queue::Event::Room(Ok(None));
        };
        let outcome = match self.result(()) {
            Ok(()) => queue::Outcome {
                level: Level::Info,
                text: "Done.".to_owned(),
                used: Some(change.feature()),
            },
            Err(error) => queue::Outcome::failed(error),
        };
        let record = Ok(self.app.queue.record.clone());
        queue::Event::Done { outcome, record }
    }

    fn history(&self, request: Request) -> Vec<Msg> {
        let events = match request {
            Request::List { seq, .. } => {
                let rows = vec![Row {
                    conversation: conversation(),
                    hit: None,
                }];
                let result = self.result(ListEnd::default());
                vec![Event::Rows { seq, rows }, Event::Listed { seq, result }]
            }
            Request::Load { seq, .. } => {
                let entry = Entry {
                    index: 1,
                    author: Author::Operator,
                    time: None,
                    text: "Hello".to_owned(),
                    truncated: false,
                };
                let loaded = Loaded {
                    entries: vec![entry],
                    ..Loaded::default()
                };
                let result = self.result(loaded);
                vec![Event::Loaded { seq, result }]
            }
            Request::Share { recipient, .. } => vec![Event::Shared {
                name: recipient.name().to_owned(),
                result: self.result(()),
            }],
            Request::Stop => Vec::new(),
        };
        let msg = |event| Msg::History(Box::new(event));
        events.into_iter().map(msg).collect()
    }
}

fn agent_started(view: SessionView) -> Msg {
    Msg::AgentStarted {
        view: Box::new(view),
        warnings: Vec::new(),
    }
}

fn project(status: AgentStatus) -> SessionView {
    let mut view = session("", status);
    view.session.name = "bdm-root-demo".to_owned();
    view.session.root_lock = Some(LockState::Locked);
    view
}

fn conversation() -> Conversation {
    Conversation {
        provider: Provider::Claude,
        id: "11111111".to_owned(),
        file: PathBuf::from("/x.jsonl"),
        cwd: PathBuf::from("/home/test/demo"),
        place: Place::Root,
        branch: None,
        started_at: None,
        updated_at: None,
        title: None,
        link: Link::default(),
    }
}

const EXITED: AgentStatus = AgentStatus::Exited { code: Some(0) };

fn tree() -> BTreeSet<Feature> {
    let mut tui = Tui::new(loaded(120, 30));
    tui.select("bdtest-hkd.2");
    tui.keys("?sort");
    tui.esc();
    tui.used(&[ScreenHelp]);
    tui.keys("R");
    tui.used(&[ScreenReload]);
    tui.send(key(KeyCode::Tab));
    tui.used(&[ScreenPanelView]);
    tui.send(ctrl('z'));
    tui.used(&[ScreenFull]);
    tui.send(ctrl('z'));
    tui.used(&[]);
    tui.keys("<");
    tui.used(&[ScreenPanelWidth]);

    tui.keys("/auth");
    tui.used(&[]);
    tui.enter();
    tui.used(&[TreeFilter]);
    // The same filter again, a filter that `esc` clears, and an empty one.
    tui.keys("/");
    tui.enter();
    tui.keys("/x");
    tui.esc();
    tui.keys("/");
    tui.enter();
    tui.used(&[]);
    // The filter that the operator cleared counts again.
    tui.keys("/auth");
    tui.enter();
    tui.used(&[TreeFilter]);
    tui.esc();

    tui.keys("a");
    tui.used(&[TreeClosed]);
    tui.keys("A");
    tui.used(&[TreeWithAgent]);
    tui.keys("A");
    tui.used(&[TreeWithAgent]);
    tui.keys("s");
    tui.used(&[TreeSort]);

    tui.select("bdtest-hkd");
    tui.keys("h");
    tui.used(&[TreeExpand]);
    tui.keys("ll");
    tui.used(&[TreeExpand]);
    tui.enter();
    tui.used(&[TreeExpand]);
    tui.keys("LL");
    tui.used(&[TreeExpandAll]);
    // On a child, `h` goes to the parent.
    tui.select("bdtest-hkd.3");
    tui.keys("h");
    tui.used(&[]);

    tui.alt(KeyCode::Char('1'));
    tui.alt(KeyCode::Char('0'));
    tui.used(&[TreeNumberKeys, TreeNumberKeys]);
    tui.keys("n");
    tui.used(&[TreeWaitingAgent]);
    tui.enter();
    tui.used(&[SessionFocus]);
    tui.send(ctrl('q'));
    tui.select("bdtest-k2m.1");
    tui.alt(KeyCode::Tab);
    tui.used(&[TreeLastPane]);

    tui.select("bdtest-hkd");
    tui.keys("  ");
    tui.used(&[BeadPick]);
    tui.esc();
    tui.select("bdtest-hkd");
    tui.keys(" ");
    tui.used(&[BeadPick]);
    tui.seen
}

fn bead_actions() -> BTreeSet<Feature> {
    let mut tui = Tui::new(loaded(120, 30));
    tui.select("bdtest-hkd.1");
    tui.keys("c");
    tui.used(&[BeadClaim]);
    tui.keys("mb");
    tui.used(&[BeadStatus]);
    tui.keys("Cdone");
    tui.enter();
    tui.used(&[BeadClose]);
    tui.keys("y");
    tui.used(&[BeadCopyId]);
    tui.keys("Y");
    tui.used(&[SessionCopyPath]);
    tui.keys("a");
    tui.select("bdtest-a91");
    tui.keys("o");
    tui.used(&[TreeClosed, BeadReopen]);

    tui.keys("+A new bead");
    tui.enter();
    tui.used(&[BeadCreate]);
    tui.select("bdtest-hkd.1");
    tui.keys("ex");
    tui.enter();
    tui.used(&[BeadEdit]);
    // An edit without a change does nothing.
    tui.keys("e");
    tui.enter();
    tui.used(&[]);

    tui.keys("e");
    to_field(&mut tui, FormField::Description);
    tui.send(ctrl('g'));
    tui.used(&[BeadEditor]);
    // The editor gives the same text.
    tui.send(ctrl('g'));
    tui.used(&[]);
    tui.enter();
    tui.used(&[BeadEdit]);
    for (open, done) in [("+A title", BeadCreate), ("e", BeadEdit)] {
        tui.keys(open);
        to_field(&mut tui, FormField::Promote);
        tui.send(key(KeyCode::Right));
        tui.enter();
        tui.used(&[done, BeadPromotion]);
    }

    // A batch is one use.
    tui.select("bdtest-hkd.1");
    tui.keys("  c");
    tui.used(&[BeadPick, BeadClaim]);
    tui.seen
}

fn to_field(tui: &mut Tui, field: FormField) {
    for _ in 0..FormField::ALL.len() {
        match &tui.app.overlay {
            Some(Overlay::BeadForm(form)) if form.field == field => return,
            Some(Overlay::BeadForm(_)) => tui.send(key(KeyCode::Tab)),
            other => panic!("no form: {other:?}"),
        }
    }
    panic!("no field {field:?}");
}

fn starts() -> BTreeSet<Feature> {
    let mut tui = Tui::new(loaded(120, 30));
    tui.select("bdtest-k2m.1");
    tui.keys("t");
    tui.used(&[]);
    tui.enter();
    tui.used(&[AgentStart]);
    // One more agent asks first.
    tui.keys("t");
    tui.enter();
    tui.used(&[]);
    tui.keys("y");
    tui.used(&[AgentStart]);
    tui.keys("]");
    tui.used(&[TreeNextAgent]);
    tui.select("bdtest-q7d");
    tui.keys("w");
    tui.used(&[AgentStartInRoot]);
    tui.ready = vec![bead("bdtest-hkd.3", "Logout button")];
    tui.keys("S");
    tui.used(&[AgentStartNext]);
    tui.keys("P");
    tui.used(&[AgentStartProject]);

    // A start of three picked beads: one fails, and two agents start.
    let mut batch = Tui::new(loaded(120, 30));
    for id in ["bdtest-hkd.3", "bdtest-k2m.1", "bdtest-q7d"] {
        batch.select(id);
        batch.keys(" ");
    }
    batch.keys("t");
    batch.enter();
    batch.used(&[BeadPick, AgentStart]);
    assert_eq!(batch.app.sessions.len(), 4);
    tui.seen.extend(batch.seen);

    // The start window of a project session, without the lock.
    let mut unlocked = Tui::new(loaded(120, 30));
    unlocked.keys("gt");
    for _ in 0..10 {
        match &unlocked.app.overlay {
            Some(Overlay::StartForm(form)) if form.field == StartField::Files => break,
            _ => unlocked.send(key(KeyCode::Tab)),
        }
    }
    unlocked.keys("l");
    unlocked.enter();
    unlocked.used(&[AgentStartProject, SessionUnlock]);
    tui.seen.extend(unlocked.seen);
    tui.seen
}

/// The TUI with profiles and lists, and with the task in the start window.
fn with_routing() -> Tui {
    let mut init = testutil::init(120, 40);
    init.project.routing = fix_routing();
    init.project.routing.mode = RoutingMode::Recommend;
    let mut tui = Tui::new(App::new(init));
    tui.send(Msg::BeadsLoaded(Ok(beads())));
    tui.select("bdtest-k2m.1");
    tui
}

/// Selects the task `fix` in the open start window, and gives `report`.
fn select_task(tui: &mut Tui, report: Report) {
    // `Advanced` is the last field, and the task is its first one.
    tui.send(key(KeyCode::BackTab));
    tui.keys("l");
    tui.send(key(KeyCode::Tab));
    tui.keys("l");
    for id in ["claude", "codex"] {
        let models = ["model-a", "model-b", "model-c"];
        let models = models.map(|name| testutil::model(name, name, Some(&["low", "high"])));
        testutil::models_loaded(&mut tui.app, id, models.to_vec());
    }
    tui.used(&[]);
    tui.send(Msg::Capacity(Box::new(report)));
}

fn profiles() -> BTreeSet<Feature> {
    let mut tui = with_routing();
    tui.keys("t");
    tui.used(&[]);
    select_task(&mut tui, one_free());
    tui.used(&[RoutingRecommend]);
    // The next answers of the same window are not new uses.
    tui.send(Msg::Capacity(Box::new(one_free())));
    tui.send(key(KeyCode::Tab));
    tui.keys("l");
    tui.used(&[]);
    tui.keys("a");
    tui.used(&[RoutingAccept]);
    tui.fails = true;
    tui.enter();
    tui.used(&[]);
    tui.esc();
    tui.fails = false;
    // The failed profile start adds nothing to a later start without one.
    tui.keys("w");
    tui.used(&[AgentStartInRoot]);

    // The operator confirms one more agent, now with the profile.
    tui.keys("t");
    select_task(&mut tui, one_free());
    tui.keys("a");
    tui.enter();
    tui.used(&[RoutingRecommend, RoutingAccept]);
    tui.keys("y");
    tui.used(&[AgentStart, AgentStartProfile]);
    tui.seen
}

/// The operator changes a value of the profile, or gets no profile.
#[test]
fn a_start_without_the_values_of_a_profile_does_not_count_a_profile() {
    let mut tui = with_routing();
    tui.keys("t");
    select_task(&mut tui, full());
    // A hold is an answer, and `a` has no effect.
    tui.used(&[RoutingRecommend]);
    tui.keys("a");
    tui.used(&[]);
    tui.send(Msg::Capacity(Box::new(one_free())));
    tui.keys("a");
    tui.used(&[RoutingAccept]);
    // The other agent.
    tui.send(key(KeyCode::BackTab));
    while !matches!(&tui.app.overlay, Some(Overlay::StartForm(form)) if form.field == StartField::Start)
    {
        tui.send(key(KeyCode::BackTab));
    }
    tui.keys("l");
    tui.enter();
    let uses = tui.app.take_uses();
    assert!(!uses.contains(&AgentStartProfile), "{uses:?}");
}

fn session_actions() -> BTreeSet<Feature> {
    let mut init = testutil::init(120, 30);
    init.window = Some(WindowMode::Command(vec!["term".to_owned()]));
    let mut tui = Tui::new(App::new(init));
    tui.send(Msg::BeadsLoaded(Ok(beads())));
    let mut view = extra_session("bdtest-hkd.2", AgentStatus::Idle, 2);
    view.session.paths = Some(SessionPaths::new(vec!["src".to_owned()]));
    view.worktree_state = Some(WorktreeState::Known(WorktreeCounts {
        base: "main".to_owned(),
        head: Some("abc".to_owned()),
        outside: Some(Arc::new(vec!["docs/a".to_owned()])),
        ..WorktreeCounts::default()
    }));
    let name = view.session.name.clone();
    tui.sessions(vec![view.clone()]);
    tui.select("bdtest-hkd.2");
    tui.used(&[]);

    tui.keys("p");
    tui.used(&[PathsShow]);
    tui.keys("y");
    tui.used(&[PathsAccept]);
    tui.keys("Ea name");
    tui.enter();
    tui.used(&[SessionRename]);
    tui.keys("d");
    tui.used(&[DiffShow]);
    let patch = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n+b\n\
                 diff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1 @@\n-a\n+b";
    tui.send(Msg::DiffLoaded {
        target: DiffTarget::Branch(name),
        head: "abc".to_owned(),
        result: Ok(split(patch)),
    });
    tui.keys("]");
    tui.used(&[DiffFile]);
    tui.keys("]d");
    tui.used(&[]);
    tui.keys("u");
    tui.used(&[]);
    tui.enter();
    tui.used(&[PullRequestOpen]);
    tui.enter();
    tui.used(&[SessionFocus]);
    tui.send(ctrl('q'));
    tui.keys("f");
    tui.used(&[SessionAttach]);
    tui.keys("xn");
    tui.used(&[]);
    tui.keys("xy");
    tui.used(&[SessionStop]);

    view.status = EXITED;
    tui.sessions(vec![view.clone()]);
    tui.keys("r");
    tui.used(&[SessionResume]);
    tui.sessions(vec![view, session("bdtest-hkd.1", EXITED)]);
    tui.keys("Dy");
    tui.used(&[SessionRemove]);
    tui.select("bdtest-hkd.1");
    tui.keys("Dy");
    tui.used(&[SessionRemove]);

    // The unlock of a live session stops and continues it: one use.
    for (status, uses) in [
        (AgentStatus::Idle, &[SessionUnlock][..]),
        (EXITED, &[SessionResume, SessionUnlock][..]),
    ] {
        tui.sessions(vec![project(status)]);
        tui.keys("gjUy");
        tui.used(uses);
    }

    tui.keys("T");
    tui.used(&[]);
    tui.enter();
    // The new terminal gets the focus without a use of the focus.
    tui.used(&[TerminalStart]);
    assert!(tui.app.focus.is_some());
    tui.send(ctrl('q'));
    tui.keys("xy");
    tui.used(&[SessionStop]);
    tui.keys("Tw");
    tui.used(&[TerminalWindow]);

    for answer in ["y", "n"] {
        let offer = testutil::root_pull(testutil::pull_state());
        tui.send(Msg::RootPull(Some(offer)));
        tui.keys("F");
        tui.used(&[]);
        tui.keys(answer);
        tui.used(&[RootPull]);
    }
    tui.seen
}

fn panels() -> BTreeSet<Feature> {
    let mut tui = Tui::new(testutil::with_prs(120, 40));
    tui.keys("M");
    tui.used(&[PullRequestScope]);
    let mut tui = Tui {
        app: testutil::with_prs(120, 40),
        ..tui
    };
    tui.app.select_pr_title();
    tui.keys("h");
    tui.used(&[PullRequestSection]);
    tui.keys("h");
    tui.used(&[]);
    tui.keys("l");
    tui.used(&[PullRequestSection]);
    tui.app.select_section_pr(7);
    tui.keys("t");
    tui.enter();
    tui.used(&[ReviewPullRequest]);

    tui.app = loaded(120, 30);
    tui.keys("%");
    tui.used(&[MachineCapacity]);
    tui.keys("jkGg%");
    assert!(tui.app.overlay.is_none());
    tui.used(&[]);
    tui.app.select_activity();
    tui.keys("v");
    tui.used(&[ActivityView]);
    // Back to Today, which has no later period.
    tui.keys("vv");
    tui.used(&[ActivityView, ActivityView]);
    tui.keys("]");
    tui.used(&[]);
    tui.keys("[]");
    tui.used(&[ActivityPeriod, ActivityPeriod]);
    tui.enter();
    tui.used(&[ActivityOpen]);
    tui.keys("j");
    tui.used(&[]);
    tui.enter();
    tui.used(&[ActivitySelect]);

    tui.app = with_deployment();
    tui.app.select_deployments();
    tui.enter();
    tui.used(&[DeploymentsOpen]);
    // The highlight is on the heading of the open section `Preview`.
    tui.keys("l");
    tui.used(&[]);
    tui.keys("h");
    tui.used(&[DeploymentsSection]);
    tui.keys("h");
    tui.used(&[]);
    tui.enter();
    tui.used(&[DeploymentsSection]);
    tui.keys("  ");
    tui.used(&[DeploymentsSection, DeploymentsSection]);
    tui.keys("yY");
    tui.used(&[]);
    tui.keys("j");
    tui.used(&[]);
    tui.keys("yY");
    tui.used(&[DeploymentsCopyUrl, DeploymentsCopyUrl]);
    tui.enter();
    tui.used(&[DeploymentsSelect]);
    assert_eq!(
        tui.app.selected_id().map(BeadId::as_str),
        Some("bdtest-hkd.2")
    );
    tui.seen
}

/// The app with one deployment of the branch of `bdtest-hkd.2`.
fn with_deployment() -> App {
    let mut init = testutil::init(120, 30);
    init.deployments = Some(DeploymentsLink {
        project: Some("webapp".to_owned()),
    });
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    let deployment = Deployment {
        id: "dpl_a1".to_owned(),
        url: "https://webapp-a1.vercel.app".to_owned(),
        project: "webapp".to_owned(),
        state: DeploymentState::Ready,
        environment: Environment::Preview,
        current: false,
        created_at: clock(),
        building_at: None,
        ready_at: None,
        branch: Some("bead/bdtest-hkd.2".to_owned()),
        branch_url: None,
        commit: None,
        commit_subject: None,
        pull_request: None,
        creator: None,
    };
    update(&mut app, Msg::Deployments(Ok(vec![deployment])));
    app
}

async fn inbox() -> BTreeSet<Feature> {
    let backend = fixture::backend();
    let mut tui = Tui::new(loaded(110, 32));
    tui.records = fixture::records(&backend).await;
    // What waits for the operator, then the history of the questions.
    tui.keys("ii");
    tui.used(&[DecisionsOpen, DecisionsOpen]);
    for (keys, feature) in [
        ("1", DecisionsAnswer),
        ("aThe text", DecisionsAnswer),
        ("dlater", DecisionsDefer),
        ("xno", DecisionsReject),
        ("tI do it", DecisionsTakeOver),
    ] {
        tui.keys(keys);
        tui.used(&[]);
        tui.enter();
        tui.used(&[feature]);
    }
    // Only `d-2` is deferred. The key does nothing on the others.
    for _ in 0..3 {
        tui.keys("u");
        tui.keys("j");
    }
    tui.used(&[DecisionsResume]);
    tui.keys("g");
    tui.enter();
    tui.used(&[DecisionsSource]);
    assert!(tui.app.overlay.is_none());
    tui.keys("iis");
    tui.used(&[DecisionsOpen, DecisionsOpen, DecisionsSource]);
    tui.seen
}

/// A record of the queue with an approved entry and an entry that waits for the
/// approval.
fn queue_record(paused: bool) -> QueueRecord {
    let entry = |bead: &str, approved: bool| QueueEntry {
        bead: bead.to_owned(),
        agent: None,
        added_by: Adder::Operator,
        added_at: clock(),
        approved_at: approved.then(clock),
        confirmed: None,
        start: None,
        paused: false,
        workflow: None,
    };
    QueueRecord {
        paused,
        entries: vec![entry("bdtest-hkd.1", true), entry("bdtest-hkd.2", false)],
        ..QueueRecord::default()
    }
}

fn queue_window() -> BTreeSet<Feature> {
    let mut tui = Tui::new(loaded(120, 30));
    tui.select("bdtest-hkd.1");
    with_queue(&mut tui.app, queue_record(false));
    tui.keys("Q");
    tui.used(&[QueueList]);
    for (keys, feature) in [
        ("J", QueueMove),
        ("K", QueueMove),
        ("p", QueuePause),
        ("P", QueuePause),
    ] {
        tui.keys("g");
        if keys == "K" {
            tui.keys("j");
        }
        tui.keys(keys);
        tui.used(&[feature]);
    }
    with_queue(&mut tui.app, queue_record(true));
    tui.keys("P");
    tui.used(&[QueueResume]);
    tui.keys("Ga");
    tui.enter();
    tui.used(&[]);
    tui.keys("y");
    tui.used(&[QueueApprove]);
    tui.keys("x");
    tui.used(&[]);
    tui.keys("y");
    tui.used(&[QueueRemove]);
    // The selection and the end of the window.
    tui.keys("jkgGQ");
    tui.used(&[]);
    // Two picked beads are one use.
    for id in ["bdtest-k2m.1", "bdtest-k2m"] {
        tui.select(id);
        tui.keys(" ");
    }
    tui.used(&[BeadPick]);
    tui.keys("Q+");
    tui.used(&[QueueList]);
    tui.enter();
    tui.used(&[QueueAdd]);
    // The add goes back to the queue.
    tui.keys("gb");
    tui.used(&[QueueSource]);
    assert!(tui.app.overlay.is_none());
    tui.seen
}

#[test]
fn a_failed_or_cancelled_change_of_the_queue_does_not_count() {
    let mut tui = Tui::new(loaded(120, 30));
    tui.select("bdtest-k2m.1");
    with_queue(&mut tui.app, queue_record(false));
    tui.keys("Q");
    tui.used(&[QueueList]);
    for keys in ["+", "Ga", "x"] {
        tui.keys(keys);
        tui.esc();
        tui.used(&[]);
    }
    // The first entry is approved, and it cannot move up.
    tui.keys("gaK");
    tui.used(&[]);
    tui.fails = true;
    tui.keys("+");
    tui.enter();
    tui.keys("Ga");
    tui.enter();
    tui.keys("yxygJp");
    tui.used(&[]);
    // A change of another process.
    with_queue(&mut tui.app, queue_record(true));
    tui.used(&[]);
    // The next success counts one time.
    tui.fails = false;
    tui.keys("P");
    tui.used(&[QueueResume]);
}

fn history() -> BTreeSet<Feature> {
    let mut app = loaded(120, 30);
    app.set_history(Setting {
        enabled: true,
        config_file: PathBuf::from("/config.toml"),
    });
    let mut tui = Tui::new(app);
    tui.sessions(vec![session("bdtest-hkd.2", AgentStatus::Idle)]);
    tui.keys("B");
    tui.used(&[HistoryOpen]);
    tui.keys("r/some words");
    tui.used(&[]);
    tui.enter();
    tui.used(&[HistorySearch]);
    // A new filter and a new read run the search again without a use of it.
    tui.keys("pr");
    tui.used(&[HistoryFilter]);
    tui.enter();
    tui.used(&[HistoryShow]);
    tui.keys(" s");
    tui.enter();
    tui.enter();
    tui.used(&[]);
    tui.keys("y");
    tui.used(&[HistoryShare]);
    tui.seen
}

fn delegate() -> BTreeSet<Feature> {
    let data = |status| RunData {
        status,
        found: None,
    };
    let mut tui = Tui::new(loaded(110, 40));
    tui.select("bdtest-hkd");
    // The start form is not a show of a run, also when `esc` closes it.
    tui.keys("O");
    tui.esc();
    tui.used(&[]);
    for (mode, status, feature) in [
        ("", plan_status(), DelegatePlan),
        ("l", implement_status(), DelegateImplement),
        ("ll", deliver_status(true, |_, _| {}), DelegateDeliver),
    ] {
        tui.keys("O");
        tui.send(key(KeyCode::Tab));
        tui.keys(mode);
        tui.run = Some(data(status));
        // The plan is not a start.
        tui.enter();
        tui.used(&[]);
        tui.keys("Gy");
        tui.used(&[feature]);
        tui.esc();
        tui.run = None;
    }

    tui.select("bdtest-hkd.1");
    with_team_run(&mut tui.app, &plan_status().run);
    tui.keys("O");
    tui.used(&[DelegateShow]);
    // The coordinator is gone, and the plan waits. The plan is a part of the
    // question before the accept.
    tui.keys("a");
    tui.enter();
    tui.used(&[]);
    tui.keys("y");
    tui.used(&[DelegateApply]);
    tui.keys("p");
    tui.used(&[DelegatePause]);
    tui.keys("T");
    tui.used(&[]);
    tui.keys("y");
    tui.used(&[DelegateHandoff]);
    tui.esc();
    tui.esc();

    let mut paused = implement_status();
    paused.run.state = RunState::Paused;
    with_team_run(&mut tui.app, &paused.run);
    tui.keys("Or");
    tui.used(&[DelegateShow, DelegateResume]);
    tui.keys("TG");
    tui.enter();
    tui.keys("y");
    tui.used(&[DelegateTakeover]);
    tui.esc();
    tui.esc();
    with_deliver_run(&mut tui.app, &deliver_status(true, |_, _| {}));
    tui.keys("OTG");
    tui.enter();
    tui.keys("y");
    tui.used(&[DelegateShow, DelegateReject]);
    tui.esc();
    tui.esc();

    // The plans of the recovery come from the fixture, with one finding.
    let mut status = implement_status();
    let found = reconciliation();
    status.run = found.run.clone();
    with_team_run(&mut tui.app, &status.run);
    tui.run = Some(RunData {
        status,
        found: Some(found),
    });
    tui.select("bdtest-hkd.3");
    tui.keys("Oc");
    tui.used(&[DelegateShow]);
    tui.keys("t");
    tui.used(&[]);
    tui.keys("y");
    tui.used(&[DelegateRestart]);
    tui.keys("cy");
    tui.used(&[DelegateReplaceCoordinator]);
    tui.seen
}

fn mouse() -> BTreeSet<Feature> {
    let mut tui = Tui::new(loaded(120, 30));
    tui.select("bdtest-hkd.2");
    let title = Rect::new(0, 0, 120, 1);
    let tab = tui.locate("Details", title);
    tui.click(tab);
    tui.used(&[ScreenPanelView]);
    // The same tab again.
    tui.click(tab);
    tui.release(tab);
    tui.used(&[]);

    let right = tui.app.areas().right.unwrap();
    let text = tui.locate("redis", right);
    tui.click(text);
    tui.drag((text.0 + 4, text.1));
    tui.used(&[]);
    tui.release((text.0 + 4, text.1));
    tui.used(&[ScreenCopyText]);

    // A drag of the separator is one use, and the next drag is another.
    for columns in [[60, 62, 64], [50, 52, 54]] {
        let separator = tui.app.areas().separator.unwrap();
        tui.click((separator, 10));
        tui.used(&[]);
        for column in columns {
            tui.drag((column, 10));
        }
        tui.release((columns[2], 10));
        tui.used(&[ScreenPanelWidth]);
    }

    let tree = tui.app.areas().tree.unwrap();
    let arrow = tui.locate("▾ ", tree);
    tui.click(arrow);
    tui.used(&[TreeExpand]);
    tui.click(arrow);
    tui.used(&[TreeExpand]);

    tui.select("bdtest-hkd.2");
    let tab = tui.locate("Agent", title);
    tui.click(tab);
    tui.used(&[ScreenPanelView]);
    let right = tui.app.areas().right.unwrap();
    let place = (right.x + 5, right.y + 5);
    tui.click(place);
    tui.used(&[SessionFocus]);
    // The click and the wheel in the focus are for the agent.
    tui.click(place);
    tui.mouse(MouseEventKind::ScrollUp, place);
    tui.used(&[]);
    tui.send(ctrl('q'));

    tui.app.select_activity();
    tui.click(place);
    tui.click(place);
    tui.used(&[ActivityOpen]);
    tui.app = with_deployment();
    tui.app.select_deployments();
    tui.click(place);
    tui.click(place);
    tui.used(&[DeploymentsOpen]);
    tui.seen
}

#[tokio::test]
async fn each_feature_of_the_tui_has_a_real_route() {
    let mut seen = tree();
    seen.extend(bead_actions());
    seen.extend(starts());
    seen.extend(profiles());
    seen.extend(session_actions());
    seen.extend(panels());
    seen.extend(inbox().await);
    seen.extend(queue_window());
    seen.extend(history());
    seen.extend(delegate());
    seen.extend(mouse());
    // `run` counts the open of the screen when it has the terminal. The
    // fixture has no run for these two recovery actions, so the next test has
    // them.
    // The confirmed run has a test of its own too.
    seen.extend([
        ScreenOpen,
        DelegateAdopt,
        DelegateSettle,
        DelegateRouteWorkers,
    ]);
    let missing: Vec<_> = tui_features().difference(&seen).copied().collect();
    assert_eq!(missing, []);
    let more: Vec<_> = seen.difference(&tui_features()).copied().collect();
    assert_eq!(more, [], "features without a key in the policies");
}

#[test]
fn a_recovery_counts_the_action_of_its_plan() {
    use beadmux_core::delegate::Action;

    use crate::delegate::recovery::RecoveryRequest;

    let bead = || "bdtest-hkd.3".to_owned();
    for (action, request, feature) in [
        (Action::Adopt, RecoveryRequest::Adopt(bead()), DelegateAdopt),
        (
            Action::Settle,
            RecoveryRequest::Settle(bead()),
            DelegateSettle,
        ),
    ] {
        let mut found = reconciliation();
        found.beads[2].actions = vec![action];
        let plan = Box::new(recovery_plan(&found, request));
        let mut app = loaded(110, 30);
        let size = (80, 24);
        app.expect_uses(
            &[Cmd::Delegate(7, DelegateCmd::Recover { plan, size })],
            false,
        );
        let done = || DelegateMsg::Done {
            text: String::new(),
            run: None,
        };
        // The window is closed, and only the first answer counts.
        update(&mut app, Msg::Delegate(6, done()));
        assert_eq!(app.take_uses(), []);
        update(&mut app, Msg::Delegate(7, done()));
        update(&mut app, Msg::Delegate(7, done()));
        assert_eq!(app.take_uses(), [feature]);
    }
}

#[tokio::test]
async fn a_failed_action_does_not_count() {
    let mut tui = Tui::new(loaded(120, 30));
    tui.records = fixture::records(&fixture::backend()).await;
    tui.fails = true;
    // Each action opens an error, and `esc` closes it.
    for (bead, keys) in [
        ("bdtest-hkd.1", "R"),
        ("bdtest-hkd.1", "c"),
        ("bdtest-hkd.1", "mb"),
        ("bdtest-hkd.1", "y"),
        ("bdtest-hkd.1", "f"),
        ("bdtest-hkd.1", "xy"),
        ("bdtest-k2m.1", "w"),
        ("bdtest-k2m.1", "P"),
    ] {
        tui.select(bead);
        tui.keys(keys);
        tui.used(&[]);
        tui.esc();
    }
    for keys in ["Cx", "ex", "En", "t", "T"] {
        tui.select("bdtest-hkd.1");
        if keys == "t" {
            tui.select("bdtest-k2m.1");
        }
        tui.keys(keys);
        tui.enter();
        tui.used(&[]);
        tui.esc();
    }
    tui.keys("ii1");
    tui.enter();
    tui.used(&[DecisionsOpen, DecisionsOpen]);
    tui.esc();
    tui.esc();
    tui.select("bdtest-hkd");
    tui.keys("O");
    tui.enter();
    tui.keys("Gy");
    tui.used(&[]);
    tui.esc();
    tui.sessions(vec![
        extra_session("bdtest-hkd.2", EXITED, 2),
        project(EXITED),
    ]);
    tui.select("bdtest-hkd.2");
    tui.keys("r");
    tui.keys("Dy");
    tui.esc();
    tui.keys("gjUy");
    tui.used(&[]);

    // The next success counts one time.
    tui.fails = false;
    tui.keys("R");
    tui.used(&[ScreenReload]);
    tui.select("bdtest-k2m.1");
    tui.keys("w");
    tui.used(&[AgentStartInRoot]);
}

#[test]
fn a_new_agent_after_a_failed_resume_is_a_start() {
    let mut tui = Tui::new(loaded(120, 30));
    let exited = session("bdtest-hkd.1", EXITED);
    let name = exited.session.name.clone();
    tui.sessions(vec![exited]);
    tui.select("bdtest-hkd.1");
    tui.fails = true;
    tui.keys("r");
    tui.used(&[]);
    tui.sessions(Vec::new());
    // The new agent gets the name of the removed one.
    let cmds = testutil::press(&mut tui.app, 'w');
    assert!(cmds.iter().any(|cmd| matches!(cmd, Cmd::StartAgent { .. })));
    let view = session("bdtest-hkd.1", AgentStatus::Idle);
    assert_eq!(view.session.name, name);
    tui.send(agent_started(view));
    tui.used(&[AgentStartInRoot]);
}

#[test]
fn a_cancelled_action_does_not_count() {
    let mut tui = Tui::new(loaded(120, 30));
    for keys in ["t", "m", "Cx", "x", "+x", "ex", "T", "O", "q", "En", "D"] {
        tui.select("bdtest-hkd.1");
        tui.keys(keys);
        tui.esc();
        assert!(tui.app.overlay.is_none(), "{keys}");
        tui.used(&[]);
    }
    tui.sessions(vec![project(EXITED)]);
    tui.keys("gjUnDn");
    tui.used(&[]);
}

#[test]
fn an_action_that_is_not_available_does_not_count() {
    let mut init = testutil::init(120, 30);
    init.tmux = Err("tmux is not installed.".to_owned());
    init.project.delegate.enabled = false;
    let mut tui = Tui::new(App::new(init));
    tui.send(Msg::BeadsLoaded(Ok(beads())));
    tui.select("bdtest-hkd.1");
    for keys in [
        "w", "S", "P", "O", "f", "x", "r", "U", "F", "D", "u", "p", "d", "M", "n", "[",
    ] {
        tui.keys(keys);
        tui.enter();
        tui.used(&[]);
        tui.esc();
    }
    tui.alt(KeyCode::Tab);
    tui.used(&[]);
    // The browser shows how to turn the history on.
    tui.keys("B");
    assert!(matches!(tui.app.overlay, Some(Overlay::History(_))));
    tui.used(&[]);

    // The narrow layout has no width of the tree panel and no full screen.
    let mut tui = Tui::new(loaded(80, 24));
    tui.keys("<>");
    tui.send(ctrl('z'));
    tui.used(&[]);
}

#[test]
fn the_background_does_not_count() {
    let mut tui = Tui::new(testutil::with_prs(120, 30));
    tui.select("bdtest-hkd.1");
    let mut closed = beads();
    closed.retain(|bead| bead.id.as_str() != "bdtest-hkd.1");
    let msgs = vec![
        Msg::BeadsLoaded(Ok(closed)),
        Msg::BeadsLoaded(Ok(beads())),
        Msg::Sessions(testutil::sessions()),
        Msg::Tick(clock() + TimeDelta::seconds(90)),
        Msg::Animate,
        Msg::EdgeScroll,
        Msg::Resize(80, 24),
        Msg::Resize(120, 30),
        Msg::FocusLost,
        Msg::PullRequests {
            scope: PrScope::Mine,
            result: Ok(testutil::open_prs()),
        },
        Msg::RootPull(Some(testutil::root_pull(testutil::pull_state()))),
        // A start of the queue, and the automatic promotion.
        Msg::ActionDone("The queue started bdm-x on x.".to_owned()),
        Msg::PromotionDone {
            name: "bdm-x".to_owned(),
            result: Some(Ok("Promoted bdm-x.".to_owned())),
        },
        // An agent that this TUI did not start.
        agent_started(extra_session("bdtest-k2m.1", AgentStatus::Running, 3)),
    ];
    for msg in msgs {
        let text = format!("{msg:?}");
        tui.send(msg);
        assert_eq!(tui.app.take_uses(), [], "{text}");
    }
}

#[test]
fn text_and_the_input_of_an_agent_do_not_count() {
    let mut tui = Tui::new(loaded(120, 30));
    // Each letter is a key of the tree.
    let keys = "?RaAsHLnNwSPcmyYfxrMBidt<>";
    let paste = || Msg::Paste(keys.to_owned());
    for open in ["/", "C", "E", "+", "?"] {
        tui.select("bdtest-hkd.1");
        tui.keys(open);
        tui.app.take_uses();
        if open != "?" {
            tui.keys(keys);
        }
        tui.send(paste());
        tui.used(&[]);
        tui.esc();
    }
    tui.send(paste());
    tui.used(&[]);
    tui.select("bdtest-hkd.1");
    tui.enter();
    tui.used(&[SessionFocus]);
    tui.keys(keys);
    tui.enter();
    tui.esc();
    tui.send(key(KeyCode::Tab));
    tui.send(paste());
    assert!(tui.app.focus.is_some());
    tui.used(&[]);
}

/// Only the accepted plan of the start window counts, and only its success.
#[test]
fn an_accepted_run_has_the_features_of_its_mode() {
    for (mode, routes, features) in [
        (RunMode::Plan, false, &[DelegatePlan][..]),
        (RunMode::Deliver, false, &[DelegateDeliver]),
        (RunMode::Implement, false, &[DelegateImplement]),
        (
            RunMode::Implement,
            true,
            &[DelegateImplement, DelegateRouteWorkers],
        ),
    ] {
        let request = CoordinatedRequest {
            route_workers: routes,
            ..CoordinatedRequest::new(mode)
        };
        let order = Box::new(Order {
            work: Work::Coordinated(Box::new(request)),
            timing: Timing::Now,
        });
        let seen = Box::new(Preview::Coordinated(Box::new(deliver_plan(false, |_| {}))));
        let start = |id| {
            [Cmd::Start(Plan::Start {
                id,
                order: order.clone(),
                consent: Box::new(seen.accept()),
                seen: seen.clone(),
            })]
        };
        let ended = |id, result| {
            let run = None;
            Msg::Start(Box::new(Planned::Started { id, result, run }))
        };
        let mut app = loaded(110, 30);
        app.expect_uses(&start(1), false);
        update(&mut app, ended(1, Err(FAILED.to_owned())));
        assert_eq!(app.take_uses(), []);
        app.expect_uses(&start(2), false);
        // Only the first answer counts.
        update(&mut app, ended(2, Ok(String::new())));
        update(&mut app, ended(2, Ok(String::new())));
        assert_eq!(app.take_uses(), features);
    }
}
