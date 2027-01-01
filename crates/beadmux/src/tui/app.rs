//! The TUI state, the messages, the commands and the pure update function
//! (ARCHITECTURE 9.1). `update` does no I/O. The executor runs the commands.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use beadmux_beads::{
    Bead, BeadChanges, BeadDetail, BeadEdit, BeadId, BeadStatus, BeadTree, BeadsError, Comment,
    Marks, NewBead, StartTimes, TreeFilter, TreeRow, TreeSort, TreeState,
};
use beadmux_core::capacity::Report;
use beadmux_core::config::{
    AgentSection, DelegateConfig, NumberHints, PanelView, PrScope, TREE_WIDTH_RANGE, UiConfig,
};
use beadmux_core::decisions::Inspection;
use beadmux_core::delegate::Reconciliation;
use beadmux_core::deployments::{Deployment, Environment};
use beadmux_core::diff::{DiffSource, FileDiff};
use beadmux_core::merged::host_branch;
use beadmux_core::pr_list::{self, MergedPullRequest, OpenPullRequest};
use beadmux_core::promote::{PromoteConfig, SessionPromotion, StartValues};
use beadmux_core::promoter::Outlook;
use beadmux_core::root_pull::RootPullOffer;
use beadmux_core::routing::{AgentTraits, KnownModels, NotChecked, RoutingConfig};
use beadmux_core::runtime::{
    BranchOutcome, PaneCursor, RemovedWorktree, SessionView, StartOptions, WORKTREE_INTERVAL,
};
use beadmux_core::terminal::{SHELL_SESSION_PREFIX, TerminalDir, TerminalView, WindowMode};
use beadmux_core::usage::Feature;
use beadmux_core::{
    AgentRegistry, AgentSession, AgentStatus, BaseBranch, Config, EffortChoice, ModelChoice,
    ModelEntry, ProjectGit, ReviewBrief, RootState, UiState, Worktree, WorktreeState,
};
use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, Utc};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, ModifierKeyCode, MouseButton,
    MouseEvent, MouseEventKind,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Text};
use tui_input::{Input, InputRequest};

use super::activity::ActivityState;
use super::decisions::{DecisionAction, Inbox};
use super::deployments::{DeploymentsError, DeploymentsLink, DeploymentsState};
use super::editor::{self, EditResult};
use super::hit::{self, Target, TreeLine};
use super::input::{self, AgentInput, HotKey};
use super::keymap;
use super::last_update;
use super::layout::{self, Areas, Panel, pane_area};
use super::mark::AgentMark;
use super::select::{self, Edge, Selection, Source};
use super::text;
use super::textarea;
use super::{details, help, hidden, theme, view};
use crate::context::ToolReport;
use crate::pull_request::{self, CommentOutcome};

/// The largest scroll back in the Agent view, in lines.
pub const MAX_SCROLLBACK: u32 = 10_000;

/// The tmux key that sends a scrolled Claude Code pane in the alternate
/// screen back to the latest output.
const LIVE_END_KEY: &str = "C-End";

/// The number of rows that `J` `K` and `Shift-↓` `Shift-↑` move.
const JUMP_ROWS: isize = 13;

/// The lines that one wheel event scrolls in the Details view, in the pane
/// history and in the help. `PgUp` and `PgDn` also scroll the right panel
/// by this number of lines.
const WHEEL_LINES: isize = 3;

/// The ticks of the scroll timer after which a drag past the edge of a
/// panel scrolls one more line in each tick (ARCHITECTURE 9.9).
const EDGE_TICKS_PER_LINE: u32 = 20;

/// The wheel events in one direction that send one `PgUp` or `PgDn` to a
/// pane in the alternate screen whose program does not read the mouse. One
/// key scrolls a half screen in Claude Code.
const WHEEL_EVENTS_PER_KEY: i8 = 3;

/// The wait after the last `<`, `>` or `s` before bdm saves the tree panel
/// width and the sort mode. The tick is one second, so the save comes one
/// to two seconds after the last key. A drag of the separator uses the wait
/// only when the release does not come.
const UI_STATE_SAVE_DELAY: TimeDelta = TimeDelta::seconds(2);

/// The id of the project section: the section of the project sessions
/// above the beads. A project session has this empty bead id.
pub static PROJECT_ID: BeadId = BeadId(String::new());

/// The lines of the project section other than its rows: the title, the
/// Activity row, the Queue row and the rule below the rows. The Deployments
/// row is one more line when the section shows it.
pub const PROJECT_CHROME: usize = 4;

/// The name of the project section in a message.
const PROJECT_LABEL: &str = "the project root";
/// The name of the project section at the start of a sentence.
const PROJECT_LABEL_FIRST: &str = "The project root";
/// The longest session title in the message about a changed project root.
const ROOT_SESSION_NAME: usize = 40;

/// The name of a tree row in a message: the bead id, `the project root`,
/// or `the pull request #7` for the review sessions of a pull request.
pub fn label(id: &BeadId) -> String {
    if *id == PROJECT_ID {
        PROJECT_LABEL.to_owned()
    } else if let Some(number) = review_number(id) {
        format!("the pull request #{number}")
    } else {
        id.to_string()
    }
}

/// The row key of the review sessions of the pull request `number`
/// (ARCHITECTURE 8.17): `#<number>`. A bead id never starts with `#`. The
/// keys of the sessions, the starts and the selected session use it like
/// a bead id.
pub fn review_key(number: u64) -> BeadId {
    BeadId::new(format!("#{number}"))
}

/// The pull request number of a review key.
pub fn review_number(id: &BeadId) -> Option<u64> {
    id.as_str().strip_prefix('#')?.parse().ok()
}

/// The row key of a session: the review key of a review session of a pull
/// request, [`PROJECT_ID`] for a branch review session (`bdm review
/// --branch`), else the bead id. A review session is not on the row of its
/// bead. The row key is not the owner of a helper session
/// (`AgentSession::owner`).
pub fn row_key_of(session: &AgentSession) -> BeadId {
    match &session.review {
        Some(review) => review_key(review.number),
        None if session.is_branch_review() => PROJECT_ID.clone(),
        None => BeadId::new(session.bead_id.clone()),
    }
}

/// True when `id` is the row key of `session` ([`row_key_of`]).
fn has_row_key(session: &AgentSession, id: &BeadId) -> bool {
    match review_number(id) {
        Some(number) => pr_list::is_review_of(session, number),
        None if session.review.is_some() => false,
        None if session.is_branch_review() => *id == PROJECT_ID,
        None => session.bead_id == id.as_str(),
    }
}

/// The names of tree rows at the start of a sentence, for example
/// `The project root, x.1`. A bead id stays as it is.
fn labels_first(ids: &[BeadId]) -> String {
    let names: Vec<String> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            if i == 0 && *id == PROJECT_ID {
                PROJECT_LABEL_FIRST.to_owned()
            } else if i == 0 && review_number(id).is_some() {
                let name = label(id);
                name.replacen("the", "The", 1)
            } else {
                label(id)
            }
        })
        .collect();
    names.join(", ")
}

/// A message to the update function.
#[derive(Debug, Clone)]
pub enum Msg {
    Key(KeyEvent),
    /// The terminal window lost the focus.
    FocusLost,
    /// A mouse button or a wheel event (ARCHITECTURE 9.9). The main loop
    /// does not send the mouse moves without a button.
    Mouse(MouseEvent),
    /// The scroll timer of a selection drag past the top or the bottom
    /// edge of a panel (9.9). The main loop sends it while
    /// [`App::edge_scroll_due`] is true.
    EdgeScroll,
    /// Text from a bracketed paste.
    Paste(String),
    Resize(u16, u16),
    /// The clock. It expires messages and updates the agent ages.
    Tick(DateTime<Utc>),
    /// The next step of the animation of the push marker. The main loop
    /// sends it only while [`App::animates`] is true.
    Animate,
    BeadsLoaded(Result<Vec<Bead>, BeadsError>),
    /// Some beads loaded again after a journal record (ARCHITECTURE 7.3).
    BeadsChanged(BeadChanges),
    DetailLoaded(BeadId, Result<Box<LoadedDetail>, BeadsError>),
    Sessions(Arc<Vec<SessionView>>),
    /// The git state of the project root. `None` when it is not known.
    RootState(Option<RootState>),
    /// The request for a pull of the project root that waits for the
    /// operator (ARCHITECTURE 8.29). `None`: no request waits.
    RootPull(Option<RootPullOffer>),
    /// The git data of the project summary, or the error text.
    SummaryLoaded(Result<Arc<ProjectGit>, String>),
    /// A start or a resume is complete. `warnings` are the problems that did
    /// not stop the start.
    AgentStarted {
        view: Box<SessionView>,
        warnings: Vec<String>,
    },
    /// The models of the agent `agent`, or why there is no list.
    ModelsLoaded {
        agent: String,
        result: Result<Vec<ModelEntry>, String>,
    },
    /// What can hold the stage of the bead ([`Cmd::LoadOutlook`]).
    Outlook {
        bead: BeadId,
        stage: SessionPromotion,
        found: Outlook,
    },
    AgentFailed {
        bead: BeadId,
        error: String,
    },
    /// The failed starts of [`Cmd::StartAgents`]: each bead without a new
    /// agent, with its error.
    AgentsFailed {
        failures: Vec<(BeadId, String)>,
    },
    /// The result of `bd ready`, for `S`.
    ReadyLoaded(Result<Vec<Bead>, BeadsError>),
    /// A bead action is complete. `Err` holds the error text.
    BeadActionDone(BeadAction, Result<(), String>),
    /// `bd create` is complete: the id of the new bead, or the error text.
    BeadCreated(NewBead, Result<BeadId, String>),
    /// An agent action (stop, resume, attach) is complete.
    /// The result of the command of the Delegate window with this number.
    Delegate(u64, DelegateMsg),
    /// The delegated run with this id needs the operator: the answer to
    /// [`Cmd::CheckRun`].
    RunNeedsAttention(String),
    ActionDone(String),
    /// As [`Msg::ActionDone`], for an action of the operator that is a use of
    /// this feature (ARCHITECTURE 8.34).
    ActionUsed(Feature, String),
    ActionFailed(String),
    /// The editor of `Cmd::OpenEditor` closed.
    EditorClosed {
        target: EditorTarget,
        result: EditResult,
    },
    /// A worktree removal is complete. `Err` holds the error text.
    WorktreeRemoved {
        name: String,
        result: Result<RemovedWorktree, String>,
    },
    PaneFrame {
        name: String,
        scrollback: u32,
        text: Text<'static>,
        /// The pane cursor. The stream reads it only for the live focus.
        cursor: Option<PaneCursor>,
        /// The program in the pane uses the alternate screen.
        alternate: bool,
        /// The history size of the pane. A frame of a pane mirror does not
        /// have it.
        history: Option<u32>,
        /// The program in the pane reads the mouse in the SGR encoding.
        mouse: bool,
    },
    PaneError {
        name: String,
        error: String,
    },
    /// The input queue of a session cannot send keys.
    InputFailed {
        name: String,
        error: String,
    },
    /// A warning from a background task.
    Notice(String),
    /// The directories for a terminal (`T`). `error` is the error text
    /// when git cannot list the worktrees: `dirs` then has only the
    /// project root.
    TerminalDirs {
        dirs: Vec<TerminalDir>,
        error: Option<String>,
    },
    /// The terminals of the workspace, the oldest first.
    Terminals(Arc<Vec<TerminalView>>),
    /// A terminal of `Cmd::StartTerminal` runs.
    TerminalStarted(TerminalView),
    /// The folders of the repository for the folder picker, or the error
    /// text.
    Folders(Result<Vec<String>, String>),
    /// The base branches for a pull request of the session `name` (`u`),
    /// or the error text.
    PrBases {
        bead: BeadId,
        name: String,
        branch: String,
        result: Result<Vec<BaseBranch>, String>,
    },
    /// The pull request of `branch` is open, or the error text.
    PullRequestDone {
        bead: BeadId,
        branch: String,
        result: Result<pull_request::Done, String>,
    },
    /// The end of [`Cmd::Promote`] for the session `name`: the message, or
    /// the problem. `None`: the bead is not closed.
    PromotionDone {
        name: String,
        result: Option<Result<String, String>>,
    },
    /// The open pull requests of `scope` (ARCHITECTURE 8.16), or the error.
    PullRequests {
        scope: PrScope,
        result: Result<Vec<OpenPullRequest>, PrListError>,
    },
    MergedPrs {
        scope: PrScope,
        result: Result<Vec<MergedPullRequest>, String>,
    },
    /// The deployments of the project of `Cmd::LoadDeployments`, or the
    /// error.
    Deployments(Result<Vec<Deployment>, DeploymentsError>),
    /// The names of the custom environments of
    /// `Cmd::LoadCustomEnvironments`, or the error text.
    CustomEnvironments(Result<Vec<String>, String>),
    /// The deployments of one environment of
    /// `Cmd::LoadEnvironmentDeployments`, or the error.
    EnvironmentDeployments {
        environment: Environment,
        result: Result<Vec<Deployment>, DeploymentsError>,
    },
    /// The files of the diff of `target` at the head commit `head`
    /// (ARCHITECTURE 8.19), or the error text.
    DiffLoaded {
        target: DiffTarget,
        head: String,
        result: Result<Vec<FileDiff>, String>,
    },
    /// The output of the diff filter for a panel of `width` columns. `Err`
    /// has the name of a filter that is not on the `PATH`.
    DiffRendered {
        target: DiffTarget,
        head: String,
        width: u16,
        result: Result<RenderedFiles, String>,
    },
    /// The decision records for the inbox (`i`), or the error text.
    DecisionsLoaded(Result<Vec<Inspection>, String>),
    /// The result of an action of the inbox: the message, or the error
    /// text. A success is a use of `feature`.
    DecisionDone {
        feature: Feature,
        result: Result<String, String>,
    },
    /// An answer to a request of the browser of the conversation history
    /// (8.23).
    History(Box<crate::tui::history::Event>),
    /// The queue changed, or the answer to a [`Cmd::Queue`] (8.30).
    Queue(Box<crate::tui::queue::Event>),
    /// A message for the workflow editor (9.17).
    Course(Box<crate::tui::course::Event>),
    /// An answer for the start window (9.5).
    Start(Box<crate::tui::start::Event>),
    /// The runs, or the end of a command on a voyage (9.18).
    Runs(Box<crate::tui::runs::Event>),
    /// The usage limits and the agents that work (`%`, 8.35).
    Capacity(Box<Report>),
    /// The end of [`Cmd::RefreshCapacity`].
    CapacityRefreshed,
}

/// A command for the executor.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Quit,
    Bell,
    /// A request of the browser of the conversation history (8.23).
    History(crate::tui::history::Request),
    /// A request of the Queue panel (8.30).
    Queue(crate::tui::queue::Request),
    /// A request of the workflow editor (9.17).
    Course(crate::tui::course::Request),
    /// A plan of the start window, or its start (9.5).
    Start(crate::tui::start::Request),
    /// A command of the operator on a voyage (9.18).
    Voyage(crate::tui::runs::Request),
    /// Copies `text` to the system clipboard (ARCHITECTURE 9.9). `label`
    /// names the text in the message, for example `2 lines`. A copy is a use
    /// of `feature`. The main loop runs it, because it can need the terminal.
    Copy {
        text: String,
        label: String,
        feature: Feature,
    },
    ReloadBeads,
    LoadDetail(BeadId),
    /// Reads the git data of the project summary.
    LoadSummary,
    /// Asks the CLI of the agent with this id for its models, for the start
    /// window.
    LoadModels(String),
    /// Reads what can hold this stage of the bead, for the plan in the start
    /// window ([`beadmux_core::promoter::outlook`]).
    LoadOutlook(BeadId, SessionPromotion),
    /// A command of the Delegate window (ARCHITECTURE 8.21), with the number
    /// of its answer.
    Delegate(u64, DelegateCmd),
    /// Records that the operator saw this recovery summary.
    RecordVisit(Box<Reconciliation>),
    /// Looks one time after the start for a delegated run that needs the
    /// operator. A project without an open run gets only the read of the run
    /// records.
    CheckRun,
    StartAgent {
        bead: BeadId,
        title: String,
        options: StartOptions,
    },
    /// Starts one agent on each bead, all with the same options (`t` with
    /// picked beads). Each bead comes with its title. `values` has the
    /// promotion and the expected paths of each bead, or the error of its
    /// start. A bead without an entry has none.
    StartAgents {
        beads: Vec<(BeadId, String)>,
        options: StartOptions,
        values: HashMap<BeadId, Result<StartValues, String>>,
    },
    /// Starts a review agent on an open pull request (ARCHITECTURE 8.17).
    /// `key` is the review key of the pull request, `bead` its bead.
    StartReview {
        key: BeadId,
        bead: Option<BeadId>,
        review: ReviewBrief,
        options: StartOptions,
    },
    /// Starts a project session: an agent in the project root, without a
    /// bead.
    StartProject {
        size: (u16, u16),
        allow_more: bool,
        /// The agent id. `None`: the setting `agent.default`.
        agent: Option<String>,
        /// `None`: the setting `agents.<id>.model`.
        model: Option<ModelChoice>,
        /// `None`: the setting `agents.<id>.effort`.
        effort: Option<EffortChoice>,
        /// Without the lock of the project root (ARCHITECTURE 8.29).
        unlock: bool,
    },
    ResumeAgent {
        name: String,
        size: (u16, u16),
    },
    /// Stops a project session when it runs, and resumes it without the lock
    /// of the project root.
    UnlockSession {
        name: String,
        size: (u16, u16),
    },
    /// Runs `git pull --ff-only` in the project root for this request.
    ApproveRootPull(Box<RootPullOffer>),
    RefuseRootPull(Box<RootPullOffer>),
    StopAgent(String),
    /// Removes the worktree and the record of an exited session. With
    /// `delete_branch`, `git branch -d` also deletes its branch.
    RemoveWorktree {
        name: String,
        delete_branch: bool,
    },
    /// Removes the record of an exited session without a worktree.
    ForgetSession(String),
    /// Gives the terminal to `tmux attach` (the full-screen attach).
    Attach(String),
    /// Gives the terminal to the editor with `text` (`Ctrl-g`). `label`, the
    /// bead id and the field, is a part of the file name.
    OpenEditor {
        target: EditorTarget,
        label: String,
        text: String,
    },
    /// Adds an input to the input queue of a session (the live focus).
    SendInput {
        name: String,
        input: AgentInput,
    },
    /// Captures the pane of a session for the Agent view, or stops the
    /// capture with `None`.
    StreamPane(Option<StreamTarget>),
    /// Removes the input queue of a session that is not live.
    DropInputQueue(String),
    /// Changes a bead through the beads client.
    Bead(BeadAction),
    /// Creates a bead through the beads client.
    CreateBead(NewBead),
    /// Gets the ready beads (`bd ready`), for `S`.
    LoadReady,
    /// Shows a desktop notification, or a notification through the terminal
    /// when the system has no notification program.
    Notify {
        title: String,
        body: String,
    },
    /// Writes the TUI state file for the next start.
    SaveUiState(UiState),
    /// Lists the directories for a terminal: the project root and the
    /// worktrees.
    LoadTerminalDirs,
    /// Starts a terminal in `dir` with the pane size `size`. `label` names
    /// the directory in the messages.
    StartTerminal {
        dir: PathBuf,
        label: String,
        size: (u16, u16),
    },
    /// Opens a window outside bdm in `dir` in the way of `mode`.
    OpenWindow {
        dir: PathBuf,
        label: String,
        mode: WindowMode,
    },
    /// Kills a terminal and the programs in it.
    StopTerminal(String),
    /// Gives an agent session or a terminal a custom name. `None` removes
    /// the custom name: the default label shows again.
    Rename {
        target: RenameTarget,
        name: Option<String>,
    },
    /// Lists the folders of the repository for the folder picker.
    LoadFolders,
    /// Records that the operator accepts the changed `paths` of a session
    /// (ARCHITECTURE 8.26).
    AcceptPaths {
        name: String,
        paths: Vec<String>,
    },
    /// Lists the base branches for a pull request of the session `name`
    /// with the branch `branch`. `base` is the base branch in the record of
    /// the session (ARCHITECTURE 8.25). `None`: the setting
    /// `agent.base_branch`.
    LoadPrBases {
        bead: BeadId,
        name: String,
        branch: String,
        base: Option<String>,
    },
    /// Pushes `branch` and opens a pull request to `base` (ARCHITECTURE
    /// 8.15).
    OpenPullRequest {
        bead: BeadId,
        branch: String,
        base: String,
    },
    /// Checks the finished work of the session and moves it one stage
    /// (ARCHITECTURE 8.27).
    Promote(Box<SessionView>),
    /// Lists the open pull requests of `scope` with `gh pr list`.
    LoadPullRequests(PrScope),
    LoadMergedPrs {
        scope: PrScope,
        since: NaiveDate,
    },
    /// Lists the deployments of the project that the project root links.
    LoadDeployments,
    /// Lists the names of the custom environments of this project.
    LoadCustomEnvironments,
    /// Lists the newest deployments of the production environment or of a
    /// custom environment.
    LoadEnvironmentDeployments(Environment),
    /// Reads the diff of `target` at the head commit `head` from `source`.
    LoadDiff {
        target: DiffTarget,
        head: String,
        source: DiffSource,
    },
    /// Sends each file patch through the diff filter (`ui.diff_filter`) for
    /// a panel of `width` columns.
    RenderDiff {
        target: DiffTarget,
        head: String,
        width: u16,
        files: Arc<Vec<FileDiff>>,
    },
    /// Loads the decision records for the inbox (`i`).
    LoadDecisions,
    /// Answers or defers a decision record, or ends its deferral.
    Decision(DecisionAction),
    /// Reads the stored usage limits and counts the agents (`%`).
    ReadCapacity,
    /// Asks Codex for its usage limits.
    RefreshCapacity,
}

/// The number of lines of `text` in a message: `1 line`, `3 lines`.
fn lines_label(text: &str) -> String {
    match text.split('\n').count() {
        1 => "1 line".to_owned(),
        rows => format!("{rows} lines"),
    }
}

/// The text field that the editor changes (`Ctrl-g`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorTarget {
    /// A multi-line field of the bead form.
    Form(FormField),
}

/// `Ctrl-g`: opens the text of the field in the editor.
fn is_editor_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::CONTROL
}

/// The beads of a bead action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeadTarget {
    /// The selected bead.
    One(BeadId),
    /// The picked beads that the action changes, in the order of the tree.
    /// `skipped` is the number of picked beads to which the action does not
    /// apply.
    Picked { ids: Vec<BeadId>, skipped: usize },
}

impl From<BeadId> for BeadTarget {
    fn from(id: BeadId) -> Self {
        Self::One(id)
    }
}

impl BeadTarget {
    /// The beads that the action changes.
    pub fn ids(&self) -> &[BeadId] {
        match self {
            Self::One(id) => std::slice::from_ref(id),
            Self::Picked { ids, .. } => ids,
        }
    }

    /// The number of picked beads that the action skips. `None` for the
    /// selected bead.
    pub fn skipped(&self) -> Option<usize> {
        match self {
            Self::One(_) => None,
            Self::Picked { skipped, .. } => Some(*skipped),
        }
    }

    /// The beads in a message: the id of the selected bead, or the number
    /// of picked beads that the action changes, for example `3 beads`.
    pub fn name(&self) -> String {
        match self {
            Self::One(id) => id.to_string(),
            Self::Picked { ids, .. } => bead_count(ids.len()),
        }
    }

    /// The beads in the title of a dialog: the id of the selected bead, or
    /// the number of picked beads that the action changes, for example
    /// `3 picked beads`, or `3 of 4 picked beads` when the action skips one.
    pub fn title(&self) -> String {
        match self {
            Self::One(id) => id.to_string(),
            Self::Picked { ids, skipped: 0 } => {
                let noun = if ids.len() == 1 { "bead" } else { "beads" };
                format!("{} picked {noun}", ids.len())
            }
            Self::Picked { ids, skipped } => {
                format!("{} of {} picked beads", ids.len(), ids.len() + skipped)
            }
        }
    }
}

/// A number of beads in a message: `1 bead`, `3 beads`.
pub fn bead_count(count: usize) -> String {
    let noun = if count == 1 { "bead" } else { "beads" };
    format!("{count} {noun}")
}

/// The message about picked beads that left the list.
fn dropped_picks_text(count: usize) -> String {
    let end = if count == 1 {
        "It is not picked."
    } else {
        "They are not picked."
    };
    let noun = if count == 1 { "bead" } else { "beads" };
    format!("The list does not show {count} picked {noun} now. {end}")
}

/// The sentence about the picked beads that a change skips. A reopen skips
/// the beads that are not closed. The other changes skip the closed beads.
fn skipped_text(skipped: usize, reopen: bool) -> String {
    let noun = if skipped == 1 { "bead" } else { "beads" };
    match (reopen, skipped) {
        (false, _) => format!("Skipped {skipped} closed {noun}."),
        (true, 1) => "Skipped 1 bead that is not closed.".to_owned(),
        (true, _) => format!("Skipped {skipped} beads that are not closed."),
    }
}

/// The sentence about the picked beads that a start skips: the beads with a
/// live agent or with an agent that is starting.
fn skipped_start_text(skipped: usize) -> String {
    let noun = if skipped == 1 { "bead" } else { "beads" };
    format!("Skipped {skipped} {noun} with a live agent.")
}

/// The errors of some failed starts: each error one time, after the ids of
/// the beads that have it.
fn failures_text(failures: &[(BeadId, String)]) -> String {
    let mut groups: Vec<(Vec<&str>, &str)> = Vec::new();
    for (bead, error) in failures {
        match groups.iter_mut().find(|(_, known)| *known == error) {
            Some((ids, _)) => ids.push(bead.as_str()),
            None => groups.push((vec![bead.as_str()], error)),
        }
    }
    let groups: Vec<String> = groups
        .iter()
        .map(|(ids, error)| format!("{}: {error}", ids.join(", ")))
        .collect();
    groups.join("\n\n")
}

/// A change of a bead through `bd`. The changes of `c`, `m`, `C` and `o`
/// apply to the selected bead or to the picked beads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeadAction {
    Claim(BeadTarget),
    /// A status other than `closed`.
    SetStatus(BeadTarget, BeadStatus),
    Close {
        beads: BeadTarget,
        reason: String,
    },
    Reopen(BeadTarget),
    /// A change of the fields of a bead (`e`).
    Edit {
        bead: BeadId,
        edit: Box<BeadEdit>,
    },
}

impl BeadAction {
    /// The target of the action. `None` for the change of `e`, which has
    /// one bead at all times.
    fn target(&self) -> Option<&BeadTarget> {
        match self {
            Self::Claim(beads) | Self::SetStatus(beads, _) | Self::Reopen(beads) => Some(beads),
            Self::Close { beads, .. } => Some(beads),
            Self::Edit { .. } => None,
        }
    }

    /// The beads that the action changes.
    pub fn beads(&self) -> &[BeadId] {
        match self {
            Self::Edit { bead, .. } => std::slice::from_ref(bead),
            _ => self.target().map_or(&[], BeadTarget::ids),
        }
    }

    /// True when the action applies to the picked beads.
    fn is_picked(&self) -> bool {
        self.skipped().is_some()
    }

    /// The number of picked beads that the action skips.
    fn skipped(&self) -> Option<usize> {
        self.target().and_then(BeadTarget::skipped)
    }

    /// The beads in a message: an id, or a number of picked beads.
    fn name(&self) -> String {
        match self {
            Self::Edit { bead, .. } => bead.to_string(),
            _ => self.target().map(BeadTarget::name).unwrap_or_default(),
        }
    }

    /// The status bar message while the action runs.
    fn progress_text(&self) -> String {
        let id = self.name();
        match self {
            Self::Claim(_) => format!("Claiming {id}…"),
            Self::SetStatus(_, status) => {
                format!("Changing the status of {id} to {}…", status_label(*status))
            }
            Self::Close { .. } => format!("Closing {id}…"),
            Self::Reopen(_) => format!("Reopening {id}…"),
            Self::Edit { .. } => format!("Changing {id}…"),
        }
    }

    /// The status bar message after a success. For the picked beads, it
    /// gives the number of changed beads, and the number of skipped beads
    /// when the action skipped some.
    fn done_text(&self) -> String {
        let id = self.name();
        let done = match self {
            Self::Claim(_) => format!("You claimed {id}."),
            Self::SetStatus(_, status) => {
                format!("The status of {id} is now {}.", status_label(*status))
            }
            Self::Close { .. } => format!("Closed {id}."),
            Self::Reopen(_) => format!("Reopened {id}."),
            Self::Edit { .. } => format!("Changed {id}."),
        };
        match self.skipped() {
            Some(skipped) if skipped > 0 => {
                let reopen = matches!(self, Self::Reopen(_));
                format!("{done} {}", skipped_text(skipped, reopen))
            }
            _ => done,
        }
    }

    /// The title of the error after a failure.
    fn failed_title(&self) -> String {
        let id = self.name();
        match self {
            Self::Claim(_) => format!("Cannot claim {id}"),
            Self::SetStatus(..) => format!("Cannot change the status of {id}"),
            Self::Close { .. } => format!("Cannot close {id}"),
            Self::Reopen(_) => format!("Cannot reopen {id}"),
            Self::Edit { .. } => format!("Cannot change {id}"),
        }
    }
}

/// The choices of the status menu (`m`) and their keys.
pub const STATUS_CHOICES: [(BeadStatus, char); 4] = [
    (BeadStatus::Open, 'o'),
    (BeadStatus::InProgress, 'i'),
    (BeadStatus::Blocked, 'b'),
    (BeadStatus::Deferred, 'd'),
];

/// The display name of a bead status, for example `in progress`.
pub fn status_label(status: BeadStatus) -> &'static str {
    theme::bead_status_label(status, false)
}

/// The session that the Agent view shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamTarget {
    pub name: String,
    /// The pane size: columns and rows.
    pub size: (u16, u16),
    pub scrollback: u32,
    /// False for an exited session: one capture is enough.
    pub live: bool,
    /// A tmux client is attached. When it detaches, the target changes, and
    /// the stream sets the pane size again.
    pub attached: bool,
    /// The session has the live focus: the stream captures more often and
    /// reads the cursor.
    pub focused: bool,
}

/// The live focus: all keys except the exit key go to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focus {
    pub bead: BeadId,
    pub name: String,
}

/// The result of `bd show` and `bd comments` for one bead.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedDetail {
    pub detail: BeadDetail,
    pub comments: Result<Vec<Comment>, String>,
}

/// The `updated_at` and the comment count of a bead in the snapshot. A
/// loaded detail is fresh while this key does not change.
type DetailKey = (DateTime<Utc>, u32);

/// The cached detail of one bead.
#[derive(Debug, Clone, Default)]
pub struct DetailEntry {
    key: Option<DetailKey>,
    pub loading: bool,
    pub data: Option<Result<Arc<LoadedDetail>, String>>,
}

/// The git data of the project summary.
#[derive(Debug, Clone, Default)]
pub struct SummaryEntry {
    pub loading: bool,
    /// The clock when the last data came.
    loaded_at: Option<DateTime<Utc>>,
    pub data: Option<Result<Arc<ProjectGit>, String>>,
}

/// The paths, the beads backend and the agent settings of the project, for
/// the project summary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectInfo {
    /// The project root: the directory that contains the workspace.
    pub root: PathBuf,
    /// The beads workspace directory, for example `<root>/.beads`.
    pub workspace: PathBuf,
    /// The beads backend, for example `bd CLI`.
    pub backend: String,
    /// The home directory. The summary shows the paths in it with `~`.
    pub home: Option<PathBuf>,
    /// The `[agent]` settings of this process, with the flag `--no-sandbox`:
    /// the sandbox (ARCHITECTURE 8.13) and the wrapper (8.18).
    pub agent: AgentSection,
    /// The `[delegate]` settings, for the Delegate window (8.21).
    pub delegate: DelegateConfig,
    /// The `[promote]` settings, for the bead form and the Details view.
    pub promote: PromoteConfig,
    /// The `[routing]` settings, for the profiles of the start window (8.36).
    pub routing: RoutingConfig,
}

/// The selected row of a section above the beads: the project section or
/// the pull request section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRow {
    /// The title row `⌂ Project root`. The right panel shows the project
    /// summary.
    Title,
    /// The row of the current project session, or the start row when the
    /// project has no session.
    Session,
    /// A terminal row of the project section: [`App::selected_terminal`].
    Terminal,
    /// The row `Activity`, below the session rows and the terminal rows.
    Activity,
    /// The row `Queue`, below Activity. The right panel shows the queue
    /// (8.30).
    Queue,
    /// The row `Deployments`, below Queue. The section shows it only
    /// when the project root has a link to its deployments. The right
    /// panel shows the deployments.
    Deployments,
    /// The title row of the pull request section.
    PrTitle,
    /// A row of the pull request section: [`App::selected_pr`].
    Pr,
}

impl ProjectRow {
    /// True for a row of the pull request section.
    pub fn in_pr_section(self) -> bool {
        matches!(self, Self::PrTitle | Self::Pr)
    }
}

/// A session row of the project section: an item of
/// [`App::project_sessions`].
#[derive(Debug, Clone, Copy)]
pub struct ProjectSessionRow<'a> {
    pub view: &'a SessionView,
    /// A helper row: the session is a helper session, and its row is below
    /// the row of its owner, with more indent.
    pub helper: bool,
}

/// A row below a bead row, or a row of a section other than its title and
/// its session rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubRow {
    /// An agent session of a bead, by its session name: a row of
    /// [`App::session_rows_of`].
    Session(String),
    /// A terminal, by its session name.
    Terminal(String),
    /// A pull request, by its number.
    Pr(u64),
}

/// The last pane capture of a session.
#[derive(Debug, Clone)]
pub struct PaneView {
    pub text: Text<'static>,
    pub cursor: Option<PaneCursor>,
    /// The program in the pane uses the alternate screen, for example
    /// Claude Code with the setting `"tui": "fullscreen"`. The pane then has
    /// no history, and the scroll keys go to the program.
    pub alternate: bool,
    /// The history lines that the capture asked for.
    pub scrollback: u32,
    /// The history size of the pane. `None` for a frame of a pane mirror.
    pub history: Option<u32>,
    /// The program in the pane reads the mouse in the SGR encoding, for
    /// example Claude Code in the alternate screen. The scroll of such a
    /// pane in the alternate screen sends wheel events.
    pub mouse: bool,
    /// The number of lines up to the last line with text.
    used: usize,
}

impl PaneView {
    pub fn new(
        text: Text<'static>,
        cursor: Option<PaneCursor>,
        alternate: bool,
        scrollback: u32,
        history: Option<u32>,
        mouse: bool,
    ) -> Self {
        let used = text
            .lines
            .iter()
            .rposition(|l| l.spans.iter().any(|s| !s.content.trim().is_empty()))
            .map_or(0, |i| i + 1);
        Self {
            text,
            cursor,
            alternate,
            scrollback,
            history,
            mouse,
            used,
        }
    }

    /// The pane line of the first line of the text. Line 0 is the first
    /// visible line of the pane, and a history line is negative. A capture
    /// starts at the first history line when the history is shorter than
    /// the scroll back.
    pub fn first(&self) -> i64 {
        let lines = self
            .history
            .map_or(self.scrollback, |h| h.min(self.scrollback));
        -i64::from(lines)
    }

    /// The pane line at the top of the pane area of `height` rows, with the
    /// scroll offset `scroll` of the Agent view. At the live end, the
    /// bottom of the output (the input box) stays on the screen when the
    /// pane is taller than the panel, and the history stays above.
    pub fn top(&self, scroll: u32, height: u16) -> i64 {
        let first = self.first();
        if scroll == 0 {
            let used = i64::try_from(self.used).unwrap_or(i64::MAX);
            (first + used - i64::from(height)).max(0)
        } else {
            (-i64::from(scroll)).max(first)
        }
    }

    /// The text of the pane line `line`, up to the last line with text.
    pub fn line(&self, line: i64) -> Option<&Line<'static>> {
        let index = usize::try_from(line - self.first()).ok()?;
        self.text.lines.get(index).filter(|_| index < self.used)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

/// A message in the status bar. It replaces the key hints for a few seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Flash {
    pub level: Level,
    pub text: String,
    until: DateTime<Utc>,
}

/// A dialog or an input over the main screen.
#[derive(Debug, Clone)]
pub enum Overlay {
    /// The help. `scroll` is the first visible help line. `query` is the
    /// search: the rows that do not match it are gray.
    Help {
        scroll: usize,
        query: Input,
    },
    Filter(Input),
    ConfirmStop {
        bead: BeadId,
        name: String,
    },
    /// Asks before `U` resumes a project session without the lock of the
    /// project root. A `live` session stops first.
    ConfirmUnlock {
        name: String,
        live: bool,
    },
    /// The request of an agent for a pull of the project root (`F`). The
    /// pull runs only in the git state that the dialog shows.
    ConfirmRootPull(Box<RootPullOffer>),
    /// Asks before `x` stops a terminal. `label` is the text of its row.
    ConfirmStopTerminal {
        name: String,
        label: String,
    },
    /// Asks before `D` removes the worktree of an exited session. `state` is
    /// the last git state of the worktree. `terminals` is the number of
    /// terminals in the worktree: they stop with it.
    ConfirmRemove {
        name: String,
        worktree: Worktree,
        state: Option<WorktreeState>,
        terminals: usize,
    },
    /// Asks before `D` removes the record of an exited session without a
    /// worktree, for example a project session.
    ConfirmForget {
        bead: BeadId,
        name: String,
    },
    /// Asks before `q` quits bdm.
    ConfirmQuit,
    /// Asks before one more agent starts on a bead with a live agent.
    ConfirmStart {
        bead: BeadId,
        title: String,
        choice: StartChoice,
    },
    /// The start window (`t`): starts an agent or a terminal on a bead, on
    /// the project root or on a pull request.
    StartForm(Box<StartForm>),
    /// The Delegate window (`O`): starts a delegated run or shows the run
    /// of the project (ARCHITECTURE 8.21).
    Delegate(Box<DelegateWindow>),
    /// The status menu (`m`). `index` is the selected choice of
    /// [`STATUS_CHOICES`].
    StatusMenu {
        beads: BeadTarget,
        index: usize,
    },
    /// The input of the close reason (`C`). The reason is optional.
    CloseReason {
        beads: BeadTarget,
        input: Input,
    },
    /// The rename dialog (`E`) of an agent session or a terminal.
    Rename(RenameDialog),
    /// The bead form: a new bead (`+`) or a change of a bead (`e`).
    BeadForm(Box<BeadForm>),
    /// The folder picker of the bead form (`space` on the field `Paths`).
    Folders(Box<FolderPicker>),
    /// The expected paths of an agent session, and its changes outside them
    /// (`p`).
    Paths(PathsWindow),
    /// The terminal menu (`T`): selects the directory of a new terminal or
    /// of a window. `index` is the selected entry of `dirs`.
    TerminalMenu {
        dirs: Vec<TerminalDir>,
        index: usize,
    },
    /// The base branch menu of a pull request (`u`). `index` is the
    /// selected entry of `bases`.
    PrMenu {
        bead: BeadId,
        name: String,
        branch: String,
        bases: Vec<BaseBranch>,
        index: usize,
    },
    /// Asks before a pull request when the worktree has files with changes
    /// that are not committed: the pull request does not contain them.
    ConfirmPr {
        bead: BeadId,
        branch: String,
        base: String,
        uncommitted: u32,
    },
    Error {
        title: String,
        body: String,
    },
    /// The decision inbox (`i`, ARCHITECTURE 8.22).
    Decisions(Box<Inbox>),
    /// The browser of the conversation history (`B`, 8.23).
    History(Box<crate::tui::history::Browser>),
    /// The workflow editor (`V`, 9.17).
    Course(Box<crate::tui::course::Window>),
    /// The runs (`W`, 9.18).
    Runs(Box<crate::tui::runs::Window>),
    /// The form of an add to the queue or of an approval (8.30).
    QueueForm(Box<crate::tui::queue::QueueForm>),
    /// The question before the entry of this bead leaves the queue.
    QueueRemove(crate::tui::queue::Target),
    /// The usage limits of the providers (`%`, 8.35).
    Capacity(Box<CapacityWindow>),
}

impl Overlay {
    /// True for a dialog that applies to the picked beads.
    fn on_picks(&self) -> bool {
        match self {
            Self::StatusMenu { beads, .. } | Self::CloseReason { beads, .. } => {
                beads.skipped().is_some()
            }
            Self::StartForm(form) => form.picked.is_some(),
            _ => false,
        }
    }
}

/// The session of the base branch menu (`u`), and the base branches when
/// the menu is open.
#[derive(Debug, Clone)]
struct PrMenu {
    bead: BeadId,
    /// The session name.
    name: String,
    /// The session branch.
    branch: String,
    bases: Vec<BaseBranch>,
}

/// The inputs of a new [`App`].
#[derive(Debug, Clone)]
pub struct AppInit {
    /// The workspace label in the tree title.
    pub workspace: String,
    /// The paths and the beads backend, for the project summary.
    pub project: ProjectInfo,
    pub tools: ToolReport,
    /// `Err` with the reason when tmux does not work.
    pub tmux: Result<(), String>,
    pub ui: UiConfig,
    /// The content of the TUI state file, if it has a valid one.
    pub ui_state: Option<UiState>,
    pub show_closed: bool,
    /// The sort mode of the setting `beads.sort`.
    pub sort: TreeSort,
    pub warnings: Vec<String>,
    pub clock: DateTime<Utc>,
    /// The offset of the local time zone, for the clock times in the tree.
    pub local_offset: FixedOffset,
    pub screen: (u16, u16),
    /// The agent definitions, for the start window.
    pub agents: Vec<AgentChoice>,
    /// The id of the default agent (`agent.default`).
    pub default_agent: String,
    /// How the terminal menu opens a window outside bdm. `None`: the menu
    /// has no window.
    pub window: Option<WindowMode>,
    /// The link of the project root to its deployments
    /// ([`super::deployments::link`]). `None`: no Deployments row and no
    /// load.
    pub deployments: Option<DeploymentsLink>,
}

/// An agent definition in the start window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentChoice {
    /// The id of the agent definition, for example `codex`.
    pub id: String,
    /// The display name, for example `Codex`.
    pub name: String,
    /// The agent can get a model (`launch.model_args`).
    pub takes_model: bool,
    /// The setting `agents.<id>.model`.
    pub model: Option<String>,
    /// The models that the agent can use.
    pub models: ModelList,
    /// The effort levels of the agent. Empty: the agent has none.
    pub efforts: Vec<String>,
    /// The setting `agents.<id>.effort`.
    pub effort: Option<String>,
}

impl AgentChoice {
    /// The definitions of `agents`, in the order of their ids, with the
    /// settings of `config`.
    pub fn all(agents: &AgentRegistry, config: &Config) -> Vec<AgentChoice> {
        agents
            .defs()
            .map(|def| {
                let config = config.agent_config(&def.id);
                AgentChoice {
                    id: def.id.clone(),
                    name: def.name.clone(),
                    takes_model: def.launch.takes_model(),
                    model: config.model,
                    models: match def.models {
                        Some(_) => ModelList::NotLoaded,
                        None => ModelList::Unsupported,
                    },
                    efforts: def.launch.efforts.clone(),
                    effort: config.effort,
                }
            })
            .collect()
    }

    /// What the definition tells about the model and the effort, for the
    /// check of a profile.
    pub fn traits(&self) -> AgentTraits<'_> {
        AgentTraits {
            takes_model: self.takes_model,
            efforts: &self.efforts,
        }
    }
}

/// The models of an agent in the start window. The list comes from the agent
/// CLI and stays in memory until the end of the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelList {
    /// The agent definition has no `[models]` table.
    Unsupported,
    /// The start window did not show the agent, or the last try failed and
    /// the window opened again.
    NotLoaded,
    Loading,
    Loaded(Vec<ModelEntry>),
    /// Why there is no list.
    Failed(String),
}

impl ModelList {
    /// The models, when the list is there.
    pub fn entries(&self) -> &[ModelEntry] {
        match self {
            Self::Loaded(entries) => entries,
            _ => &[],
        }
    }

    /// The models for the check of a profile, or why there is no list.
    pub fn known(&self) -> KnownModels<'_> {
        match self {
            Self::Loaded(entries) => Ok(entries),
            Self::Unsupported => Err(NotChecked::NoModelList),
            Self::NotLoaded | Self::Loading => Err(NotChecked::ListLoading),
            Self::Failed(_) => Err(NotChecked::ListFailed),
        }
    }
}

/// The complete TUI state.
#[derive(Debug)]
pub struct App {
    pub workspace: String,
    pub project: ProjectInfo,
    pub tools: ToolReport,
    pub tmux: Result<(), String>,
    ui: UiConfig,
    pub clock: DateTime<Utc>,
    pub local_offset: FixedOffset,
    pub screen: Rect,
    /// The visible panel when the screen shows one panel: in the narrow
    /// layout and in the full-screen mode.
    pub panel: Panel,
    /// The full-screen mode: a wide screen shows only [`Self::panel`].
    pub full_screen: bool,
    /// The width of the tree panel in the wide layout, in percent of the
    /// screen width. [`UiState::start_tree_width`] gives the start value.
    pub tree_percent: u16,
    /// The sort mode of the bead list. [`UiState::start_sort`] gives the
    /// start value, and `s` selects the next sort mode.
    pub sort: TreeSort,
    /// The sort mode of the setting `beads.sort`.
    sort_setting: TreeSort,
    /// The TUI state in the state file, or the start values.
    saved_ui_state: UiState,
    /// The clock at the last `<`, `>`, drag or `s` that changed the tree
    /// panel width or the sort mode, until bdm saves the TUI state.
    ui_state_changed: Option<DateTime<Utc>>,
    /// A press of the left button on the separator started a drag, and the
    /// release did not come yet.
    separator_drag: bool,
    narrow_toggled: bool,
    pub tree: Option<BeadTree<AgentMark>>,
    pub tree_state: TreeState,
    pub tree_offset: usize,
    pub filter: TreeFilter,
    pub beads_error: Option<String>,
    pub sessions: Arc<Vec<SessionView>>,
    /// The terminals of the workspace, the oldest first.
    pub terminals: Arc<Vec<TerminalView>>,
    /// The selected row below the selected bead: a terminal or a pull
    /// request. Also a terminal row of the project section with
    /// [`ProjectRow::Terminal`], and a row of the pull request section with
    /// [`ProjectRow::Pr`].
    sub_row: Option<SubRow>,
    /// The open pull requests (ARCHITECTURE 8.16).
    pub prs: PrEntry,
    /// The pull request section shows its rows. `h` and `l` on the section
    /// change it.
    pub prs_open: bool,
    /// The git state of the project root, for the project section.
    pub root_state: Option<RootState>,
    /// The request for a pull of the project root that waits.
    pub root_pull: Option<RootPullOffer>,
    /// The git data of the project summary.
    pub summary: SummaryEntry,
    /// The right panel showed the project summary at the last sync.
    summary_open: bool,
    sessions_seen: bool,
    /// The sessions with a running promotion (`promote.on_finish`).
    promoting: HashSet<String>,
    /// The agent session that the user selected for a bead, by name.
    chosen: HashMap<BeadId, String>,
    pub details: HashMap<BeadId, DetailEntry>,
    /// The right panel view that the user selected last.
    pub view: PanelView,
    pub overlay: Option<Overlay>,
    /// The setting of the conversation history ([`App::set_history`]).
    history: crate::tui::history::Setting,
    /// The agents and the configuration for the courses
    /// ([`App::set_machine`]).
    pub machine: Option<crate::tui::course::Machine>,
    /// The number of the last window of the workflow editor.
    course_windows: u64,
    /// The number of the last request of the start window for a plan.
    start_requests: u64,
    /// The number of the last command of a Delegate window.
    delegate_requests: u64,
    /// The check for a run that needs the operator started.
    run_checked: bool,
    pub flash: Option<Flash>,
    notices: VecDeque<(Level, String)>,
    pub detail_scroll: usize,
    pub agent_scroll: u32,
    /// The sessions with an alternate screen pane that a scroll key of bdm
    /// scrolled. `Esc` and the live focus send them back to the live end.
    pub pane_scrolled: HashSet<String>,
    /// The wheel events in one direction since the last scroll key to a
    /// pane in the alternate screen: positive down, negative up.
    pane_wheel: i8,
    pub frames: HashMap<String, PaneView>,
    pub pane_errors: HashMap<String, String>,
    pub starting: HashSet<BeadId>,
    /// The live focus on an agent, if any.
    pub focus: Option<Focus>,
    /// The text selection with the mouse, from the press of the left
    /// button to its release.
    pub selection: Option<Selection>,
    pub exit_key: HotKey,
    /// The key of the full-screen mode.
    pub full_screen_key: HotKey,
    /// The user holds `Alt`. Only the full kitty keyboard protocol reports
    /// it (`ui.number_hints = "auto"`).
    alt_held: bool,
    /// The user holds AltGr, in the full kitty keyboard protocol.
    alt_gr_held: bool,
    /// The panes, the Activity panel, the Queue panel and the Deployments
    /// panel that the user used, the most recent first. `Alt-Tab` goes back
    /// to them (9.12).
    recent: Vec<RecentEntry>,
    /// The history entry of the selected row at the last sync.
    selected_entry: Option<RecentEntry>,
    /// The selection came to [`Self::selected_entry`] with a move by rows,
    /// and no other key came after it: the selection only passes the row.
    entry_passing: bool,
    /// The current message moved the selection by rows: `j` `k`, the
    /// arrows, or the wheel over the tree.
    stepped: bool,
    /// The selected row of the project section, if any. The tree keeps its
    /// own selection.
    project_row: Option<ProjectRow>,
    /// The agent definitions, for the start window.
    pub agents: Vec<AgentChoice>,
    /// The id of the default agent.
    pub default_agent: String,
    /// How the terminal menu opens a window outside bdm.
    pub window: Option<WindowMode>,
    /// The pull requests of `u` by branch, from the start of the job to the
    /// first list that loads after the job.
    pr_sends: HashMap<String, PrSend>,
    /// The step of the animation of the push marker.
    pub animation: u32,
    /// The values of the last create that failed, for the next form.
    draft: Option<NewBead>,
    /// The last change of a bead that failed, for the next form of the bead.
    edit_draft: Option<(BeadId, BeadEdit)>,
    /// The new bead to select when the tree has it.
    created: Option<BeadId>,
    selected: Option<BeadId>,
    /// The pull request of the selected row at the last sync.
    selected_pr_number: Option<u64>,
    /// The diff view of the right panel (`d`), if it is open.
    pub diff_view: Option<DiffView>,
    /// The diffs of the pull requests and the session branches, each for
    /// one head commit.
    diffs: HashMap<DiffTarget, DiffEntry>,
    /// The program of `ui.diff_filter` is not on the `PATH`.
    filter_missing: bool,
    pub activity: ActivityState,
    /// The deployments of the project, for the Deployments row, and the
    /// focus on the Deployments panel.
    pub deployments: DeploymentsState,
    /// The queue of the beads to start next (8.30), and the focus on the
    /// Queue panel.
    pub queue: crate::tui::queue::QueueState,
    /// The runs of the project (9.18). `None` before the first read.
    pub runs: Option<crate::tui::runs::Found>,
    stream: Option<StreamTarget>,
    /// The uses of the features (ARCHITECTURE 8.34).
    uses: usage::Uses,
    dirty: bool,
}

impl App {
    pub fn new(init: AppInit) -> Self {
        let exit_key = HotKey::parse(&init.ui.focus_exit_key);
        let full_screen_key = HotKey::parse(&init.ui.full_screen_key);
        let tree_percent = UiState::start_tree_width(init.ui_state.as_ref(), init.ui.tree_width);
        let sort = UiState::start_sort(init.ui_state.as_ref(), init.sort);
        let saved_ui_state = UiState {
            tree_width: tree_percent,
            tree_width_setting: init.ui.tree_width,
            sort,
            sort_setting: init.sort,
        };
        let pr_scope = init.ui.pull_requests;
        let mut app = Self {
            workspace: init.workspace,
            project: init.project,
            tools: init.tools,
            tmux: init.tmux,
            view: init.ui.default_view,
            tree_percent,
            sort,
            sort_setting: init.sort,
            saved_ui_state,
            ui_state_changed: None,
            separator_drag: false,
            ui: init.ui,
            clock: init.clock,
            local_offset: init.local_offset,
            screen: Rect::new(0, 0, init.screen.0, init.screen.1),
            panel: Panel::Tree,
            full_screen: false,
            narrow_toggled: false,
            tree: None,
            tree_state: TreeState::new(),
            tree_offset: 0,
            filter: TreeFilter {
                show_closed: init.show_closed,
                ..TreeFilter::default()
            },
            beads_error: None,
            sessions: Arc::new(Vec::new()),
            terminals: Arc::new(Vec::new()),
            sub_row: None,
            prs: PrEntry::new(pr_scope),
            prs_open: true,
            root_state: None,
            root_pull: None,
            summary: SummaryEntry::default(),
            summary_open: false,
            sessions_seen: false,
            promoting: HashSet::new(),
            chosen: HashMap::new(),
            details: HashMap::new(),
            overlay: None,
            history: crate::tui::history::Setting::default(),
            machine: None,
            course_windows: 0,
            start_requests: 0,
            delegate_requests: 0,
            run_checked: false,
            flash: None,
            notices: VecDeque::new(),
            detail_scroll: 0,
            agent_scroll: 0,
            pane_scrolled: HashSet::new(),
            pane_wheel: 0,
            frames: HashMap::new(),
            pane_errors: HashMap::new(),
            starting: HashSet::new(),
            focus: None,
            selection: None,
            exit_key: exit_key.as_ref().copied().unwrap_or(HotKey::EXIT),
            full_screen_key: full_screen_key
                .as_ref()
                .copied()
                .unwrap_or(HotKey::FULL_SCREEN),
            alt_held: false,
            alt_gr_held: false,
            recent: Vec::new(),
            selected_entry: None,
            entry_passing: false,
            stepped: false,
            project_row: None,
            agents: init.agents,
            default_agent: init.default_agent,
            window: init.window,
            pr_sends: HashMap::new(),
            animation: 0,
            draft: None,
            edit_draft: None,
            created: None,
            selected: None,
            selected_pr_number: None,
            diff_view: None,
            diffs: HashMap::new(),
            filter_missing: false,
            activity: ActivityState::default(),
            deployments: DeploymentsState::new(init.deployments),
            queue: crate::tui::queue::QueueState::default(),
            runs: None,
            stream: None,
            uses: usage::Uses::default(),
            dirty: true,
        };
        for warning in init.warnings {
            app.notice(Level::Warn, warning);
        }
        if let Err(e) = exit_key {
            let label = app.exit_key.label();
            app.notice(
                Level::Warn,
                format!("ui.focus_exit_key: {e}. bdm uses {label}."),
            );
        }
        if let Err(e) = full_screen_key {
            let label = app.full_screen_key.label();
            app.notice(
                Level::Warn,
                format!("ui.full_screen_key: {e}. bdm uses {label}."),
            );
        }
        if app.full_screen_key == app.exit_key {
            let label = app.exit_key.label();
            app.notice(
                Level::Warn,
                format!(
                    "ui.full_screen_key: {label} is also ui.focus_exit_key. \
                     During the focus, {label} ends the focus."
                ),
            );
        }
        app
    }

    /// Returns true once after each change of the state that needs a draw.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn areas(&self) -> Areas {
        layout::compute(self.screen, self.panel, self.tree_percent, self.full_screen)
    }

    pub fn is_narrow(&self) -> bool {
        layout::is_narrow(self.screen)
    }

    /// True when the screen shows one panel: in the narrow layout and in
    /// the full-screen mode. Then the keys of the narrow layout apply.
    pub fn one_panel(&self) -> bool {
        self.is_narrow() || self.full_screen
    }

    /// The hint of the full-screen key. `None` on a narrow screen without
    /// the full-screen mode: the key changes nothing there.
    pub fn full_screen_hint(&self) -> Option<(&'static str, &'static str)> {
        if self.full_screen {
            Some(keymap::TWO_PANELS_HINT)
        } else if self.is_narrow() {
            None
        } else {
            Some(keymap::FULL_SCREEN_HINT)
        }
    }

    /// The right panel gets the keys and the accent border.
    pub fn right_has_keys(&self) -> bool {
        self.focus.is_some()
            || self.diff_view.is_some()
            || self.activity.focus
            || self.queue.focus
            || self.deployments.focus
    }

    /// The full-screen key: gives the screen to the active panel, or shows
    /// the two panels again. The right panel is the active panel while it
    /// has the keys: in the live focus, in the diff view and in the focus
    /// on Activity, Queue or Deployments. A narrow screen has no
    /// full-screen mode.
    fn toggle_full_screen(&mut self) {
        if self.is_narrow() && !self.full_screen {
            let text = format!(
                "The screen shows one panel. The full-screen mode needs {} columns or more.",
                layout::NARROW_WIDTH
            );
            self.flash(Level::Info, text);
            return;
        }
        self.full_screen = !self.full_screen;
        self.selection = None;
        self.separator_drag = false;
        if self.full_screen && !self.is_narrow() {
            self.panel = if self.right_has_keys() {
                Panel::Right
            } else {
                Panel::Tree
            };
            self.narrow_toggled = false;
        }
        if self.full_screen {
            self.used(Feature::ScreenFull);
        }
    }

    /// True during a drag of the separator.
    pub fn separator_drag(&self) -> bool {
        self.separator_drag
    }

    /// True when the right panel is on the screen.
    pub fn right_visible(&self) -> bool {
        !self.one_panel() || self.panel == Panel::Right
    }

    /// The selected row: [`PROJECT_ID`] for a row of the project section,
    /// else the selected bead. `None` for a row of the pull request section
    /// and for the Activity, Queue and Deployments rows.
    pub fn selected_id(&self) -> Option<&BeadId> {
        match self.project_row {
            Some(ProjectRow::Activity | ProjectRow::Queue | ProjectRow::Deployments) => None,
            Some(row) if row.in_pr_section() => None,
            Some(_) => Some(&PROJECT_ID),
            None => self.tree_state.selected(),
        }
    }

    /// True when a row of the project section is selected: the title row,
    /// a session row, the start row or a terminal row.
    pub fn project_selected(&self) -> bool {
        matches!(
            self.project_row,
            Some(ProjectRow::Title | ProjectRow::Session | ProjectRow::Terminal)
        )
    }

    /// True when a row of a section above the beads is selected.
    pub fn header_selected(&self) -> bool {
        self.project_row.is_some()
    }

    /// The selected row of the project section, if any.
    pub fn project_row(&self) -> Option<ProjectRow> {
        self.project_row
    }

    /// The root beads of `Alt-1` to `Alt-9`, in this order: the roots of the
    /// group in progress, then the roots of the closed group, from the top.
    pub fn number_targets(&self) -> Vec<BeadId> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let roots: Vec<(BeadId, BeadStatus)> = self
            .rows()
            .into_iter()
            .filter(|row| row.depth == 0)
            .filter_map(|row| tree.bead(&row.id).map(|b| (row.id, b.status)))
            .collect();
        [BeadStatus::InProgress, BeadStatus::Closed]
            .into_iter()
            .flat_map(|group| roots.iter().filter(move |(_, s)| *s == group))
            .map(|(id, _)| id.clone())
            .take(9)
            .collect()
    }

    /// True when the tree shows the numbers of `Alt-0` to `Alt-9`.
    pub fn number_hints_shown(&self) -> bool {
        match self.ui.number_hints {
            NumberHints::Always => true,
            NumberHints::Auto => self.alt_held && self.wants_all_keys(),
            NumberHints::Never => false,
        }
    }

    /// True when bdm needs the full kitty keyboard protocol: it reports a
    /// held `Alt` for the number hints. Only the tree takes it. Text input,
    /// for example to an agent, keeps the plain keys.
    pub fn wants_all_keys(&self) -> bool {
        self.ui.number_hints == NumberHints::Auto && self.focus.is_none() && self.overlay.is_none()
    }

    /// True when the title row of the project section is selected.
    pub fn title_selected(&self) -> bool {
        self.project_row == Some(ProjectRow::Title)
    }

    /// True when the right panel shows the project summary.
    pub fn summary_visible(&self) -> bool {
        self.project_selected() && self.right_visible() && self.right_view() == PanelView::Details
    }

    /// The position of the current project session in the session rows of
    /// the project section ([`Self::project_sessions`]). The project section
    /// selects this row.
    pub fn project_index(&self) -> Option<usize> {
        let name = &self.session_for(&PROJECT_ID)?.session.name;
        self.sessions_in_row_order(&PROJECT_ID)
            .iter()
            .position(|s| &s.session.name == name)
    }

    /// The project rows on the screen: the session rows
    /// ([`Self::project_sessions`]), or one row that starts a session, then
    /// the terminal rows. The sections above the beads use at most half of
    /// the tree panel, and the window keeps the selected terminal row, else
    /// the row of the current project session, on the screen. This row can
    /// be a helper row.
    pub fn project_window(&self) -> Range<usize> {
        let sessions = self.sessions_of(&PROJECT_ID).len().max(1);
        let terminals = self.terminals_of(&PROJECT_ID);
        let shown = self.header_rows().0;
        let selected = self
            .selected_terminal()
            .filter(|_| self.project_row == Some(ProjectRow::Terminal))
            .and_then(|t| terminals.iter().position(|o| o.name == t.name))
            .map(|i| sessions + i);
        let anchor = selected.or(self.project_index()).unwrap_or(0);
        let first = (anchor + 1).saturating_sub(shown);
        first..first + shown
    }

    /// The lines of the sections above the beads other than the rows of
    /// [`Self::header_rows`]: [`PROJECT_CHROME`], the Deployments row and
    /// the title row of the pull request section.
    fn header_chrome(&self) -> usize {
        PROJECT_CHROME
            + usize::from(self.deployments_shown())
            + usize::from(self.pr_section_shown())
    }

    /// The number of lines of the sections above the beads.
    fn project_height(&self) -> usize {
        let (project, prs) = self.header_rows();
        self.header_chrome() + project + prs
    }

    pub fn selected_bead(&self) -> Option<&Bead> {
        self.tree.as_ref()?.bead(self.selected_id()?)
    }

    /// The number of picked beads. While it is not zero, the bead keys
    /// `c`, `m`, `C`, `o` and `y` and the start key `t` apply to the picked
    /// beads.
    pub fn picked_count(&self) -> usize {
        self.tree_state.picked_count()
    }

    /// True when the row of a bead is selected, and not a row below it.
    /// `space` picks the bead of this row.
    pub fn bead_row_selected(&self) -> bool {
        !self.header_selected() && self.sub_row.is_none() && self.selected_bead().is_some()
    }

    /// The picked beads in the order of the tree, also those that the
    /// operator hides with the filter or a collapse. A bead that a different
    /// change hides is not picked ([`App::drop_hidden_picks`]).
    pub fn picked_beads(&self) -> Vec<&Bead> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let picked = self.tree_state.picked(tree);
        picked.iter().filter_map(|id| tree.bead(id)).collect()
    }

    /// The agent sessions of a bead, the oldest first.
    pub fn sessions_of(&self, id: &BeadId) -> Vec<&SessionView> {
        let mut list: Vec<&SessionView> = self
            .sessions
            .iter()
            .filter(|s| has_row_key(&s.session, id))
            .collect();
        list.sort_by(|a, b| {
            (a.session.created_at, &a.session.name).cmp(&(b.session.created_at, &b.session.name))
        });
        list
    }

    /// The session rows of the project section in the drawn order
    /// (ARCHITECTURE 9.7): the project sessions, the oldest first, then the
    /// branch review sessions (`bdm review --branch`), the oldest first. The
    /// helper sessions of an owner come directly below the row of the owner,
    /// the oldest first. A branch review session with an owner is a helper
    /// session too. A helper session whose owner has no row of its own in
    /// the section, for example after the removal of the owner record, gets
    /// a row of its own.
    pub fn project_sessions(&self) -> Vec<ProjectSessionRow<'_>> {
        let list = self.sessions_of(&PROJECT_ID);
        // Only a project session without an owner owns rows, so a helper
        // row never has helper rows below it.
        let owns = |owner: &SessionView, helper: &SessionView| {
            owner.session.is_project()
                && owner.session.owner.is_none()
                && helper.session.owner.as_deref() == Some(owner.session.name.as_str())
        };
        let (reviews, projects): (Vec<&SessionView>, Vec<&SessionView>) = list
            .iter()
            .partition(|view| view.session.is_branch_review() || view.session.is_validation());
        let mut rows = Vec::with_capacity(list.len());
        for &view in projects.iter().chain(&reviews) {
            if list.iter().any(|owner| owns(owner, view)) {
                continue;
            }
            rows.push(ProjectSessionRow {
                view,
                helper: false,
            });
            rows.extend(
                list.iter()
                    .filter(|helper| owns(view, helper))
                    .map(|&view| ProjectSessionRow { view, helper: true }),
            );
        }
        rows
    }

    /// The agent sessions of the row key `id` in the order of their rows:
    /// [`Self::project_sessions`] for the project section, else the oldest
    /// first. `j` `k`, `[` `]` and `n` `N` go through the sessions in this
    /// order.
    pub fn sessions_in_row_order(&self, id: &BeadId) -> Vec<&SessionView> {
        if *id == PROJECT_ID {
            self.project_sessions()
                .into_iter()
                .map(|row| row.view)
                .collect()
        } else {
            self.sessions_of(id)
        }
    }

    /// The agent session rows below a bead row: all sessions of the bead
    /// when the bead has more than one agent session or terminal, else none.
    /// With one session and no terminal, the bead row stands for the
    /// session. The project section and the pull requests have their own
    /// session rows or marks.
    pub fn session_rows_of(&self, id: &BeadId) -> Vec<&SessionView> {
        if *id == PROJECT_ID || review_number(id).is_some() {
            return Vec::new();
        }
        let list = self.sessions_of(id);
        let group = match list.len() {
            0 => false,
            1 => !self.terminals_of(id).is_empty(),
            _ => true,
        };
        if group { list } else { Vec::new() }
    }

    /// The selected agent session row below a bead, if any.
    pub fn selected_session_row(&self) -> Option<&SessionView> {
        let Some(SubRow::Session(name)) = &self.sub_row else {
            return None;
        };
        let id = self
            .tree_state
            .selected()
            .filter(|_| self.project_row.is_none())?;
        self.sessions_of(id)
            .into_iter()
            .find(|s| s.session.name == *name)
    }

    /// The selected session of a bead: the session that the user selected,
    /// else the most urgent live session, else the newest session.
    pub fn session_for(&self, id: &BeadId) -> Option<&SessionView> {
        let list = self.sessions_of(id);
        let chosen = self
            .chosen
            .get(id)
            .and_then(|name| list.iter().find(|s| &s.session.name == name));
        if let Some(view) = chosen {
            return Some(view);
        }
        // `max_by_key` gives the last of equal items: the newest.
        let live = list
            .iter()
            .filter(|s| s.is_live())
            .max_by_key(|s| AgentMark(s.status));
        live.or(list.last()).copied()
    }

    /// The session of the selected row. The title row of the project
    /// section and a terminal row have no session. A pull request row has
    /// its review sessions. A session row below a bead has its own session,
    /// and the bead row keeps the selected session of the bead.
    pub fn selected_session(&self) -> Option<&SessionView> {
        if let Some(pr) = self.selected_pr() {
            return self.session_for(&review_key(pr.number()));
        }
        if matches!(self.sub_row, Some(SubRow::Session(_))) {
            return self.selected_session_row();
        }
        if self.title_selected() || self.sub_row.is_some() {
            return None;
        }
        self.session_for(self.selected_id()?)
    }

    /// True on a bead row with session rows below it: the session rows are
    /// below the bead row, as the session rows of the project section are
    /// below its title row.
    fn group_row_selected(&self) -> bool {
        self.project_row.is_none()
            && self.sub_row.is_none()
            && self
                .tree_state
                .selected()
                .is_some_and(|id| !self.session_rows_of(id).is_empty())
    }

    /// Makes `name` the selected session of `id`. When the bead `id` is
    /// selected and has session rows, the row of the session gets the
    /// selection.
    fn choose_session(&mut self, id: BeadId, name: String) {
        let row = self.project_row.is_none()
            && self.tree_state.selected() == Some(&id)
            && self
                .session_rows_of(&id)
                .iter()
                .any(|s| s.session.name == name);
        self.chosen.insert(id, name.clone());
        self.agent_scroll = 0;
        if row {
            self.select_sub(Some(SubRow::Session(name)));
        }
    }

    /// The row key of the agent keys: the review key on a pull request row,
    /// else the selected bead or the project.
    pub fn agent_row_key(&self) -> Option<BeadId> {
        match self.selected_pr() {
            Some(pr) => Some(review_key(pr.number())),
            None => self.selected_id().cloned(),
        }
    }

    /// The position of the selected session in the sessions of its bead,
    /// in the order of the rows, counted from 1, and the number of sessions.
    pub fn session_position(&self) -> Option<(usize, usize)> {
        let id = self.agent_row_key()?;
        let name = &self.selected_session()?.session.name;
        let list = self.sessions_in_row_order(&id);
        let index = list.iter().position(|s| &s.session.name == name)?;
        Some((index + 1, list.len()))
    }

    /// True when the row key `id` has a live agent session. A branch review
    /// session is on the project section, but it is not a project session,
    /// so it does not count for `P`.
    fn has_live_session(&self, id: &BeadId) -> bool {
        self.sessions.iter().any(|s| {
            let own = !s.session.is_branch_review()
                && !s.session.is_validation()
                && !s.session.is_reading();
            has_row_key(&s.session, id) && own && s.is_live()
        })
    }

    /// True when a start on the picked beads (`t`) skips the bead: it has a
    /// live agent, or its agent is starting.
    pub fn start_skips(&self, id: &BeadId) -> bool {
        self.starting.contains(id) || self.has_live_session(id)
    }

    /// The view of the right panel: the selected view when the row has an
    /// agent session, else Details (ARCHITECTURE 9.3). The session row of
    /// the project section has both views also without a session: the
    /// Agent view then tells how to start one. The Details view of the
    /// project section is the project summary.
    pub fn right_view(&self) -> PanelView {
        if self.has_views() {
            self.view
        } else {
            PanelView::Details
        }
    }

    /// True when `Tab` changes the view of the right panel.
    pub fn has_views(&self) -> bool {
        self.project_row == Some(ProjectRow::Session)
            || self.selected_session().is_some()
            || self.selected_terminal().is_some()
    }

    /// The pane size of the Agent view: the right panel without its status
    /// line.
    pub fn pane_size(&self) -> (u16, u16) {
        let (w, h) = self.areas().right_size();
        (w.max(1), h.saturating_sub(1).max(1))
    }

    /// The number of live agent sessions.
    pub fn live_agents(&self) -> usize {
        self.sessions.iter().filter(|s| s.is_live()).count()
    }

    /// True when the tree panel shows the filter line.
    pub fn filter_line(&self) -> bool {
        matches!(self.overlay, Some(Overlay::Filter(_))) || !self.filter.query.trim().is_empty()
    }

    /// The number of bead rows on the screen.
    pub fn tree_height(&self) -> usize {
        let height = self.areas().tree.map_or(0, |r| usize::from(r.height));
        height.saturating_sub(usize::from(self.filter_line()) + self.project_height())
    }

    pub fn rows(&self) -> Vec<TreeRow<AgentMark>> {
        self.tree
            .as_ref()
            .map(|tree| tree.rows(&self.tree_state))
            .unwrap_or_default()
    }

    /// The age of the selected session, as shown in the Agent view.
    pub fn age_label(&self) -> Option<String> {
        let session = self.selected_session()?;
        Some(text::age(self.clock - session.session.run_started_at()))
    }

    /// The time since the last activity of a session, as the project
    /// section shows it, for example `4m`.
    pub fn activity_age(&self, view: &SessionView) -> String {
        text::coarse_age(self.clock - view.last_activity)
    }

    /// The start time of the current run of a session in local time:
    /// `started 09:12`.
    pub fn started_text(&self, view: &SessionView) -> String {
        let started = view
            .session
            .run_started_at()
            .with_timezone(&self.local_offset)
            .format("%H:%M");
        format!("started {started}")
    }

    /// The activity ages of the project sessions.
    fn project_ages(&self) -> Vec<String> {
        self.sessions_of(&PROJECT_ID)
            .into_iter()
            .map(|view| self.activity_age(view))
            .collect()
    }

    /// The age of the last change of the bead of each row, as shown in the tree.
    pub fn last_updates(&self, rows: &[TreeRow<AgentMark>]) -> Vec<Option<String>> {
        match &self.tree {
            Some(tree) => last_update::last_updates(tree, rows, &self.sessions, self.clock),
            None => Vec::new(),
        }
    }

    /// The agent marks of each bead. A start that is not complete gives a
    /// `Starting` mark, because the session comes only after the claim and
    /// the tmux start.
    fn marks(&self) -> Marks<AgentMark> {
        let mut marks: Marks<AgentMark> = HashMap::new();
        for view in self.sessions.iter() {
            marks
                .entry(row_key_of(&view.session))
                .or_default()
                .push(AgentMark(view.status));
        }
        for id in &self.starting {
            marks
                .entry(id.clone())
                .or_default()
                .push(AgentMark(AgentStatus::Starting));
        }
        marks
    }

    /// The start time of the newest agent run on each bead. It sorts the
    /// beads in progress.
    fn start_times(&self) -> StartTimes {
        let mut starts = StartTimes::new();
        for view in self.sessions.iter() {
            let at = view.session.run_started_at();
            starts
                .entry(row_key_of(&view.session))
                .and_modify(|t| *t = (*t).max(at))
                .or_insert(at);
        }
        starts
    }

    /// Gives the agent marks and the agent start times to the tree.
    fn apply_marks(&mut self) {
        let marks = self.marks();
        let starts = self.start_times();
        if let Some(tree) = &mut self.tree {
            tree.set_marks(&marks);
            tree.set_start_times(&starts);
        }
    }

    fn apply_filter(&mut self) {
        if let Some(tree) = &mut self.tree {
            tree.set_filter(&self.filter);
        }
    }

    /// The picked beads as the target of an action that applies to the beads
    /// with `applies`. It skips the other picked beads.
    fn picks_where(&self, applies: impl Fn(&Bead) -> bool) -> BeadTarget {
        let picked = self.picked_beads();
        let beads = picked.iter().filter(|bead| applies(bead));
        let ids: Vec<BeadId> = beads.map(|bead| bead.id.clone()).collect();
        let skipped = picked.len() - ids.len();
        BeadTarget::Picked { ids, skipped }
    }

    /// The filter and the picked beads that it shows, or `None` when it
    /// shows no picked bead.
    fn shown_picks(&self) -> Option<(TreeFilter, Vec<BeadId>)> {
        let shown = self.tree_state.picked_shown(self.tree.as_ref()?);
        (!shown.is_empty()).then(|| (self.filter.clone(), shown))
    }

    /// Removes the beads that left the list from the picked beads. `filter`
    /// and `shown` are the result of [`App::shown_picks`] before the message.
    /// The beads stay picked when the operator changed the filter.
    ///
    /// One message can change the beads, the marks and [`TreeFilter::keep`],
    /// so this compares only the state after all changes.
    fn drop_hidden_picks(&mut self, filter: &TreeFilter, shown: &[BeadId]) {
        let Some(tree) = &self.tree else { return };
        if !self.filter.same_choices(filter) {
            return;
        }
        let count = self.tree_state.drop_hidden(tree, shown);
        if count > 0 {
            self.notice(Level::Info, dropped_picks_text(count));
        }
    }

    fn flash(&mut self, level: Level, text: impl Into<String>) {
        self.flash = Some(Flash {
            level,
            text: text.into(),
            until: self.clock + flash_time(level),
        });
    }

    /// Queues a message that shows after the current one.
    fn notice(&mut self, level: Level, text: String) {
        if self.flash.is_none() {
            self.flash(level, text);
        } else {
            self.notices.push_back((level, text));
        }
    }

    fn expire_flash(&mut self) -> bool {
        match &self.flash {
            Some(flash) if flash.until <= self.clock => {
                self.flash = None;
                if let Some((level, text)) = self.notices.pop_front() {
                    self.flash(level, text);
                }
                true
            }
            _ => false,
        }
    }

    fn require_tmux(&mut self) -> bool {
        match &self.tmux {
            Ok(()) => true,
            Err(reason) => {
                let text = reason.clone();
                self.flash(Level::Error, text);
                false
            }
        }
    }

    /// Applies a tree action to the selected bead. It does nothing while
    /// a section above the beads is selected.
    fn with_tree(&mut self, f: impl FnOnce(&mut TreeState, &BeadTree<AgentMark>)) {
        if self.header_selected() {
            return;
        }
        self.fold(Feature::TreeExpand, f);
    }

    /// `H` or `Shift-←`: collapses all beads. A selected bead that becomes
    /// hidden gives the selection to its visible ancestor.
    fn collapse_all(&mut self) {
        self.fold(Feature::TreeExpandAll, |state, _| state.collapse_all());
    }

    /// `L` or `Shift-→`: expands all beads that have children.
    fn expand_all(&mut self) {
        self.fold(Feature::TreeExpandAll, TreeState::expand_all);
    }

    /// Selects the row above. The project section is above the pull request
    /// section, and both are above the first bead. A title row is above the
    /// other rows of its section. The terminal rows and the pull request rows
    /// of a bead are below the bead.
    fn select_up(&mut self) {
        match self.project_row {
            Some(ProjectRow::Title) => {}
            Some(ProjectRow::Session) => match self.project_index().filter(|&i| i > 0) {
                Some(index) => self.choose_project(index - 1),
                None => self.project_row = Some(ProjectRow::Title),
            },
            Some(ProjectRow::Terminal) => {
                if !self.sub_up() {
                    self.project_row = Some(ProjectRow::Session);
                    self.sub_row = None;
                    let last = self.sessions_of(&PROJECT_ID).len().saturating_sub(1);
                    self.choose_project(last);
                }
            }
            Some(ProjectRow::Activity) => self.select_last_project_row(),
            Some(ProjectRow::Queue) => self.select_activity(),
            Some(ProjectRow::Deployments) => self.select_queue(),
            Some(ProjectRow::PrTitle) => self.select_above_prs(),
            Some(ProjectRow::Pr) => {
                if !self.pr_up() {
                    self.select_pr_title();
                }
            }
            None if self.sub_row.is_some() => {
                if !self.sub_up() {
                    self.select_sub(None);
                }
            }
            None => {
                let index = match &self.tree {
                    Some(tree) => self.tree_state.sync(tree),
                    None => None,
                };
                if index.unwrap_or(0) == 0 {
                    self.select_last_header_row();
                } else {
                    self.with_tree(TreeState::up);
                    let id = self.tree_state.selected().cloned();
                    let last = id.and_then(|id| self.sub_rows_of(&id).pop());
                    self.select_sub(last);
                }
            }
        }
    }

    /// Selects the last row of the project section: its last terminal row,
    /// else its last session row or the start row.
    fn select_last_project_row(&mut self) {
        let last = self
            .terminals_of(&PROJECT_ID)
            .last()
            .map(|t| t.name.clone());
        match last {
            Some(name) => {
                self.project_row = Some(ProjectRow::Terminal);
                self.select_sub(Some(SubRow::Terminal(name)));
            }
            None => {
                self.project_row = Some(ProjectRow::Session);
                let last = self.sessions_of(&PROJECT_ID).len().saturating_sub(1);
                self.choose_project(last);
            }
        }
    }

    /// Selects the last row above the beads: the last row of the pull
    /// request section, else the Deployments row, else the Queue row.
    fn select_last_header_row(&mut self) {
        if !self.pr_section_shown() {
            self.select_above_prs();
            return;
        }
        let last = self.section_prs().last().map(|pr| pr.number());
        match last {
            Some(number) => {
                self.project_row = Some(ProjectRow::Pr);
                self.select_sub(Some(SubRow::Pr(number)));
            }
            None => self.select_pr_title(),
        }
    }

    /// Selects the row below. The first session row, or the start row,
    /// is below the title row, the terminal rows of the project section
    /// follow, then Activity, the Queue row, the Deployments row, the pull
    /// request section and the first bead. The terminal rows and the pull
    /// request rows of a bead are below the bead.
    fn select_down(&mut self) {
        match self.project_row {
            Some(ProjectRow::Title) => {
                self.project_row = Some(ProjectRow::Session);
                self.choose_project(0);
            }
            Some(ProjectRow::Session) => {
                let next = self.project_index().map_or(usize::MAX, |i| i + 1);
                let terminal = self
                    .terminals_of(&PROJECT_ID)
                    .first()
                    .map(|t| t.name.clone());
                if next < self.sessions_of(&PROJECT_ID).len() {
                    self.choose_project(next);
                } else if let Some(name) = terminal {
                    self.project_row = Some(ProjectRow::Terminal);
                    self.select_sub(Some(SubRow::Terminal(name)));
                } else {
                    self.select_activity();
                }
            }
            Some(ProjectRow::Terminal) => {
                if !self.sub_down() {
                    self.select_activity();
                }
            }
            Some(ProjectRow::Activity) => self.select_queue(),
            Some(ProjectRow::Queue) if self.deployments_shown() => self.select_deployments(),
            Some(ProjectRow::Queue | ProjectRow::Deployments) => self.select_after_project(),
            Some(ProjectRow::PrTitle | ProjectRow::Pr) => {
                if !self.pr_down() {
                    self.first_bead();
                }
            }
            None => {
                if self.sub_down() {
                    return;
                }
                let index = match &self.tree {
                    Some(tree) => self.tree_state.sync(tree),
                    None => None,
                };
                if index.is_some_and(|i| i + 1 < self.rows().len()) {
                    self.select_sub(None);
                    self.with_tree(TreeState::down);
                }
            }
        }
    }

    fn select_activity(&mut self) {
        self.project_row = Some(ProjectRow::Activity);
        self.select_sub(None);
    }

    /// Selects the Queue row.
    fn select_queue(&mut self) {
        self.project_row = Some(ProjectRow::Queue);
        self.select_sub(None);
    }

    /// Selects the Deployments row.
    fn select_deployments(&mut self) {
        self.project_row = Some(ProjectRow::Deployments);
        self.select_sub(None);
    }

    /// Selects the row above the pull request section: the Deployments row,
    /// else the Queue row.
    fn select_above_prs(&mut self) {
        if self.deployments_shown() {
            self.select_deployments();
        } else {
            self.select_queue();
        }
    }

    /// Selects the row below the project section: the title row of the pull
    /// request section, else the first bead.
    fn select_after_project(&mut self) {
        if self.pr_section_shown() {
            self.select_pr_title();
        } else {
            self.first_bead();
        }
    }

    /// Selects the first bead, when the tree has a row.
    fn first_bead(&mut self) {
        if !self.rows().is_empty() {
            self.project_row = None;
            self.sub_row = None;
            self.with_tree(TreeState::top);
        }
    }

    /// Moves the selection by `delta` rows, as `delta` presses of `↓`, or of
    /// `↑` for a negative value.
    fn select_by(&mut self, delta: isize) {
        self.stepped = true;
        for _ in 0..delta.unsigned_abs() {
            if delta < 0 {
                self.select_up();
            } else {
                self.select_down();
            }
        }
    }

    /// `j` `k`, `J` `K` and the arrows: move the selection by `delta` rows.
    /// In the right panel of a narrow screen, they scroll the panel.
    fn move_rows(&mut self, delta: isize, cmds: &mut Vec<Cmd>) {
        if self.one_panel() && self.panel == Panel::Right {
            self.scroll(delta, cmds);
        } else {
            self.select_by(delta);
        }
    }

    /// True when `Alt-<n>` selects a row.
    fn has_number(&self, n: usize) -> bool {
        n == 0 || self.number_targets().len() >= n
    }

    /// `Alt-0` selects the title row. `Alt-1` to `Alt-9` select a root of
    /// [`Self::number_targets`].
    fn go_to_number(&mut self, n: usize) {
        if n == 0 {
            self.select_top();
        } else if let Some(id) = self.number_targets().get(n - 1) {
            self.select_row(&id.clone());
        }
    }

    /// Selects the title row of the project section.
    fn select_top(&mut self) {
        self.project_row = Some(ProjectRow::Title);
        self.sub_row = None;
    }

    /// Makes a project session the current one, by its position in the
    /// session rows of the section ([`Self::project_sessions`]).
    fn choose_project(&mut self, index: usize) {
        let name = self
            .sessions_in_row_order(&PROJECT_ID)
            .get(index)
            .map(|s| s.session.name.clone());
        if let Some(name) = name {
            self.chosen.insert(PROJECT_ID.clone(), name);
            self.agent_scroll = 0;
        }
        self.sub_row = None;
    }

    /// Selects the last bead.
    fn select_bottom(&mut self) {
        if !self.rows().is_empty() {
            self.project_row = None;
            self.sub_row = None;
            self.with_tree(TreeState::bottom);
        }
    }

    /// Activity, Queue and Deployments show beads that the tree can hide.
    fn show_bead(&mut self, id: &BeadId) -> bool {
        let Some(bead) = self.tree.as_ref().and_then(|tree| tree.bead(id)) else {
            self.flash(Level::Info, format!("The tree has no bead {id}."));
            return false;
        };
        if bead.status == BeadStatus::Closed && !self.filter.show_closed {
            self.filter.show_closed = true;
            self.apply_filter();
        }
        let shown = self.tree.as_ref().is_some_and(|tree| tree.is_visible(id));
        if !shown {
            self.flash(Level::Info, format!("The filter of the tree hides {id}."));
        }
        shown
    }

    /// Selects a row: the session row of the project section, or a bead
    /// with its ancestors expanded.
    fn select_row(&mut self, id: &BeadId) {
        self.sub_row = None;
        if *id == PROJECT_ID {
            self.project_row = Some(ProjectRow::Session);
            return;
        }
        self.project_row = None;
        if let Some(tree) = &self.tree {
            self.tree_state.reveal(tree, id);
        }
    }

    fn current_row(&self) -> Option<TreeRow<AgentMark>> {
        let id = self.selected_id()?;
        self.rows().into_iter().find(|r| &r.id == id)
    }

    /// The number of lines that one page scroll moves.
    fn page(&self) -> isize {
        let (_, h) = self.areas().right_size();
        isize::try_from(h.saturating_sub(2).max(1)).unwrap_or(1)
    }

    /// Scrolls the right panel by `delta` lines. A negative value scrolls
    /// up. A pane in the alternate screen gets one wheel event for each
    /// [`WHEEL_LINES`] lines when its program reads the mouse, else one
    /// `PgUp` or `PgDn`.
    fn scroll(&mut self, delta: isize, cmds: &mut Vec<Cmd>) {
        if self.activity.focus {
            self.move_activity(delta);
            return;
        }
        if self.queue.focus {
            self.move_queue(delta);
            return;
        }
        if self.deployments.focus {
            self.move_deployment(delta);
            return;
        }
        if self.diff_view.is_some() {
            self.scroll_diff(delta);
            return;
        }
        if let Some(name) = self.alternate_shown() {
            let up = delta < 0;
            if self.reads_mouse(&name) {
                let events = (delta.unsigned_abs() / WHEEL_LINES.unsigned_abs()).max(1);
                self.wheel_pane(name, up, (0, 0), events, cmds);
            } else {
                self.scroll_pane(name, up, cmds);
            }
            return;
        }
        match self.right_view() {
            PanelView::Details => {
                let max = self.detail_max_scroll();
                let next = self.detail_scroll.saturating_add_signed(delta);
                self.detail_scroll = next.min(max);
            }
            PanelView::Agent => {
                let lines = u32::try_from(delta.unsigned_abs()).unwrap_or(MAX_SCROLLBACK);
                self.agent_scroll = if delta < 0 {
                    self.agent_scroll.saturating_add(lines).min(MAX_SCROLLBACK)
                } else {
                    self.agent_scroll.saturating_sub(lines)
                };
            }
        }
    }

    /// `Ctrl-u` `Ctrl-d`: scrolls the right panel a half page. A pane in the
    /// alternate screen gets one `PgUp` or `PgDn`, because one key scrolls a
    /// half screen in Claude Code.
    fn scroll_half_page(&mut self, up: bool, cmds: &mut Vec<Cmd>) {
        match self.alternate_shown() {
            Some(name) => self.scroll_pane(name, up, cmds),
            None => {
                let half = self.page() / 2;
                self.scroll(if up { -half } else { half }, cmds);
            }
        }
    }

    /// The session or terminal of the Agent view when its pane uses the
    /// alternate screen.
    fn alternate_shown(&self) -> Option<String> {
        if self.right_view() != PanelView::Agent || self.diff_view.is_some() {
            return None;
        }
        self.alternate_session().map(str::to_owned)
    }

    /// True when the program in the pane `name` reads the mouse in the SGR
    /// encoding.
    fn reads_mouse(&self, name: &str) -> bool {
        self.frames.get(name).is_some_and(|f| f.mouse)
    }

    /// The selected session or terminal when it is live and its pane uses
    /// the alternate screen.
    fn alternate_session(&self) -> Option<&str> {
        let name = self.live_pane()?;
        self.frames
            .get(name)
            .is_some_and(|f| f.alternate)
            .then_some(name)
    }

    /// Scrolls the pane of a session in the alternate screen. The program
    /// in the pane keeps the scroll position, so the key goes to the
    /// program: one `PgUp` or `PgDn` for each scroll. In Claude Code, one key
    /// scrolls a half screen.
    fn scroll_pane(&mut self, name: String, up: bool, cmds: &mut Vec<Cmd>) {
        if !self.right_visible() {
            return;
        }
        let key = if up { "PPage" } else { "NPage" };
        self.pane_scrolled.insert(name.clone());
        self.send_input(name, AgentInput::Key(key.to_owned()), cmds);
    }

    /// Sends `events` wheel events at the pane cell `cell` to a pane in the
    /// alternate screen whose program reads the mouse. Claude Code scrolls
    /// a few lines for each event, as with the wheel in its own terminal.
    fn wheel_pane(
        &mut self,
        name: String,
        up: bool,
        (column, row): (u16, u16),
        events: usize,
        cmds: &mut Vec<Cmd>,
    ) {
        if !self.right_visible() {
            return;
        }
        self.pane_scrolled.insert(name.clone());
        for _ in 0..events {
            self.send_input(name.clone(), input::wheel(up, column, row), cmds);
        }
    }

    /// The pane cell of the Agent view at a screen position, from 0. A
    /// position out of the pane area goes to the nearest cell of the area.
    fn pane_cell(&self, column: u16, row: u16) -> (u16, u16) {
        let Some(area) = self.areas().right.map(pane_area) else {
            return (0, 0);
        };
        let top = self
            .shown_pane()
            .map_or(0, |(_, frame)| frame.top(self.agent_scroll, area.height));
        let x = column
            .saturating_sub(area.x)
            .min(area.width.saturating_sub(1));
        let y = row
            .saturating_sub(area.y)
            .min(area.height.saturating_sub(1));
        let y = u16::try_from(top + i64::from(y)).unwrap_or(0);
        (x, y)
    }

    /// The selected session when a scroll key of bdm scrolled its pane and
    /// the Agent view shows it.
    fn scrolled_session(&self) -> Option<String> {
        if !self.right_visible() || self.right_view() != PanelView::Agent {
            return None;
        }
        let name = self.live_pane()?;
        self.pane_scrolled.contains(name).then(|| name.to_owned())
    }

    /// Sends the pane of a session that bdm scrolled back to the live end:
    /// `Ctrl+End` in Claude Code.
    fn pane_to_live_end(&mut self, name: String, cmds: &mut Vec<Cmd>) {
        if self.pane_scrolled.remove(&name) {
            self.send_input(name, AgentInput::Key(LIVE_END_KEY.to_owned()), cmds);
        }
    }

    fn detail_max_scroll(&self) -> usize {
        let (w, h) = self.areas().right_size();
        let lines = details::selected_lines(self, w).len();
        lines.saturating_sub(usize::from(h))
    }

    /// A press or a release of a modifier key alone. Returns false when the
    /// number hints do not change.
    fn on_modifier(&mut self, key: KeyEvent) -> bool {
        let shown = self.number_hints_shown();
        let held = key.kind != KeyEventKind::Release;
        match key.code {
            KeyCode::Modifier(ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt) => {
                self.alt_held = held;
            }
            KeyCode::Modifier(
                ModifierKeyCode::IsoLevel3Shift | ModifierKeyCode::IsoLevel5Shift,
            ) => {
                self.alt_gr_held = held;
            }
            _ => {}
        }
        shown != self.number_hints_shown()
    }

    /// Ends a held `Alt` when an event without `Alt` comes: the terminal
    /// lost the release, or another window took it. Returns true when the
    /// number hints go away.
    fn end_lost_alt(&mut self, modifiers: KeyModifiers) -> bool {
        let shown = self.number_hints_shown();
        self.alt_held &= modifiers.contains(KeyModifiers::ALT);
        shown != self.number_hints_shown()
    }

    /// The terminal window lost the focus: it does not report the release
    /// of a held modifier key.
    fn on_focus_lost(&mut self) -> bool {
        let shown = self.number_hints_shown();
        self.alt_held = false;
        self.alt_gr_held = false;
        shown != self.number_hints_shown()
    }

    /// A key event. Returns false when the event has no effect.
    fn on_key(&mut self, key: KeyEvent, cmds: &mut Vec<Cmd>) -> bool {
        let hints = self.end_lost_alt(key.modifiers);
        if key.kind == KeyEventKind::Release {
            return hints;
        }
        let Some(key) = self.composed_key(key) else {
            return hints;
        };
        // The exit key wins, also when it is an `Alt` digit.
        let panel_focus = self.activity.focus || self.queue.focus || self.deployments.focus;
        let exits = (self.focus.is_some() || panel_focus)
            && self.overlay.is_none()
            && self.exit_key.matches(&key);
        if let Some(n) = number_key(&key).filter(|_| self.overlay.is_none() && !exits)
            && self.has_number(n)
        {
            self.focus = None;
            self.go_to_number(n);
            self.used(Feature::TreeNumberKeys);
            return true;
        }
        if self.full_screen_key.matches(&key) && self.overlay.is_none() && !exits {
            self.toggle_full_screen();
            return true;
        }
        // During the live focus without another entry in the history, the
        // agent gets the key, as it gets an `Alt` digit without a bead.
        if recent::is_last_pane_key(&key)
            && self.overlay.is_none()
            && !exits
            && (self.focus.is_none() || self.last_pane().is_some())
        {
            self.go_to_last_pane(cmds);
            return true;
        }
        self.on_press(key, cmds);
        true
    }

    /// Corrects a key of the full kitty keyboard mode (9.11). That mode
    /// reports the base key without the composed text. Caps Lock gives an
    /// upper case letter, as the legacy encoding does. While AltGr is held,
    /// the composed character is not known, so bdm ignores a character key.
    fn composed_key(&self, mut key: KeyEvent) -> Option<KeyEvent> {
        let KeyCode::Char(c) = key.code else {
            return Some(key);
        };
        if self.alt_gr_held && self.focus.is_none() {
            return None;
        }
        if key.state.contains(KeyEventState::CAPS_LOCK) && c.is_lowercase() {
            let mut upper = c.to_uppercase();
            if let (Some(u), None) = (upper.next(), upper.next()) {
                key.code = KeyCode::Char(u);
            }
        }
        Some(key)
    }

    fn on_press(&mut self, key: KeyEvent, cmds: &mut Vec<Cmd>) {
        if let Some(focus) = &self.focus {
            if self.exit_key.matches(&key) {
                self.focus = None;
            } else if let Some(input) = input::agent_input(&key) {
                let name = focus.name.clone();
                self.send_input(name, input, cmds);
            }
            return;
        }
        if self.overlay.is_none() && self.exit_key.matches(&key) {
            if self.activity.focus {
                self.end_activity_focus();
                return;
            }
            if self.queue.focus {
                self.end_queue_focus();
                return;
            }
            if self.deployments.focus {
                self.end_deployments_focus();
                return;
            }
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit(cmds);
            return;
        }
        match self.overlay.take() {
            Some(overlay) => self.overlay = self.on_overlay_key(overlay, key, cmds),
            None if ctrl => match key.code {
                KeyCode::Char('u') => self.scroll_half_page(true, cmds),
                KeyCode::Char('d') => self.scroll_half_page(false, cmds),
                _ => {}
            },
            None => self.on_normal_key(key, cmds),
        }
    }

    /// A mouse event. Returns false when the event has no effect. The help
    /// takes the wheel at each position. Other dialogs take no mouse
    /// events. The live focus takes the wheel over the right panel and the
    /// text selection, and a click in the tree panel ends the focus.
    fn on_mouse(&mut self, mouse: MouseEvent, cmds: &mut Vec<Cmd>) -> bool {
        let up = match mouse.kind {
            MouseEventKind::ScrollUp => Some(true),
            MouseEventKind::ScrollDown => Some(false),
            MouseEventKind::Down(MouseButton::Left) => None,
            MouseEventKind::Drag(MouseButton::Left) => return self.drag(mouse.column, mouse.row),
            MouseEventKind::Up(MouseButton::Left) => return self.release(cmds),
            MouseEventKind::Moved => return self.lost_release(),
            _ => return false,
        };
        if !layout::fits(self.screen) {
            return false;
        }
        if matches!(self.overlay, Some(Overlay::Help { .. })) {
            let Some(up) = up else { return false };
            let max = help::max_scroll(self);
            if let Some(Overlay::Help { scroll, .. }) = &mut self.overlay {
                let next =
                    scroll.saturating_add_signed(if up { -WHEEL_LINES } else { WHEEL_LINES });
                *scroll = next.min(max);
            }
            return true;
        }
        if self.overlay.is_some() {
            return false;
        }
        let target = hit::target(self, mouse.column, mouse.row);
        let panel = target.panel();
        // A selection that did not get its release goes away.
        let cleared = up.is_none() && self.selection.take().is_some_and(|s| s.is_active());
        let changed = match (up, panel) {
            // The wheel does nothing on Activity, Queue and Deployments
            // without their focus.
            (Some(_), Some(Panel::Right))
                if (self.activity_selected() && !self.activity.focus)
                    || (self.queue_selected() && !self.queue.focus)
                    || (self.deployments_selected() && !self.deployments.focus) =>
            {
                false
            }
            (Some(up), Some(Panel::Right)) => {
                self.wheel_right(up, mouse.column, mouse.row, cmds);
                true
            }
            (None, Some(Panel::Tree)) if self.focus.is_some() => {
                self.focus = None;
                self.click(target, cmds);
                true
            }
            (None, Some(Panel::Right)) if self.activity_selected() => {
                self.open_activity(Some(mouse.row));
                true
            }
            (None, Some(Panel::Right)) if self.queue_selected() => {
                self.open_queue_panel(Some(mouse.row));
                true
            }
            (None, Some(Panel::Right)) if self.deployments_selected() => {
                self.open_deployments(Some((mouse.column, mouse.row)));
                true
            }
            _ if self.focus.is_some() => cleared,
            (Some(up), Some(Panel::Tree)) => {
                self.select_by(if up { -1 } else { 1 });
                true
            }
            (Some(_), None) => false,
            (None, _) => self.click(target, cmds) || cleared,
        };
        // A press starts a selection on the screen after the click: a
        // click that gives the live focus shows the live end of the pane.
        if up.is_none() {
            self.selection = panel.and_then(|panel| {
                let (area, source) = self.selection_source(panel, mouse.row)?;
                let top = self.content_top(&source, area)?;
                Selection::start(area, source, mouse.column, mouse.row, top)
            });
        }
        changed
    }

    /// A drag with the left button: it moves the separator after a press on
    /// the separator, or else the end of the selection. A dialog that opened
    /// during the drag ends the selection.
    fn drag(&mut self, column: u16, row: u16) -> bool {
        if self.separator_drag {
            return self.drag_separator(column);
        }
        if self.overlay.is_some() {
            return self.selection.take().is_some_and(|s| s.is_active());
        }
        let top = self.selection.as_ref().and_then(|s| self.selection_top(s));
        match (top, self.selection.as_mut()) {
            (Some(top), Some(selection)) => selection.drag(column, row, top),
            _ => false,
        }
    }

    /// The release of the left button: it ends a drag of the separator, or
    /// copies the selected text and ends the selection.
    fn release(&mut self, cmds: &mut Vec<Cmd>) -> bool {
        if self.end_separator_drag(cmds) {
            return true;
        }
        let Some(selection) = self.selection.take().filter(Selection::is_active) else {
            return false;
        };
        if self.overlay.is_none()
            && let Some(text) = self.selected_text(&selection)
            && !text.trim().is_empty()
        {
            let label = lines_label(&text);
            let feature = Feature::ScreenCopyText;
            cmds.push(Cmd::Copy {
                text,
                label,
                feature,
            });
        }
        true
    }

    /// A move without a button during a selection: the terminal lost the
    /// release, for example outside its window. The selection ends without
    /// a copy, so the edge scroll stops.
    fn lost_release(&mut self) -> bool {
        self.selection.take().is_some_and(|s| s.is_active())
    }

    /// The content area and the text source of a selection that starts
    /// with a press on `row` in `panel`. In the Agent view, the pane has
    /// the rows below the status line.
    fn selection_source(&self, panel: Panel, row: u16) -> Option<(Rect, Source)> {
        let areas = self.areas();
        let area = match panel {
            Panel::Tree => return Some((areas.tree?, Source::Screen)),
            Panel::Right => areas.right?,
        };
        if self.details_shown() {
            return Some((area, Source::Details));
        }
        match self.shown_pane() {
            Some((name, _)) if row > area.y => {
                Some((pane_area(area), Source::Pane(name.to_owned())))
            }
            _ => Some((area, Source::Screen)),
        }
    }

    /// The content line of the first row of `area` for `source`. `None`
    /// when the screen no longer shows `source` in `area`.
    fn content_top(&self, source: &Source, area: Rect) -> Option<i64> {
        let areas = self.areas();
        match source {
            Source::Screen => (areas.tree == Some(area) || areas.right == Some(area)).then_some(0),
            Source::Details => (areas.right == Some(area) && self.details_shown())
                .then(|| i64::try_from(self.detail_scroll).unwrap_or(i64::MAX)),
            Source::Pane(name) => {
                let (shown, frame) = self.shown_pane()?;
                (shown == name && areas.right.map(pane_area) == Some(area))
                    .then(|| frame.top(self.agent_scroll, area.height))
            }
        }
    }

    /// The content line of the first row of the area of `selection`.
    /// `None` when the screen no longer shows the text of the selection.
    pub fn selection_top(&self, selection: &Selection) -> Option<i64> {
        self.content_top(selection.source(), selection.area())
    }

    /// True when the right panel shows the Details view of a row.
    fn details_shown(&self) -> bool {
        self.right_view() == PanelView::Details
            && self.diff_view.is_none()
            && (self.selected_id().is_some() || self.pr_section_selected())
    }

    /// The pane that the Agent view shows: the name of the session or of
    /// the terminal, and its last frame. `None` when the view shows a
    /// text in place of a frame.
    fn shown_pane(&self) -> Option<(&str, &PaneView)> {
        if self.right_view() != PanelView::Agent || self.diff_view.is_some() {
            return None;
        }
        let (name, live) = match self.selected_terminal() {
            Some(terminal) => (terminal.name.as_str(), true),
            None => {
                let view = self.selected_session()?;
                (view.session.name.as_str(), view.is_live())
            }
        };
        let frame = self.frames.get(name)?;
        // An exited agent keeps its last frame.
        (!live || !self.pane_errors.contains_key(name)).then_some((name, frame))
    }

    /// The selected text. In the Details view and in a pane, the text
    /// comes from the lines of the content, so it has also the lines that
    /// scrolled out of the panel. Other texts come from the screen that the
    /// view draws. Thus the copy has the text that the user sees.
    fn selected_text(&self, selection: &Selection) -> Option<String> {
        self.selection_top(selection)?;
        let area = selection.area();
        let draw = |line: Option<&Line<'_>>, row: &mut Buffer| {
            if let Some(line) = line {
                row.set_line(area.x, 0, line, area.width);
                hidden::filter_cells(row);
            }
        };
        let text = match selection.source() {
            Source::Screen => {
                let mut screen = Buffer::empty(self.screen);
                view::draw(self, self.screen, &mut screen);
                selection.text(|line, row| select::screen_row(&screen, area, line, row))
            }
            Source::Details => {
                let lines = details::selected_lines(self, area.width);
                selection.text(|line, row| {
                    draw(usize::try_from(line).ok().and_then(|i| lines.get(i)), row);
                })
            }
            Source::Pane(_) => {
                let (_, frame) = self.shown_pane()?;
                selection.text(|line, row| draw(frame.line(line), row))
            }
        };
        Some(text)
    }

    /// True while a selection drag is past the top or the bottom edge of
    /// the Details view or of a pane. The main loop then sends
    /// [`Msg::EdgeScroll`] at a short interval.
    pub fn edge_scroll_due(&self) -> bool {
        self.overlay.is_none()
            && self
                .selection
                .as_ref()
                .is_some_and(|s| s.edge().is_some() && *s.source() != Source::Screen)
    }

    /// One tick of the scroll timer: the panel of a selection drag past an
    /// edge scrolls, and the end of the selection goes to the drag
    /// position again. The step grows by one line after each
    /// [`EDGE_TICKS_PER_LINE`] ticks, to at most a half page. Returns false
    /// when nothing changed.
    fn edge_scroll(&mut self) -> bool {
        if !self.edge_scroll_due() {
            return false;
        }
        let half_page = u32::try_from(self.page() / 2).unwrap_or(1).max(1);
        let Some(selection) = self.selection.as_mut() else {
            return false;
        };
        let Some(edge) = selection.edge() else {
            return false;
        };
        let lines = (1 + selection.tick() / EDGE_TICKS_PER_LINE).min(half_page);
        let scrolled = match selection.source().clone() {
            Source::Screen => false,
            Source::Details => {
                let before = self.detail_scroll;
                let lines = usize::try_from(lines).unwrap_or(1);
                self.detail_scroll = match edge {
                    Edge::Top => before.saturating_sub(lines),
                    Edge::Bottom => before.saturating_add(lines).min(self.detail_max_scroll()),
                };
                self.detail_scroll != before
            }
            Source::Pane(name) => self.edge_scroll_pane(&name, edge, lines),
        };
        let top = self.selection.as_ref().and_then(|s| self.selection_top(s));
        let moved = match (top, self.selection.as_mut()) {
            (Some(top), Some(selection)) => selection.follow(top),
            _ => false,
        };
        scrolled || moved
    }

    /// Scrolls the history of the pane `name` by `lines` for a selection
    /// drag past `edge`. The next step waits for the frame of the last
    /// step, so the selection reads the lines that the panel shows. A pane
    /// in the alternate screen has no history and does not scroll.
    fn edge_scroll_pane(&mut self, name: &str, edge: Edge, lines: u32) -> bool {
        let Some(frame) = self.frames.get(name) else {
            return false;
        };
        let current = self
            .stream
            .as_ref()
            .is_some_and(|t| t.name == name && t.scrollback == frame.scrollback);
        if frame.alternate || !current {
            return false;
        }
        let before = self.agent_scroll;
        self.agent_scroll = match edge {
            Edge::Top => {
                let max = frame
                    .history
                    .map_or(MAX_SCROLLBACK, |h| h.min(MAX_SCROLLBACK));
                before.saturating_add(lines).min(max.max(before))
            }
            Edge::Bottom => before.saturating_sub(lines),
        };
        self.agent_scroll != before
    }

    /// The history lines that the pane stream captures for the pane
    /// `name`: the scroll offset, or more while a selection in the pane
    /// starts above it. Thus the frame has all selected lines.
    fn stream_scrollback(&self, name: &str) -> u32 {
        let held = match &self.selection {
            Some(selection) if matches!(selection.source(), Source::Pane(n) if n == name) => {
                u32::try_from(selection.first_line().saturating_neg()).unwrap_or(0)
            }
            _ => 0,
        };
        self.agent_scroll.max(held.min(MAX_SCROLLBACK))
    }

    /// A wheel event at `column`, `row` over the right panel: it scrolls
    /// [`WHEEL_LINES`] lines. A pane in the alternate screen whose program
    /// reads the mouse gets the wheel event at the pane cell below the
    /// mouse. Another pane in the alternate screen gets one `PgUp` or `PgDn`
    /// for each [`WHEEL_EVENTS_PER_KEY`] wheel events in one direction.
    fn wheel_right(&mut self, up: bool, column: u16, row: u16, cmds: &mut Vec<Cmd>) {
        let Some(name) = self.alternate_shown() else {
            self.scroll(if up { -WHEEL_LINES } else { WHEEL_LINES }, cmds);
            return;
        };
        if self.reads_mouse(&name) {
            let cell = self.pane_cell(column, row);
            self.wheel_pane(name, up, cell, 1, cmds);
            return;
        }
        let step = if up { -1 } else { 1 };
        self.pane_wheel = if self.pane_wheel.signum() == step {
            self.pane_wheel + step
        } else {
            step
        };
        if self.pane_wheel.abs() >= WHEEL_EVENTS_PER_KEY {
            self.pane_wheel = 0;
            self.scroll_pane(name, up, cmds);
        }
    }

    /// A left click. It selects a row of the tree panel, or changes the
    /// view with a tab of the right panel title. A click on the expand
    /// arrow of a bead also expands or collapses the bead. Another click in
    /// the right panel gives the live focus to its agent or terminal. A
    /// click on the separator starts a drag. A click never starts an agent.
    /// Returns false when the click has no effect.
    fn click(&mut self, target: Target, cmds: &mut Vec<Cmd>) -> bool {
        // A press also ends a drag without a release, for example after a
        // release outside the terminal window.
        let dragged = std::mem::replace(&mut self.separator_drag, target == Target::Separator);
        self.uses.drag_counted = false;
        match target {
            Target::ProjectTitle => self.select_top(),
            Target::ProjectSession(index) => {
                self.project_row = Some(ProjectRow::Session);
                self.choose_project(index);
            }
            Target::ProjectStart => {
                self.project_row = Some(ProjectRow::Session);
                self.sub_row = None;
            }
            Target::Activity => self.select_activity(),
            Target::Queue => self.select_queue(),
            Target::Deployments => self.select_deployments(),
            Target::Session { bead, name } => self.click_session(bead, name),
            Target::Terminal { bead, name } => self.click_terminal(bead, name),
            Target::PrTitle { arrow } => {
                self.select_pr_title();
                if arrow {
                    self.toggle_prs();
                }
            }
            Target::Pr { bead, number } => self.click_pr(bead, number),
            Target::Bead { id, arrow } => {
                self.project_row = None;
                self.sub_row = None;
                self.tree_state.select(id);
                if arrow {
                    self.with_tree(TreeState::toggle);
                }
            }
            Target::Tab(view) if view != self.right_view() => {
                self.change_view();
                if self.one_panel() {
                    self.narrow_toggled = true;
                }
            }
            Target::Separator => {}
            Target::Tab(_) | Target::Panel(Panel::Right) => {
                return self.click_right(cmds) || dragged;
            }
            Target::Panel(Panel::Tree) | Target::Outside => return dragged,
        }
        true
    }

    /// A click in the right panel. In the Agent view, it gives the live
    /// focus to the live agent or the terminal, as Enter does. On an exited
    /// agent, it shows the message of Enter. Returns false when the click
    /// has no effect.
    fn click_right(&mut self, cmds: &mut Vec<Cmd>) -> bool {
        if self.right_view() != PanelView::Agent {
            return false;
        }
        if self.focus_terminal(cmds) {
            self.used_focus();
            return true;
        }
        let Some(id) = self.selected_id().cloned() else {
            return false;
        };
        match self
            .selected_session()
            .map(|s| (s.session.name.clone(), s.is_live()))
        {
            Some((name, true)) => {
                self.focus_session(id, name, cmds);
                self.used_focus();
            }
            Some((_, false)) => self.no_live_agent(&id, true),
            None => return false,
        }
        true
    }

    /// A drag with the left button after a press on the separator: the
    /// separator moves to the mouse column, as near as the percent of
    /// `ui.tree_width` and the minimum widths of the panels let it. Returns
    /// false when the width does not change.
    fn drag_separator(&mut self, column: u16) -> bool {
        let active = self.overlay.is_none() && self.focus.is_none();
        if !self.separator_drag || !active || !layout::fits(self.screen) || self.one_panel() {
            return false;
        }
        let width = column.saturating_sub(self.screen.x);
        let percent = layout::tree_percent_at(self.screen.width, width, self.tree_percent);
        if percent == self.tree_percent {
            return false;
        }
        self.tree_percent = percent;
        self.ui_state_changed = Some(self.clock);
        if !std::mem::replace(&mut self.uses.drag_counted, true) {
            self.used(Feature::ScreenPanelWidth);
        }
        true
    }

    /// The release of the left button: it ends a drag of the separator and
    /// saves a changed TUI state at once. Returns false without a drag.
    fn end_separator_drag(&mut self, cmds: &mut Vec<Cmd>) -> bool {
        if !std::mem::take(&mut self.separator_drag) {
            return false;
        }
        self.save_ui_state(true, cmds);
        true
    }

    /// Sends an input to the focused agent. Input brings the Agent view
    /// back to the live end.
    fn send_input(&mut self, name: String, input: AgentInput, cmds: &mut Vec<Cmd>) {
        self.agent_scroll = 0;
        cmds.push(Cmd::SendInput { name, input });
    }

    /// Inserts pasted text into the open input. A line break becomes a
    /// space, because the input has one line. With the live focus, the text
    /// goes to the agent as one paste. Returns false when no input and no
    /// agent takes the text.
    fn on_paste(&mut self, pasted: String, cmds: &mut Vec<Cmd>) -> bool {
        if let Some(focus) = &self.focus {
            let name = focus.name.clone();
            self.send_input(name, AgentInput::Paste(pasted), cmds);
            return true;
        }
        let pasted = pasted.as_str();
        let insert = |input: &mut Input| {
            for c in pasted.chars() {
                let c = if c.is_control() { ' ' } else { c };
                input.handle(InputRequest::InsertChar(c));
            }
        };
        match &mut self.overlay {
            Some(Overlay::Filter(input)) => {
                insert(input);
                self.filter.query = input.value().to_owned();
                self.apply_filter();
            }
            Some(Overlay::CloseReason { input, .. }) => insert(input),
            Some(Overlay::Rename(dialog)) => insert(&mut dialog.input),
            Some(Overlay::Decisions(inbox)) => match &mut inbox.prompt {
                Some(prompt) => insert(&mut prompt.input),
                None => return false,
            },
            Some(Overlay::BeadForm(form)) => form.paste(pasted),
            Some(Overlay::StartForm(form)) if form.field == StartField::Branch => {
                form.insert_branch(pasted);
            }
            Some(Overlay::StartForm(form)) if form.field == StartField::Model => {
                insert(&mut form.filter);
                form.follow_filter();
            }
            Some(Overlay::StartForm(form))
                if matches!(form.view, StartView::Form) && form.types() =>
            {
                match form.plain_input() {
                    Some(input) => insert(input),
                    None => return false,
                }
            }
            Some(Overlay::Help { query, .. }) => {
                insert(query);
                self.follow_help_match();
            }
            Some(Overlay::History(browser)) => return browser.paste(pasted),
            Some(Overlay::Course(window)) => return window.paste(pasted),
            Some(Overlay::Runs(window)) => match window.input() {
                Some(input) => insert(input),
                None => return false,
            },
            _ => return false,
        }
        true
    }

    fn on_overlay_key(
        &mut self,
        overlay: Overlay,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match overlay {
            Overlay::Help { scroll, query } => self.on_help_key(scroll, query, key),
            Overlay::Error { .. } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '?') => None,
                _ => Some(overlay),
            },
            Overlay::ConfirmStart {
                bead,
                title,
                choice,
            } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.expect_profile(&choice);
                    let options = self.start_options(choice, true);
                    self.push_start(bead, title, options, cmds);
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmStart {
                    bead,
                    title,
                    choice,
                }),
            },
            Overlay::StartForm(form) => self.on_start_key(form, key, cmds),
            Overlay::History(browser) => self.on_history_key(browser, key, cmds),
            Overlay::Delegate(window) => self.on_delegate_key(window, key, cmds),
            Overlay::StatusMenu { beads, index } => {
                self.on_status_key(beads, index, key.code, cmds)
            }
            Overlay::TerminalMenu { dirs, index } => {
                self.on_terminal_menu_key(dirs, index, key.code, cmds)
            }
            Overlay::PrMenu {
                bead,
                name,
                branch,
                bases,
                index,
            } => {
                let menu = PrMenu {
                    bead,
                    name,
                    branch,
                    bases,
                };
                self.on_pr_menu_key(menu, index, key.code, cmds)
            }
            Overlay::ConfirmPr {
                bead,
                branch,
                base,
                uncommitted,
            } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.push_pull_request(bead, branch, base, cmds);
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmPr {
                    bead,
                    branch,
                    base,
                    uncommitted,
                }),
            },
            Overlay::BeadForm(form) => self.on_form_key(form, key, cmds),
            Overlay::CloseReason { beads, mut input } => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => {
                    // `bd` sets the reason `Closed` for an empty reason.
                    let reason = input.value().trim().to_owned();
                    self.bead_action(BeadAction::Close { beads, reason }, cmds);
                    None
                }
                _ => {
                    textarea::edit(&mut input, key);
                    Some(Overlay::CloseReason { beads, input })
                }
            },
            Overlay::Rename(dialog) => self.on_rename_key(dialog, key, cmds),
            Overlay::Folders(picker) => self.on_folders_key(picker, key),
            Overlay::Paths(window) => self.on_paths_key(window, key, cmds),
            Overlay::Decisions(inbox) => self.on_inbox_key(inbox, key, cmds),
            Overlay::Course(window) => self.on_course_key(window, key, cmds),
            Overlay::Runs(window) => self.on_runs_key(window, key, cmds),
            Overlay::QueueForm(form) => self
                .on_queue_form_key(*form, key.code, cmds)
                .map(|form| Overlay::QueueForm(Box::new(form))),
            Overlay::QueueRemove(target) => self.on_queue_remove_key(target, key.code, cmds),
            Overlay::Capacity(window) => self.on_capacity_key(window, key),
            Overlay::Filter(mut input) => match key.code {
                KeyCode::Esc => {
                    self.filter.query.clear();
                    self.apply_filter();
                    None
                }
                KeyCode::Enter => {
                    self.used_filter();
                    None
                }
                KeyCode::Up | KeyCode::Down => {
                    let rows = if key.modifiers.contains(KeyModifiers::SHIFT) {
                        JUMP_ROWS
                    } else {
                        1
                    };
                    self.select_by(if key.code == KeyCode::Up { -rows } else { rows });
                    Some(Overlay::Filter(input))
                }
                _ => {
                    if textarea::edit(&mut input, key).is_some() {
                        self.filter.query = input.value().to_owned();
                        self.apply_filter();
                    }
                    Some(Overlay::Filter(input))
                }
            },
            Overlay::ConfirmStop { bead, name } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    let text = format!("Stopping the agent on {}…", label(&bead));
                    self.flash(Level::Info, text);
                    cmds.push(Cmd::StopAgent(name));
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmStop { bead, name }),
            },
            Overlay::ConfirmUnlock { name, live } => self.on_unlock_key(name, live, key.code, cmds),
            Overlay::ConfirmRootPull(offer) => self.on_root_pull_key(offer, key.code, cmds),
            Overlay::ConfirmStopTerminal { name, label } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.flash(Level::Info, format!("Stopping the terminal {name}…"));
                    cmds.push(Cmd::StopTerminal(name));
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmStopTerminal { name, label }),
            },
            Overlay::ConfirmRemove {
                name,
                worktree,
                state,
                terminals,
            } => match key.code {
                KeyCode::Char('y' | 'Y' | 'b' | 'B') | KeyCode::Enter => {
                    let delete_branch = matches!(key.code, KeyCode::Char('b' | 'B'));
                    self.flash(Level::Info, format!("Removing the worktree of {name}…"));
                    cmds.push(Cmd::RemoveWorktree {
                        name,
                        delete_branch,
                    });
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmRemove {
                    name,
                    worktree,
                    state,
                    terminals,
                }),
            },
            Overlay::ConfirmForget { bead, name } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    let text = format!("Removing the agent on {}…", label(&bead));
                    self.flash(Level::Info, text);
                    cmds.push(Cmd::ForgetSession(name));
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmForget { bead, name }),
            },
            Overlay::ConfirmQuit => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.quit(cmds);
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmQuit),
            },
        }
    }

    fn on_normal_key(&mut self, key: KeyEvent, cmds: &mut Vec<Cmd>) {
        if self.diff_view.is_some() && self.on_diff_key(key) {
            return;
        }
        if self.activity_selected() && self.on_activity_key(key.code) {
            return;
        }
        if self.queue_selected() && self.on_queue_key(key, cmds) {
            return;
        }
        if self.deployments_selected() && self.on_deployments_key(key, cmds) {
            return;
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char('q') => self.overlay = Some(Overlay::ConfirmQuit),
            KeyCode::Esc => self.escape(cmds),
            KeyCode::Char('J') => self.move_rows(JUMP_ROWS, cmds),
            KeyCode::Char('K') => self.move_rows(-JUMP_ROWS, cmds),
            KeyCode::Down if shift => self.move_rows(JUMP_ROWS, cmds),
            KeyCode::Up if shift => self.move_rows(-JUMP_ROWS, cmds),
            KeyCode::Char('j') | KeyCode::Down => self.move_rows(1, cmds),
            KeyCode::Char('k') | KeyCode::Up => self.move_rows(-1, cmds),
            KeyCode::Char('H') => self.collapse_all(),
            KeyCode::Char('L') => self.expand_all(),
            KeyCode::Left if shift => self.collapse_all(),
            KeyCode::Right if shift => self.expand_all(),
            KeyCode::Char('h') | KeyCode::Left if self.pr_section_selected() => self.collapse_prs(),
            KeyCode::Char('l') | KeyCode::Right if self.pr_section_selected() => self.expand_prs(),
            KeyCode::Char(' ') if self.pr_section_selected() => self.toggle_prs(),
            KeyCode::Char('h') | KeyCode::Left => self.with_tree(TreeState::collapse_or_parent),
            KeyCode::Char('l') | KeyCode::Right => self.with_tree(TreeState::expand),
            KeyCode::Char(' ') => self.toggle_picked(),
            KeyCode::Char('g') | KeyCode::Home => self.select_top(),
            KeyCode::Char('G') | KeyCode::End => self.select_bottom(),
            KeyCode::PageUp => self.scroll(-WHEEL_LINES, cmds),
            KeyCode::PageDown => self.scroll(WHEEL_LINES, cmds),
            KeyCode::Char('/') => {
                self.uses.old_query.clone_from(&self.filter.query);
                let input = Input::new(self.filter.query.clone());
                self.overlay = Some(Overlay::Filter(input));
            }
            KeyCode::Char('a') => {
                self.filter.show_closed = !self.filter.show_closed;
                self.apply_filter();
                let state = if self.filter.show_closed {
                    "shown"
                } else {
                    "hidden"
                };
                self.flash(Level::Info, format!("Closed beads are {state}."));
                self.used(Feature::TreeClosed);
            }
            KeyCode::Char('A') => {
                self.filter.agents_only = !self.filter.agents_only;
                self.apply_filter();
                let text = if self.filter.agents_only {
                    "Only beads with an agent are shown."
                } else {
                    "All beads are shown."
                };
                self.flash(Level::Info, text);
                self.used(Feature::TreeWithAgent);
            }
            KeyCode::Char('s') => self.next_sort(),
            KeyCode::Char('M') => self.change_pr_scope(),
            KeyCode::Char('n') => self.jump_waiting(true),
            KeyCode::Char('N') => self.jump_waiting(false),
            KeyCode::Char('<') => self.change_tree_width(false),
            KeyCode::Char('>') => self.change_tree_width(true),
            KeyCode::Tab | KeyCode::BackTab => self.tab(),
            // A review always runs in its own worktree, and a project
            // session always runs in the project root, so there `w` starts
            // one with the default values.
            KeyCode::Char('w') if self.selected_pr().is_some() => self.start_review(cmds),
            KeyCode::Char('w') if self.project_selected() => self.start_project(cmds),
            KeyCode::Enter
                if self.project_row == Some(ProjectRow::Session)
                    && self.selected_session().is_none() =>
            {
                self.open_start_form(cmds);
            }
            KeyCode::Char('w') => self.start_in_root(cmds),
            KeyCode::Char('P') => self.start_project(cmds),
            KeyCode::Char('t') => self.open_start(cmds),
            KeyCode::Char('O') => self.open_delegate(cmds),
            KeyCode::Char('V') => self.open_course(cmds),
            KeyCode::Char('W') => self.open_runs(None),
            KeyCode::Char('T') => self.load_terminal_dirs(cmds),
            KeyCode::Char('B') => self.open_history(cmds),
            KeyCode::Char('S') => self.start_next_ready(cmds),
            KeyCode::Char('[') => self.cycle_session(false),
            KeyCode::Char(']') => self.cycle_session(true),
            KeyCode::Char('c') => self.claim(cmds),
            KeyCode::Char('m') => self.open_status_menu(),
            KeyCode::Char('C') => self.open_close_reason(),
            KeyCode::Char('o') => self.reopen(cmds),
            KeyCode::Char('+') => self.open_new_bead(),
            KeyCode::Char('e') => self.open_edit_bead(),
            KeyCode::Char('E') => self.open_rename(),
            KeyCode::Char('p') => self.open_paths(),
            KeyCode::Char('i') => self.open_inbox(),
            KeyCode::Char('Q') => self.open_queue(),
            KeyCode::Char('%') => self.open_capacity(),
            KeyCode::Char('y') => self.copy_id(cmds),
            KeyCode::Char('Y') => self.copy_dir(cmds),
            KeyCode::Enter => self.enter(cmds),
            KeyCode::Char('f') => self.attach(cmds),
            KeyCode::Char('x') => self.confirm_stop(),
            KeyCode::Char('D') => self.confirm_remove(),
            KeyCode::Char('u') => self.load_pr_bases(cmds),
            KeyCode::Char('d') => self.toggle_diff(),
            KeyCode::Char('r') => self.resume(cmds),
            KeyCode::Char('U') => self.confirm_unlock(),
            KeyCode::Char('F') => self.open_root_pull(),
            KeyCode::Char('R') => {
                for entry in self.details.values_mut() {
                    entry.key = None;
                }
                self.flash(Level::Info, "Reloading the beads…");
                self.expect_reload();
                cmds.push(Cmd::ReloadBeads);
                self.reload_prs();
                self.deployments.reload();
                self.queue.reload_room();
                self.reload_diffs();
            }
            KeyCode::Char('?') => {
                self.overlay = Some(Overlay::Help {
                    scroll: 0,
                    query: Input::default(),
                });
                self.used(Feature::ScreenHelp);
            }
            _ => {}
        }
    }

    fn escape(&mut self, cmds: &mut Vec<Cmd>) {
        if self.right_visible() && self.right_view() == PanelView::Agent && self.agent_scroll > 0 {
            self.agent_scroll = 0;
        } else if let Some(name) = self.scrolled_session() {
            self.pane_to_live_end(name, cmds);
        } else if self.one_panel() && self.panel == Panel::Right {
            self.panel = Panel::Tree;
        } else if self.picked_count() > 0 {
            self.tree_state.clear_picked();
        } else if !self.filter.query.is_empty() {
            self.filter.query.clear();
            self.apply_filter();
        }
    }

    /// `space` on a bead row: picks the bead, or removes it from the picked
    /// beads, then selects the next bead. A row that is not a bead row does
    /// not change the picked beads.
    fn toggle_picked(&mut self) {
        if !self.bead_row_selected() {
            return;
        }
        let Some(tree) = &self.tree else {
            return;
        };
        let none_picked = self.tree_state.picked_count() == 0;
        if self.tree_state.toggle_picked(tree) {
            self.stepped = true;
            self.tree_state.down(tree);
            if none_picked {
                self.used(Feature::BeadPick);
            }
        }
    }

    /// `n` and `N`: selects the next or the previous waiting agent session.
    /// The sessions of the selected row come before the next row. The
    /// review agents of the pull request section come after the project
    /// section and before the first bead. The sessions of a row come in the
    /// order of their rows.
    fn jump_waiting(&mut self, forward: bool) {
        let waiting_of = |app: &Self, id: &BeadId| -> Vec<String> {
            app.sessions_in_row_order(id)
                .iter()
                .filter(|s| s.status == AgentStatus::Waiting)
                .map(|s| s.session.name.clone())
                .collect()
        };
        let row_key = self.agent_row_key();
        if let Some(id) = row_key.clone() {
            let names: Vec<String> = self
                .sessions_in_row_order(&id)
                .iter()
                .map(|s| s.session.name.clone())
                .collect();
            let current = self.selected_session().map(|s| s.session.name.clone());
            let index = names.iter().position(|n| Some(n) == current.as_ref());
            let waiting = waiting_of(self, &id);
            let position = |name: &String| names.iter().position(|n| n == name);
            let next = if self.title_selected() || self.group_row_selected() {
                // The session rows are below the title row or the bead row.
                waiting.first().filter(|_| forward)
            } else {
                index.and_then(|i| {
                    if forward {
                        waiting.iter().find(|n| position(n).is_some_and(|p| p > i))
                    } else {
                        waiting
                            .iter()
                            .rev()
                            .find(|n| position(n).is_some_and(|p| p < i))
                    }
                })
            };
            if let Some(name) = next.cloned() {
                self.select_row_key(&id);
                self.choose_session(id, name);
                self.used(Feature::TreeWaitingAgent);
                return;
            }
        }
        // All rows in display order, with all beads and the pull request
        // section expanded. `None` is the title row of the pull request
        // section. The search wraps at the end.
        let mut order: Vec<Option<BeadId>> = vec![Some(PROJECT_ID.clone()), None];
        order.extend(
            self.pr_items()
                .into_iter()
                .map(|pr| Some(review_key(pr.number()))),
        );
        if let Some(tree) = &self.tree {
            let mut all = TreeState::new();
            all.expand_all(tree);
            order.extend(tree.rows(&all).into_iter().map(|row| Some(row.id)));
        }
        if !forward {
            order.reverse();
        }
        let len = order.len();
        let current = if self.pr_title_selected() {
            Some(None)
        } else {
            row_key.map(Some)
        };
        let first = current
            .and_then(|current| order.iter().position(|o| *o == current))
            .map_or(0, |i| i + 1);
        let found = (0..len)
            .filter_map(|k| order[(first + k) % len].as_ref())
            .find(|id| !waiting_of(self, id).is_empty())
            .cloned();
        let Some(id) = found else {
            self.flash(Level::Info, "No agent waits for input.");
            return;
        };
        self.select_row_key(&id);
        let waiting = waiting_of(self, &id);
        let name = if forward {
            waiting.first()
        } else {
            waiting.last()
        };
        if let Some(name) = name.cloned() {
            self.choose_session(id, name);
            self.used(Feature::TreeWaitingAgent);
        }
    }

    /// Selects the row of the row key `id`: a bead, the project section, or
    /// a pull request. A pull request row that is selected stays, below its
    /// bead or in the section. Else the section shows its rows and selects
    /// the pull request.
    fn select_row_key(&mut self, id: &BeadId) {
        match review_number(id) {
            Some(_) if self.agent_row_key().as_ref() == Some(id) => {}
            Some(number) => {
                self.prs_open = true;
                self.select_section_pr(number);
            }
            None => self.select_row(id),
        }
    }

    /// `Tab`: with two panels, the other view of the right panel. In a
    /// one-panel layout: the right panel, its other view, and the tree
    /// panel again. The diff view covers both views, so `Tab` there shows
    /// the tree panel, and [`App::sync_diff`] closes the hidden diff view.
    fn tab(&mut self) {
        if self.one_panel() {
            match self.panel {
                Panel::Tree => {
                    self.panel = Panel::Right;
                    self.narrow_toggled = false;
                }
                Panel::Right
                    if self.has_views() && !self.narrow_toggled && self.diff_view.is_none() =>
                {
                    self.toggle_view();
                    self.narrow_toggled = true;
                }
                Panel::Right => self.panel = Panel::Tree,
            }
        } else {
            self.change_view();
        }
    }

    /// Changes the right panel between the Agent view and the Details view.
    /// A row without an agent session gets a message.
    fn change_view(&mut self) {
        if self.has_views() {
            self.toggle_view();
        } else if let Some(id) = self.selected_id() {
            let text = self.no_agent_text(id);
            self.flash(Level::Info, text);
        }
    }

    /// The message for an agent key on a row without an agent session.
    fn no_agent_text(&self, id: &BeadId) -> String {
        match self.sub_row {
            Some(SubRow::Terminal(_)) => {
                return "A terminal row has no agent. Select the row of the agent above it."
                    .to_owned();
            }
            Some(SubRow::Session(_) | SubRow::Pr(_)) | None => {}
        }
        if self.title_selected() && !self.sessions_of(&PROJECT_ID).is_empty() {
            return "The title row has no agent. Select a project session below it.".to_owned();
        }
        format!("No agent on {}. Press t to start one.", label(id))
    }

    /// `<` and `>`: makes the tree panel narrower or wider. The percent
    /// moves in steps until the panel width changes, because the minimum
    /// widths of the panels can hide a step. The percent stays in the range
    /// of `ui.tree_width`.
    fn change_tree_width(&mut self, wider: bool) {
        if self.is_narrow() {
            let text = format!(
                "The tree panel width changes only on a screen of {} columns or more.",
                layout::NARROW_WIDTH
            );
            self.flash(Level::Info, text);
            return;
        }
        if self.full_screen {
            let label = self.full_screen_key.label();
            let text = format!(
                "The tree panel width changes only with the two panels. {label} shows them."
            );
            self.flash(Level::Info, text);
            return;
        }
        let width = |percent| layout::tree_width(self.screen.width, percent);
        let start = width(self.tree_percent);
        let mut percent = self.tree_percent;
        loop {
            let next = if wider {
                percent.saturating_add(layout::TREE_WIDTH_STEP)
            } else {
                percent.saturating_sub(layout::TREE_WIDTH_STEP)
            };
            let next = next.clamp(*TREE_WIDTH_RANGE.start(), *TREE_WIDTH_RANGE.end());
            if next == percent {
                let text = if wider {
                    "The tree panel has its maximum width."
                } else {
                    "The tree panel has its minimum width."
                };
                self.flash(Level::Info, text);
                return;
            }
            percent = next;
            if width(percent) != start {
                self.tree_percent = percent;
                self.ui_state_changed = Some(self.clock);
                self.used(Feature::ScreenPanelWidth);
                return;
            }
        }
    }

    /// `s`: selects the next sort mode and sorts the tree again. The
    /// selection stays on its bead.
    fn next_sort(&mut self) {
        self.sort = self.sort.next();
        if let Some(tree) = &mut self.tree {
            tree.set_sort(self.sort);
        }
        self.ui_state_changed = Some(self.clock);
        self.flash(Level::Info, sort_text(self.sort));
        self.used(Feature::TreeSort);
    }

    /// The TUI state for the state file.
    fn ui_state(&self) -> UiState {
        UiState {
            tree_width: self.tree_percent,
            tree_width_setting: self.ui.tree_width,
            sort: self.sort,
            sort_setting: self.sort_setting,
        }
    }

    /// Asks for a write of the tree panel width and the sort mode when the
    /// last change is older than [`UI_STATE_SAVE_DELAY`], or at once with
    /// `now`. A series of `<`, `>` and `s` gives one write. A drag of the
    /// separator gives one write at the release.
    fn save_ui_state(&mut self, now: bool, cmds: &mut Vec<Cmd>) {
        let Some(changed) = self.ui_state_changed else {
            return;
        };
        if !now && self.clock - changed < UI_STATE_SAVE_DELAY {
            return;
        }
        self.ui_state_changed = None;
        let state = self.ui_state();
        if state == self.saved_ui_state {
            return;
        }
        self.saved_ui_state = state;
        cmds.push(Cmd::SaveUiState(state));
    }

    /// Saves a changed tree panel width or sort mode, then quits.
    fn quit(&mut self, cmds: &mut Vec<Cmd>) {
        self.save_ui_state(true, cmds);
        cmds.push(Cmd::Quit);
    }

    fn toggle_view(&mut self) {
        self.view = match self.view {
            PanelView::Agent => PanelView::Details,
            PanelView::Details => PanelView::Agent,
        };
        self.used(Feature::ScreenPanelView);
    }

    /// Shows the right panel in place of the tree when the screen has one
    /// panel.
    fn show_right_panel(&mut self) {
        if self.one_panel() {
            self.panel = Panel::Right;
            self.narrow_toggled = false;
        }
    }

    fn show_agent(&mut self) {
        self.view = PanelView::Agent;
        if self.one_panel() {
            self.panel = Panel::Right;
            self.narrow_toggled = true;
        }
    }

    /// `w`: starts an agent on the selected bead in the project root. On a
    /// bead with a live agent, asks first.
    fn start_in_root(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.require_tmux() {
            return;
        }
        let Some(bead) = self.selected_bead() else {
            return;
        };
        let (id, title) = (bead.id.clone(), bead.title.clone());
        let choice = StartChoice {
            worktree: Some(false),
            ..StartChoice::default()
        };
        self.start_or_ask(id, title, choice, cmds);
    }

    /// `P`, and `w` on the project section: starts a project session, an
    /// agent in the project root without a bead.
    fn start_project(&mut self, cmds: &mut Vec<Cmd>) {
        if self.require_tmux() {
            let choice = StartChoice::default();
            self.start_or_ask(PROJECT_ID.clone(), String::new(), choice, cmds);
        }
    }

    /// `w` on a pull request row: starts a review agent (ARCHITECTURE 8.17).
    fn start_review(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.require_tmux() {
            return;
        }
        let Some(pr) = self.selected_pr() else {
            return;
        };
        let PrItem::Open(pr) = pr else {
            self.flash(Level::Info, not_listed_text(pr.number()));
            return;
        };
        let (id, title) = (review_key(pr.number), pr.title.clone());
        self.start_or_ask(id, title, StartChoice::default(), cmds);
    }

    /// The display name of an agent id, or the id when no definition has it.
    pub fn agent_name<'a>(&'a self, id: &'a str) -> &'a str {
        self.agents
            .iter()
            .find(|a| a.id == id)
            .map_or(id, |a| a.name.as_str())
    }

    /// Starts an agent on a row with the choices `choice`. With a live
    /// agent on the row, asks first. A project session selects the session
    /// row of the project section.
    fn start_or_ask(
        &mut self,
        id: BeadId,
        title: String,
        choice: StartChoice,
        cmds: &mut Vec<Cmd>,
    ) {
        if id == PROJECT_ID {
            self.project_row = Some(ProjectRow::Session);
        }
        if self.starting.contains(&id) {
            let text = format!("The agent on {} is starting.", label(&id));
            self.flash(Level::Info, text);
            return;
        }
        if self.has_live_session(&id) {
            self.overlay = Some(Overlay::ConfirmStart {
                bead: id,
                title,
                choice,
            });
            return;
        }
        self.expect_profile(&choice);
        let options = self.start_options(choice, false);
        self.push_start(id, title, options, cmds);
    }

    /// The start options of `choice` with the pane size of the Agent view.
    fn start_options(&self, choice: StartChoice, allow_more: bool) -> StartOptions {
        StartOptions {
            size: self.pane_size(),
            worktree: choice.worktree,
            allow_more,
            agent: choice.agent,
            no_wrapper: false,
            branch: choice.branch,
            no_prompt: choice.no_prompt,
            project_prompt: None,
            model: choice.model,
            effort: choice.effort,
            // The TUI is the operator, so its starts have no owner (8.20).
            caller: None,
            promotion: choice.values.promotion,
            stage_confirmed: choice.stage_confirmed,
            paths: choice.values.paths,
            no_earlier_work: false,
            unlock: choice.unlock,
            slot: None,
            voyage: None,
            run: None,
        }
    }

    /// The promotion and the expected paths of a new session on `bead`, from
    /// the bead and its ancestors in the tree (ARCHITECTURE 8.25, 8.26). They
    /// are empty when a start with the directory choice `worktree` gets no
    /// worktree. The error is the error of the start.
    fn start_values(&self, bead: &Bead, worktree: Option<bool>) -> Result<StartValues, String> {
        if !worktree.unwrap_or(self.project.agent.worktree) {
            return Ok(StartValues::default());
        }
        let ancestors = self.tree.as_ref().into_iter().flat_map(|tree| {
            let parent = bead.parent_id();
            let above = parent.map(|id| tree.ancestors(id)).unwrap_or_default();
            parent
                .into_iter()
                .chain(above)
                .filter_map(|id| tree.bead(id))
        });
        let chain = std::iter::once(bead).chain(ancestors);
        self.project.promote.for_start(chain)
    }

    fn push_start(
        &mut self,
        id: BeadId,
        title: String,
        options: StartOptions,
        cmds: &mut Vec<Cmd>,
    ) {
        let review = match review_number(&id) {
            Some(number) => match self.prs.all().iter().find(|pr| pr.number == number) {
                Some(pr) => Some((self.prs.bead_of(number).cloned(), pr.review_brief())),
                None => {
                    let text = format!("The pull request #{number} is not open now.");
                    self.flash(Level::Error, text);
                    return;
                }
            },
            None => None,
        };
        self.starting.insert(id.clone());
        self.apply_marks();
        self.show_agent();
        let name = label(&id);
        let who = options
            .agent
            .as_deref()
            .map_or("an agent", |agent| self.agent_name(agent));
        let text = if review.is_some() {
            format!("Starting {who} to review {name}…")
        } else if options.worktree == Some(false) {
            format!("Starting {who} on {name} in the project root…")
        } else {
            format!("Starting {who} on {name}…")
        };
        self.flash(Level::Info, text);
        if let Some((bead, review)) = review {
            cmds.push(Cmd::StartReview {
                key: id,
                bead,
                review,
                options,
            });
        } else if id == PROJECT_ID {
            cmds.push(Cmd::StartProject {
                size: options.size,
                allow_more: options.allow_more,
                agent: options.agent,
                model: options.model,
                effort: options.effort,
                unlock: options.unlock,
            });
        } else {
            cmds.push(Cmd::StartAgent {
                bead: id,
                title,
                options,
            });
        }
    }

    /// `S`: asks for the ready beads. [`App::on_ready`] starts the agent.
    fn start_next_ready(&mut self, cmds: &mut Vec<Cmd>) {
        if self.require_tmux() {
            self.flash(Level::Info, "Looking for the next ready bead…");
            cmds.push(Cmd::LoadReady);
        }
    }

    /// Starts an agent on the first ready bead without a live agent, and
    /// selects the bead. `bd ready` also gives epics and beads with an
    /// assignee: `S` skips them, because the claim of the agent fails on a
    /// bead with a different assignee. `S` also skips a decision record:
    /// only the operator answers it.
    fn on_ready(&mut self, result: Result<Vec<Bead>, BeadsError>, cmds: &mut Vec<Cmd>) {
        let beads = match result {
            Ok(beads) => beads,
            Err(e) => {
                self.report_error("Cannot get the ready beads".to_owned(), e.to_string());
                return;
            }
        };
        let next = beads.into_iter().find(|b| {
            let assigned = b.assignee.as_deref().is_some_and(|a| !a.trim().is_empty());
            b.issue_type != "epic"
                && !beadmux_core::decisions::is_record(b)
                && !assigned
                && !self.has_live_session(&b.id)
                && !self.starting.contains(&b.id)
        });
        let Some(bead) = next else {
            self.flash(Level::Info, "No ready bead without an agent.");
            return;
        };
        // A new selection would end the live focus.
        if self.focus.is_none() {
            self.select_row(&bead.id);
        }
        let values = match self.start_values(&bead, None) {
            Ok(values) => values,
            Err(error) => {
                self.report_error(format!("Cannot start an agent on {}", bead.id), error);
                return;
            }
        };
        // `S` shows no stage, so the operator confirms none.
        let options = StartOptions {
            size: self.pane_size(),
            promotion: values.promotion,
            paths: values.paths,
            ..StartOptions::default()
        };
        self.push_start(bead.id, bead.title, options, cmds);
    }

    /// `[` and `]`: selects the previous or the next agent session of the
    /// selected bead, in the order of the rows. On a session row, the row of
    /// that session gets the selection.
    fn cycle_session(&mut self, forward: bool) {
        let Some(id) = self.agent_row_key() else {
            return;
        };
        let current = self.selected_session().map(|s| s.session.name.clone());
        let names: Vec<String> = self
            .sessions_in_row_order(&id)
            .iter()
            .map(|s| s.session.name.clone())
            .collect();
        if current.is_none() || names.len() < 2 {
            let text = if current.is_none() {
                self.no_agent_text(&id)
            } else {
                let name = labels_first(std::slice::from_ref(&id));
                format!("{name} has one agent. Press t to start one more.")
            };
            self.flash(Level::Info, text);
            return;
        }
        let index = names
            .iter()
            .position(|n| Some(n) == current.as_ref())
            .unwrap_or(0);
        let next = if forward {
            (index + 1) % names.len()
        } else {
            (index + names.len() - 1) % names.len()
        };
        let name = names[next].clone();
        if matches!(self.sub_row, Some(SubRow::Session(_))) {
            self.select_sub(Some(SubRow::Session(name)));
        } else {
            self.chosen.insert(id, name);
        }
        self.agent_scroll = 0;
        self.show_agent();
        self.used(Feature::TreeNextAgent);
    }

    /// Shows an error in a dialog. With the live focus or another dialog
    /// open, the status bar shows the error.
    fn report_error(&mut self, title: String, body: String) {
        if self.focus.is_some() || self.overlay.is_some() {
            self.flash(Level::Error, format!("{title}: {body}"));
        } else {
            self.overlay = Some(Overlay::Error { title, body });
        }
    }

    /// Enter: gives the live focus to the agent of the selected bead. For a
    /// bead without a live agent, Enter expands or collapses the children,
    /// or shows how to start or resume an agent.
    fn enter(&mut self, cmds: &mut Vec<Cmd>) {
        let pr_row = self.pr_section_selected() || self.selected_pr().is_some();
        if pr_row && !self.selected_session().is_some_and(SessionView::is_live) {
            // The right panel shows the pull request, or its review agent.
            if self.one_panel() {
                self.panel = Panel::Right;
                self.narrow_toggled = false;
            }
            return;
        }
        let Some(id) = self.agent_row_key() else {
            return;
        };
        if self.focus_terminal(cmds) {
            self.used_focus();
            return;
        }
        if self.title_selected() {
            // The right panel shows the project summary.
            if self.one_panel() {
                self.panel = Panel::Right;
                self.narrow_toggled = false;
            }
            return;
        }
        let session = self
            .selected_session()
            .map(|s| (s.session.name.clone(), s.is_live()));
        if let Some((name, true)) = session {
            self.focus_session(id, name, cmds);
            self.used_focus();
            return;
        }
        // On a session row, Enter is for the session, not for the children.
        if self.sub_row.is_none() && self.current_row().is_some_and(|r| r.has_children) {
            self.with_tree(TreeState::toggle);
            return;
        }
        self.no_live_agent(&id, session.is_some());
    }

    /// Gives the live focus to the live agent session `name` of `id`.
    fn focus_session(&mut self, id: BeadId, name: String, cmds: &mut Vec<Cmd>) {
        if self.require_tmux() {
            self.agent_scroll = 0;
            self.pane_to_live_end(name.clone(), cmds);
            self.show_agent();
            // The Agent view must keep this session during the focus.
            self.chosen.insert(id.clone(), name.clone());
            self.focus = Some(Focus { bead: id, name });
        }
    }

    /// `f`: the full-screen attach to the agent of the selected bead.
    fn attach(&mut self, cmds: &mut Vec<Cmd>) {
        let Some(id) = self.agent_row_key() else {
            return;
        };
        if let Some(name) = self.selected_terminal().map(|t| t.name.clone()) {
            if self.require_tmux() {
                cmds.push(Cmd::Attach(name));
            }
            return;
        }
        match self
            .selected_session()
            .map(|s| (s.session.name.clone(), s.is_live()))
        {
            Some((name, true)) => {
                if self.require_tmux() {
                    cmds.push(Cmd::Attach(name));
                }
            }
            session => self.no_live_agent(&id, session.is_some()),
        }
    }

    fn no_live_agent(&mut self, id: &BeadId, exited: bool) {
        if exited {
            let text = format!("The agent on {} exited. Press r to resume it.", label(id));
            self.flash(Level::Info, text);
        } else if self.require_tmux() {
            let text = self.no_agent_text(id);
            self.flash(Level::Info, text);
        }
    }

    /// The selected bead and its live session name, or a message.
    fn live_session(&mut self) -> Option<(BeadId, String)> {
        if !self.require_tmux() {
            return None;
        }
        let id = self.agent_row_key()?;
        let name = label(&id);
        let text = match self.selected_session() {
            Some(s) if s.is_live() => return Some((id, s.session.name.clone())),
            Some(_) => format!("The agent on {name} exited. Press r to resume it."),
            None => self.no_agent_text(&id),
        };
        self.flash(Level::Info, text);
        None
    }

    /// Puts the text of the editor into its field. After a failure, the
    /// field keeps its text.
    fn on_editor_closed(&mut self, target: EditorTarget, result: EditResult) {
        let text = match result {
            EditResult::Text(text) => text,
            EditResult::AtOnce => {
                self.flash(Level::Warn, editor::AT_ONCE_HINT);
                return;
            }
            EditResult::Failed(error) => {
                self.flash(Level::Error, error);
                return;
            }
        };
        match (target, self.overlay.take()) {
            (EditorTarget::Form(field), Some(Overlay::BeadForm(mut form))) => {
                if form.set_text(field, &text) {
                    self.used(Feature::BeadEditor);
                }
                self.overlay = Some(Overlay::BeadForm(form));
            }
            (_, overlay) => {
                self.overlay = overlay;
                self.flash(
                    Level::Warn,
                    "The dialog closed. bdm did not use the text of the editor.",
                );
            }
        }
    }

    fn confirm_stop(&mut self) {
        if self.confirm_stop_terminal() {
            return;
        }
        if let Some((bead, name)) = self.live_session() {
            self.overlay = Some(Overlay::ConfirmStop { bead, name });
        }
    }

    /// `D`: asks before it removes the selected exited session: its worktree
    /// and its record, or only its record when it has no worktree.
    fn confirm_remove(&mut self) {
        if !self.require_tmux() {
            return;
        }
        let Some(id) = self.agent_row_key() else {
            return;
        };
        let session = self.selected_session().map(|s| {
            let tree = s.session.worktree.clone();
            (
                s.session.name.clone(),
                s.is_live(),
                tree,
                s.worktree_state.clone(),
            )
        });
        let missing = match self.title_selected() {
            true => self.no_agent_text(&id),
            false => format!("No agent on {}.", label(&id)),
        };
        let text = match session {
            None => missing,
            Some((_, true, tree, _)) => {
                let what = if tree.is_some() { "its worktree" } else { "it" };
                format!(
                    "The agent on {} runs. Stop it with x before you remove {what}.",
                    label(&id)
                )
            }
            Some((name, false, None, _)) => {
                self.overlay = Some(Overlay::ConfirmForget { bead: id, name });
                return;
            }
            Some((name, false, Some(worktree), state)) => {
                let terminals = self.terminals_in(&worktree.path);
                self.overlay = Some(Overlay::ConfirmRemove {
                    name,
                    worktree,
                    state,
                    terminals,
                });
                return;
            }
        };
        self.flash(Level::Info, text);
    }

    /// `u`: lists the base branches for a pull request of the branch of the
    /// selected session. The base branch menu opens when the list comes.
    fn load_pr_bases(&mut self, cmds: &mut Vec<Cmd>) {
        let Some(id) = self.selected_id().cloned() else {
            return;
        };
        let session = self
            .selected_session()
            .map(|s| (s.session.name.clone(), s.session.worktree.clone()));
        let base = self
            .selected_session()
            .and_then(|s| s.session.base())
            .map(|base| host_branch(base).to_owned());
        let text = match session {
            None if self.title_selected() => self.no_agent_text(&id),
            None => format!("No agent on {}.", label(&id)),
            Some((name, None)) => format!(
                "The agent {name} on {} has no worktree, so it has no branch for a pull request.",
                label(&id)
            ),
            Some((name, Some(tree))) if tree.branch.is_empty() => format!(
                "The review agent {name} has a worktree without a branch, so it has no branch \
                 for a pull request."
            ),
            Some((_, Some(tree))) if self.pushing(&tree.branch) => {
                format!("bdm pushes {} and opens its pull request now.", tree.branch)
            }
            Some((name, Some(tree))) => {
                cmds.push(Cmd::LoadPrBases {
                    bead: id,
                    name,
                    branch: tree.branch,
                    base,
                });
                return;
            }
        };
        self.flash(Level::Info, text);
    }

    /// Opens the base branch menu of the session `name` with the base
    /// branch selected: the first entry of `bases`.
    fn open_pr_menu(&mut self, menu: PrMenu, result: Result<Vec<BaseBranch>, String>) {
        let bases = match result {
            Ok(bases) => bases,
            Err(error) => {
                let title = format!("Cannot list the branches for {}", menu.branch);
                self.report_error(title, error);
                return;
            }
        };
        // A dialog or the live focus that came after `u` keeps the keys.
        if self.overlay.is_some() || self.focus.is_some() {
            return;
        }
        if bases.is_empty() {
            let text = format!("No branch other than {} for a pull request.", menu.branch);
            self.flash(Level::Info, text);
            return;
        }
        self.overlay = Some(Overlay::PrMenu {
            bead: menu.bead,
            name: menu.name,
            branch: menu.branch,
            bases,
            index: 0,
        });
    }

    /// The keys of the base branch menu. `⏎` pushes the branch and opens the
    /// pull request to the selected base branch, after a confirmation when
    /// the worktree has files with changes that are not committed.
    fn on_pr_menu_key(
        &mut self,
        menu: PrMenu,
        index: usize,
        code: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let last = menu.bases.len().saturating_sub(1);
        let index = match code {
            KeyCode::Esc | KeyCode::Char('q') => return None,
            KeyCode::Char('j') | KeyCode::Down => (index + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => index.saturating_sub(1),
            KeyCode::Enter => {
                let base = menu.bases.into_iter().nth(index)?.name;
                let uncommitted = self.uncommitted_of(&menu.name);
                if uncommitted > 0 {
                    return Some(Overlay::ConfirmPr {
                        bead: menu.bead,
                        branch: menu.branch,
                        base,
                        uncommitted,
                    });
                }
                self.push_pull_request(menu.bead, menu.branch, base, cmds);
                return None;
            }
            _ => index,
        };
        Some(Overlay::PrMenu {
            bead: menu.bead,
            name: menu.name,
            branch: menu.branch,
            bases: menu.bases,
            index,
        })
    }

    /// The files with changes that are not committed in the worktree of the
    /// session `name`, from the last worktree check.
    fn uncommitted_of(&self, name: &str) -> u32 {
        self.sessions
            .iter()
            .find(|s| s.session.name == name)
            .and_then(|s| match &s.worktree_state {
                Some(WorktreeState::Known(counts)) => Some(counts.uncommitted()),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// True when the pull request job of `branch` runs.
    pub fn pushing(&self, branch: &str) -> bool {
        self.pr_sends.get(branch).is_some_and(|send| !send.pushed)
    }

    /// True from `u` on a branch of the bead `id` to the list of the open
    /// pull requests that shows the pull request. The tree shows the push
    /// marker on the bead.
    pub fn sending_pr(&self, id: &BeadId) -> bool {
        self.pr_sends.values().any(|send| send.bead == *id)
    }

    /// True when the tree shows a push marker, so the main loop sends
    /// [`Msg::Animate`].
    pub fn animates(&self) -> bool {
        !self.pr_sends.is_empty()
    }

    fn push_pull_request(
        &mut self,
        bead: BeadId,
        branch: String,
        base: String,
        cmds: &mut Vec<Cmd>,
    ) {
        let text = format!("Pushing {branch} and opening a pull request to {base}…");
        self.flash(Level::Info, text);
        let send = PrSend {
            bead: bead.clone(),
            pushed: false,
        };
        self.pr_sends.insert(branch.clone(), send);
        cmds.push(Cmd::OpenPullRequest { bead, branch, base });
    }

    fn on_pull_request(
        &mut self,
        bead: &BeadId,
        branch: &str,
        result: Result<pull_request::Done, String>,
    ) {
        self.pr_sends.remove(branch);
        let done = match result {
            Ok(done) => done,
            Err(error) => {
                let title = format!("Cannot open a pull request for {}", label(bead));
                self.report_error(title, error);
                return;
            }
        };
        self.used(Feature::PullRequestOpen);
        let url = &done.opened.url;
        let text = if done.opened.created {
            format!("Opened a pull request for {}: {url}", label(bead))
        } else {
            format!("The push updated the open pull request {url}")
        };
        self.flash(Level::Info, text);
        if let CommentOutcome::Failed(error) = done.comment {
            let text = format!(
                "Cannot add the comment {} to {}: {error}",
                pull_request::comment_text(url),
                label(bead)
            );
            self.notice(Level::Warn, text);
        }
        // The new pull request, or the new head of the open one.
        self.reload_prs();
        // The push marker stays until the list shows the pull request.
        if self.pr_list_on() {
            let send = PrSend {
                bead: bead.clone(),
                pushed: true,
            };
            self.pr_sends.insert(branch.to_owned(), send);
        }
    }

    fn on_worktree_removed(&mut self, name: &str, result: Result<RemovedWorktree, String>) {
        let removed = match result {
            Ok(removed) => removed,
            Err(error) => {
                let title = format!("Cannot remove the worktree of {name}");
                self.report_error(title, error);
                return;
            }
        };
        self.used(Feature::SessionRemove);
        let branch = &removed.worktree.branch;
        // The terminals that stopped with the worktree, after `sep`.
        let stopped = |sep: &str| match removed.terminals {
            0 => String::new(),
            1 => format!("{sep}stopped its terminal"),
            n => format!("{sep}stopped its {n} terminals"),
        };
        let (level, text) = match &removed.branch {
            // The detached worktree of a review has no branch.
            BranchOutcome::Kept if branch.is_empty() => (
                Level::Info,
                format!("Removed the worktree of {name}{}.", stopped(" and ")),
            ),
            BranchOutcome::Kept => (
                Level::Info,
                format!(
                    "Removed the worktree of {name}{}. The branch {branch} stays.",
                    stopped(" and ")
                ),
            ),
            BranchOutcome::Deleted => (
                Level::Info,
                format!(
                    "Removed the worktree of {name}{} and deleted the branch {branch}.",
                    stopped(", ")
                ),
            ),
            BranchOutcome::NotDeleted(error) => (
                Level::Warn,
                format!(
                    "Removed the worktree of {name}{}. The branch {branch} stays: {error}",
                    stopped(" and ")
                ),
            ),
        };
        self.flash(level, text);
    }

    fn resume(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.require_tmux() {
            return;
        }
        let Some(id) = self.agent_row_key() else {
            return;
        };
        let session = self
            .selected_session()
            .map(|s| (s.session.name.clone(), s.is_live()));
        let missing = self.no_agent_text(&id);
        let id = label(&id);
        match session {
            Some((name, false)) => {
                self.show_agent();
                self.flash(Level::Info, format!("Resuming the agent on {id}…"));
                cmds.push(Cmd::ResumeAgent {
                    name,
                    size: self.pane_size(),
                });
            }
            Some((_, true)) => self.flash(
                Level::Info,
                format!("The agent on {id} runs. Press ⏎ to focus it."),
            ),
            None => self.flash(Level::Info, missing),
        }
    }

    fn on_beads(&mut self, result: Result<Vec<Bead>, BeadsError>) {
        match result {
            Ok(beads) => {
                let first = self.tree.is_none();
                let mut tree = BeadTree::build(beads, &self.filter, self.sort, &self.marks());
                tree.set_start_times(&self.start_times());
                if first {
                    for bead in tree.beads() {
                        let open = bead.status != BeadStatus::Closed;
                        if open && tree.children(&bead.id).next().is_some() {
                            self.tree_state.set_expanded(bead.id.clone(), true);
                        }
                    }
                }
                self.tree = Some(tree);
                self.relink_prs();
                self.select_created();
                if self.beads_error.take().is_some() {
                    self.flash(Level::Info, "The beads loaded again.");
                }
            }
            Err(error) => {
                let text = error.to_string();
                if self.beads_error.as_deref() != Some(text.as_str()) {
                    self.flash(Level::Error, format!("Cannot load the beads: {text}"));
                }
                self.beads_error = Some(text);
            }
        }
    }

    /// Replaces the changed beads in the snapshot and builds the tree again.
    /// Without a snapshot, the next full load gives the beads.
    fn on_bead_changes(&mut self, changes: BeadChanges) {
        let Some(tree) = &self.tree else { return };
        let beads = changes.apply(tree.beads().cloned().collect());
        self.on_beads(Ok(beads));
    }

    fn on_detail(&mut self, id: BeadId, result: Result<Box<LoadedDetail>, BeadsError>) {
        let key = self
            .tree
            .as_ref()
            .and_then(|t| t.bead(&id))
            .map(|b| (b.updated_at, b.comment_count));
        let entry = self.details.entry(id).or_default();
        if entry.key.is_none() {
            entry.key = key;
        }
        entry.loading = false;
        entry.data = Some(result.map(Arc::from).map_err(|e| e.to_string()));
    }

    fn on_sessions(&mut self, list: Arc<Vec<SessionView>>, cmds: &mut Vec<Cmd>) {
        let mut newly_waiting: Vec<String> = Vec::new();
        for view in list.iter().filter(|s| s.status == AgentStatus::Waiting) {
            let was_waiting = self
                .sessions
                .iter()
                .any(|o| o.session.name == view.session.name && o.status == AgentStatus::Waiting);
            let row_key = row_key_of(&view.session).0;
            if !was_waiting && !newly_waiting.contains(&row_key) {
                newly_waiting.push(row_key);
            }
        }
        if self.sessions_seen && !newly_waiting.is_empty() {
            if self.ui.bell_on_waiting {
                cmds.push(Cmd::Bell);
            }
            if self.ui.desktop_notify {
                cmds.push(self.waiting_notification(&newly_waiting));
            }
            let ids: Vec<BeadId> = newly_waiting.iter().cloned().map(BeadId::new).collect();
            let names = labels_first(&ids);
            let text = format!("{names} waits for input. Press n to go there.");
            self.flash(Level::Warn, text);
        }
        if let Some(text) = self.root_changes_text(&list) {
            self.notice(Level::Warn, text);
        }
        for old in self.sessions.iter().filter(|s| s.is_live()) {
            let live = list
                .iter()
                .any(|s| s.session.name == old.session.name && s.is_live());
            if !live {
                cmds.push(Cmd::DropInputQueue(old.session.name.clone()));
                self.pane_scrolled.remove(&old.session.name);
            }
        }
        self.promote_finished(&list, cmds);
        self.chosen
            .retain(|_, name| list.iter().any(|s| &s.session.name == name));
        self.sessions = list;
        self.sessions_seen = true;
        self.apply_marks();
        self.relink_prs();
    }

    /// The message about new changes of the project root during a project
    /// session of `list` ([`RootChanges::is_news_after`]). One change gives
    /// one message for all sessions, with the changes since the start of
    /// the newest session that got them. The text names no cause: the
    /// operator and each session in the project root can make a change.
    ///
    /// [`RootChanges::is_news_after`]: beadmux_core::RootChanges::is_news_after
    fn root_changes_text(&self, list: &[SessionView]) -> Option<String> {
        let (view, changes) = list
            .iter()
            .filter_map(|view| Some((view, view.root_changes.as_ref()?)))
            .filter(|(view, changes)| {
                let old = self
                    .sessions
                    .iter()
                    .find(|old| old.session.name == view.session.name);
                changes.is_news_after(old.and_then(|old| old.root_changes.as_ref()))
            })
            .max_by_key(|(view, _)| view.session.run_started_at())?;
        let live = list
            .iter()
            .filter(|view| view.is_live() && view.session.worktree.is_none())
            .count();
        let during = if live > 1 {
            format!("{live} live sessions")
        } else {
            let name = view.title().unwrap_or(&view.session.name);
            format!("the session {}", text::truncate(name, ROOT_SESSION_NAME))
        };
        // The status bar cuts the end, so the changes come first.
        Some(format!("Project root: {changes} during {during}."))
    }

    fn notification_title(&self) -> String {
        if self.workspace.is_empty() {
            "bdm".to_owned()
        } else {
            format!("bdm · {}", self.workspace)
        }
    }

    /// The desktop notification for agents that changed to `Waiting`.
    fn waiting_notification(&self, beads: &[String]) -> Cmd {
        let title = self.notification_title();
        let ids: Vec<BeadId> = beads.iter().map(|id| BeadId::new(id.clone())).collect();
        let body = match ids.as_slice() {
            [id] => match self.tree.as_ref().and_then(|t| t.bead(id)) {
                Some(bead) => format!("{id} waits for input: {}", bead.title),
                None => format!("{} waits for input.", labels_first(&ids)),
            },
            more => format!("{} wait for input.", labels_first(more)),
        };
        Cmd::Notify { title, body }
    }

    fn on_started(&mut self, view: SessionView, warnings: Vec<String>) {
        let bead = row_key_of(&view.session);
        self.starting.remove(&bead);
        self.used_start(&bead, &view);
        let name = view.session.name.clone();
        let mut text = format!("The agent on {} started in {name}", label(&bead));
        match (&view.session.review, &view.session.worktree) {
            (Some(review), _) => {
                let commit: String = review.head_oid.chars().take(7).collect();
                text.push_str(&format!(" at the commit {commit}"));
            }
            (None, Some(tree)) => text.push_str(&format!(" on the branch {}", tree.branch)),
            (None, None) => {}
        }
        // The Agent view shows the new session.
        self.chosen.insert(bead.clone(), name.clone());
        let mut list: Vec<SessionView> = self.sessions.as_ref().clone();
        list.retain(|s| s.session.name != name);
        list.push(view);
        self.sessions = Arc::new(list);
        self.apply_marks();
        self.relink_prs();
        if warnings.is_empty() {
            self.flash(Level::Info, format!("{text}."));
        } else {
            let warnings = warnings.join("; ");
            self.flash(Level::Warn, format!("{text}: {warnings}."));
        }
    }

    /// Removes the start markers of the failed starts and shows their
    /// errors. Some failed starts give one dialog.
    fn on_start_failed(&mut self, failures: Vec<(BeadId, String)>) {
        for (bead, _) in &failures {
            self.starting.remove(bead);
        }
        self.apply_marks();
        let (name, body) = match failures.as_slice() {
            [] => return,
            [(bead, error)] => (label(bead), error.clone()),
            _ => (bead_count(failures.len()), failures_text(&failures)),
        };
        let title = format!("Cannot start an agent on {name}");
        if self.focus.is_some() {
            // A dialog would take keys from the agent.
            self.flash(Level::Error, format!("{title}: {body}"));
        } else {
            self.overlay = Some(Overlay::Error { title, body });
        }
    }

    /// Makes the derived state agree with the state: the selection, the
    /// detail load and the pane stream.
    fn sync(&mut self, cmds: &mut Vec<Cmd>) {
        let index = match &self.tree {
            Some(tree) => self.tree_state.sync(tree),
            None => None,
        };
        self.sync_sub_row();
        self.sync_pr_row();
        let selected = self.selected_id().cloned();
        let selected_pr = self.selected_pr().map(PrItem::number);
        if selected != self.selected || selected_pr != self.selected_pr_number {
            // A selection in the right panel loses its text. A press in
            // the tree selects a row and keeps its selection.
            if self
                .selection
                .as_ref()
                .is_some_and(|s| *s.source() != Source::Screen)
            {
                self.selection = None;
                self.dirty = true;
            }
            self.selected_pr_number = selected_pr;
            self.diff_view = None;
            self.detail_scroll = 0;
            self.agent_scroll = 0;
            self.pane_wheel = 0;
            self.details
                .retain(|id, e| Some(id) == selected.as_ref() || e.data.is_some());
            for (id, entry) in &mut self.details {
                let failed = matches!(entry.data, Some(Err(_)));
                if Some(id) != selected.as_ref() && (entry.loading || failed) {
                    entry.loading = false;
                    entry.key = None;
                }
            }
            self.selected = selected;
        }
        if let Some(index) = index {
            self.scroll_tree_to(index);
        }
        if self
            .selection
            .as_ref()
            .is_some_and(|s| self.selection_top(s).is_none())
        {
            self.selection = None;
            self.dirty = true;
        }
        self.sync_focus();
        self.sync_course();
        self.sync_start();
        self.load_start(cmds);
        self.sync_detail(cmds);
        self.sync_summary(cmds);
        self.sync_prs(cmds);
        self.sync_diff(cmds);
        self.sync_activity(cmds);
        self.sync_decisions(cmds);
        self.sync_queue(cmds);
        self.sync_capacity(cmds);
        self.sync_deployments(cmds);
        self.sync_stream(cmds);
    }

    /// Keeps the live focus on a live agent of the selected bead, with the
    /// Agent view on the screen. Ends the focus with a message when the
    /// agent exits or goes away.
    fn sync_focus(&mut self) {
        let Some(focus) = &self.focus else {
            return;
        };
        if focus.name.starts_with(SHELL_SESSION_PREFIX) {
            self.sync_terminal_focus();
            return;
        }
        let session = self.sessions.iter().find(|s| s.session.name == focus.name);
        let text = match session {
            None => format!("The session {} is gone.", focus.name),
            Some(s) if !s.is_live() => format!("The agent on {} exited.", label(&focus.bead)),
            Some(_) if self.agent_row_key().as_ref() != Some(&focus.bead) => {
                let name = labels_first(std::slice::from_ref(&focus.bead));
                format!("{name} is not in the tree.")
            }
            Some(_) => {
                self.view = PanelView::Agent;
                if self.one_panel() {
                    self.panel = Panel::Right;
                }
                return;
            }
        };
        self.focus = None;
        self.flash(Level::Warn, format!("{text} The keys go to bdm again."));
    }

    /// Scrolls the tree so that the row at `index` is on the screen. The
    /// offset counts lines: a row and the empty line above it are two lines.
    fn scroll_tree_to(&mut self, index: usize) {
        let height = self.tree_height().max(1);
        let rows = self.rows();
        let lines = hit::bead_lines(self, &rows);
        let sub = match self.project_row {
            None => self.sub_row.clone(),
            Some(_) => None,
        };
        let target = match (sub, rows.get(index)) {
            (Some(SubRow::Session(name)), Some(row)) => self
                .session_rows_of(&row.id)
                .iter()
                .position(|s| s.session.name == name)
                .map(|j| TreeLine::BeadSession(index, j)),
            (Some(SubRow::Terminal(name)), Some(row)) => self
                .terminals_of(&row.id)
                .iter()
                .position(|t| t.name == name)
                .map(|j| TreeLine::Terminal(index, j)),
            (Some(SubRow::Pr(number)), Some(row)) => self
                .prs_of(&row.id)
                .iter()
                .position(|pr| pr.number() == number)
                .map(|j| TreeLine::BeadPr(index, j)),
            _ => None,
        }
        .unwrap_or(TreeLine::Bead(index));
        let line = lines.iter().position(|l| *l == target).unwrap_or(0);
        if line < self.tree_offset {
            self.tree_offset = line;
        } else if line >= self.tree_offset + height {
            self.tree_offset = line + 1 - height;
        }
        self.tree_offset = self.tree_offset.min(lines.len().saturating_sub(height));
    }

    fn sync_detail(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.right_visible() || self.right_view() != PanelView::Details {
            return;
        }
        let Some(bead) = self.selected_bead() else {
            return;
        };
        let (id, key) = (bead.id.clone(), (bead.updated_at, bead.comment_count));
        let entry = self.details.entry(id.clone()).or_default();
        if entry.key != Some(key) {
            entry.key = Some(key);
            entry.loading = true;
            cmds.push(Cmd::LoadDetail(id));
        }
    }

    /// Asks for the git data of the project summary when the summary opens,
    /// and again [`WORKTREE_INTERVAL`] after the last data while it stays
    /// open. One request at a time.
    fn sync_summary(&mut self, cmds: &mut Vec<Cmd>) {
        let open = self.summary_visible();
        let opened = open && !self.summary_open;
        self.summary_open = open;
        if !open || self.summary.loading {
            return;
        }
        let due = self.summary.loaded_at.is_none_or(|at| {
            (self.clock - at)
                .to_std()
                .is_ok_and(|age| age >= WORKTREE_INTERVAL)
        });
        if opened || due {
            self.summary.loading = true;
            cmds.push(Cmd::LoadSummary);
        }
    }

    fn on_summary(&mut self, result: Result<Arc<ProjectGit>, String>) {
        self.summary.loading = false;
        self.summary.loaded_at = Some(self.clock);
        self.summary.data = Some(result);
    }

    fn sync_stream(&mut self, cmds: &mut Vec<Cmd>) {
        let shown = self.right_visible() && self.right_view() == PanelView::Agent;
        let terminal = self
            .selected_terminal()
            .filter(|_| shown)
            .map(|t| StreamTarget {
                name: t.name.clone(),
                size: self.pane_size(),
                scrollback: self.stream_scrollback(&t.name),
                live: true,
                attached: t.attached,
                focused: self.focus.as_ref().is_some_and(|f| f.name == t.name),
            });
        let target = if terminal.is_some() {
            terminal
        } else if shown {
            self.selected_session().map(|s| StreamTarget {
                name: s.session.name.clone(),
                size: self.pane_size(),
                scrollback: self.stream_scrollback(&s.session.name),
                live: s.is_live(),
                attached: s.attached,
                focused: self
                    .focus
                    .as_ref()
                    .is_some_and(|f| f.name == s.session.name),
            })
        } else {
            None
        };
        if target != self.stream {
            self.stream = target.clone();
            cmds.push(Cmd::StreamPane(target));
        }
    }
}

fn flash_time(level: Level) -> TimeDelta {
    match level {
        Level::Info => TimeDelta::seconds(4),
        Level::Warn => TimeDelta::seconds(6),
        Level::Error => TimeDelta::seconds(8),
    }
}

/// The message after `s` selected a sort mode.
fn sort_text(sort: TreeSort) -> &'static str {
    match sort {
        TreeSort::Default => "Sort mode: default.",
        TreeSort::Priority => "Sort mode: priority.",
        TreeSort::Updated => "Sort mode: updated. The newest change is first.",
        TreeSort::Created => "Sort mode: created. The newest bead is first.",
    }
}

/// The digit of `Alt-0` to `Alt-9`.
fn number_key(key: &KeyEvent) -> Option<usize> {
    if key.modifiers != KeyModifiers::ALT {
        return None;
    }
    match key.code {
        KeyCode::Char(c) => c.to_digit(10).and_then(|d| usize::try_from(d).ok()),
        _ => None,
    }
}

/// Applies one message to the state and returns the commands to run.
pub fn update(app: &mut App, msg: Msg) -> Vec<Cmd> {
    let mut cmds = Vec::new();
    let mut changed = true;
    // An input for the history of the last pane (9.12). A mouse event or a
    // paste is an input only when its handler changes something.
    let mut input = matches!(&msg, Msg::Key(key)
        if key.kind != KeyEventKind::Release && !matches!(key.code, KeyCode::Modifier(_)));
    // The main loop draws before it waits for a key or a tick, so the open
    // summary was on the screen.
    if matches!(&msg, Msg::Key(_) | Msg::Tick(_)) {
        app.record_run_visit(&mut cmds);
    }
    let next = matches!(msg, Msg::ReadyLoaded(_));
    let picks = app.shown_picks();
    match msg {
        Msg::Key(key) if matches!(key.code, KeyCode::Modifier(_)) => changed = app.on_modifier(key),
        Msg::Key(key) => changed = app.on_key(key, &mut cmds),
        Msg::FocusLost => changed = app.on_focus_lost(),
        Msg::Mouse(mouse) => {
            let hints = app.end_lost_alt(mouse.modifiers);
            let handled = app.on_mouse(mouse, &mut cmds);
            input = handled && mouse.kind != MouseEventKind::Moved;
            changed = handled || hints;
        }
        Msg::EdgeScroll => changed = app.edge_scroll(),
        Msg::Paste(text) => input = app.on_paste(text, &mut cmds),
        Msg::Resize(w, h) => {
            app.screen = Rect::new(0, 0, w, h);
            app.selection = None;
        }
        Msg::Animate => {
            app.animation = app.animation.wrapping_add(1);
            changed = app.animates();
        }
        Msg::Tick(now) => {
            let rows = app.rows();
            let ages = |app: &App| {
                (
                    app.age_label(),
                    app.last_updates(&rows),
                    app.project_ages(),
                    app.deployment_times(),
                )
            };
            let before = ages(app);
            let new_day = app.activity_selected()
                && app.local_day() != now.with_timezone(&app.local_offset).date_naive();
            app.clock = now;
            app.save_ui_state(false, &mut cmds);
            let expired = app.expire_flash();
            changed = new_day || expired || ages(app) != before;
        }
        Msg::BeadsLoaded(result) => {
            app.used_reload(result.is_ok());
            app.on_beads(result);
            app.check_run(&mut cmds);
        }
        Msg::BeadsChanged(changes) => app.on_bead_changes(changes),
        Msg::DetailLoaded(id, result) => app.on_detail(id, result),
        Msg::Sessions(list) => {
            app.on_sessions(list, &mut cmds);
            app.prune_diffs();
        }
        Msg::RootState(state) => app.root_state = state,
        Msg::RootPull(offer) => app.on_root_pull(offer, &mut cmds),
        Msg::SummaryLoaded(result) => app.on_summary(result),
        Msg::AgentStarted { view, warnings } => app.on_started(*view, warnings),
        Msg::ModelsLoaded { agent, result } => app.on_models(&agent, result),
        Msg::Outlook { bead, stage, found } => app.on_outlook(&bead, &stage, found),
        Msg::History(event) => app.on_history(*event),
        Msg::Queue(event) => app.on_queue(*event),
        Msg::Course(event) => app.on_course(*event, &mut cmds),
        Msg::Start(event) => app.on_start_event(*event, &mut cmds),
        Msg::Runs(event) => app.on_runs(*event),
        Msg::AgentFailed { bead, error } => app.on_start_failed(vec![(bead, error)]),
        Msg::AgentsFailed { failures } => app.on_start_failed(failures),
        Msg::ReadyLoaded(result) => app.on_ready(result, &mut cmds),
        Msg::BeadActionDone(action, result) => app.on_bead_action(&action, result, &mut cmds),
        Msg::BeadCreated(bead, result) => app.on_bead_created(bead, result, &mut cmds),
        Msg::Delegate(request, msg) => app.on_delegate_msg(request, msg, &mut cmds),
        Msg::RunNeedsAttention(run) => app.on_run_needs_attention(&run),
        Msg::ActionDone(text) => app.flash(Level::Info, text),
        Msg::ActionUsed(feature, text) => {
            app.flash(Level::Info, text);
            app.used(feature);
        }
        Msg::ActionFailed(text) => app.flash(Level::Error, text),
        Msg::EditorClosed { target, result } => app.on_editor_closed(target, result),
        Msg::WorktreeRemoved { name, result } => app.on_worktree_removed(&name, result),
        Msg::PaneFrame {
            name,
            scrollback,
            text,
            cursor,
            alternate,
            history,
            mouse,
        } => {
            let current = app
                .stream
                .as_ref()
                .is_some_and(|t| t.name == name && t.scrollback == scrollback);
            if current {
                app.pane_errors.remove(&name);
                // An alternate screen has no history: go to the live end.
                if alternate {
                    app.agent_scroll = 0;
                }
                let frame = PaneView::new(text, cursor, alternate, scrollback, history, mouse);
                app.frames.insert(name, frame);
            }
        }
        Msg::PaneError { name, error } => {
            app.pane_errors.insert(name, error);
        }
        Msg::InputFailed { name, error } => {
            app.flash(
                Level::Error,
                format!("Cannot send the keys to {name}: {error}"),
            );
        }
        Msg::Notice(text) => app.notice(Level::Warn, text),
        Msg::Folders(result) => app.on_folders(result),
        Msg::TerminalDirs { dirs, error } => app.open_terminal_menu(dirs, error),
        Msg::Terminals(list) => app.on_terminals(list, &mut cmds),
        Msg::TerminalStarted(view) => app.on_terminal_started(view, &mut cmds),
        Msg::PrBases {
            bead,
            name,
            branch,
            result,
        } => {
            let menu = PrMenu {
                bead,
                name,
                branch,
                bases: Vec::new(),
            };
            app.open_pr_menu(menu, result);
        }
        Msg::PullRequestDone {
            bead,
            branch,
            result,
        } => app.on_pull_request(&bead, &branch, result),
        Msg::PromotionDone { name, result } => app.on_promotion(&name, result),
        Msg::PullRequests { scope, result } => {
            app.on_prs(scope, result);
            app.prune_diffs();
        }
        Msg::MergedPrs { scope, result } => app.on_merged_prs(scope, result),
        Msg::Deployments(result) => {
            // The status bar shows an error one time.
            if let Some(text) = app.deployments.on_result(result, app.clock) {
                app.notice(Level::Error, text);
            }
        }
        Msg::CustomEnvironments(result) => app.deployments.on_custom_environments(result),
        Msg::EnvironmentDeployments {
            environment,
            result,
        } => {
            let state = &mut app.deployments;
            if let Some(text) = state.on_environment_result(&environment, result, app.clock) {
                app.notice(Level::Error, text);
            }
        }
        Msg::DiffLoaded {
            target,
            head,
            result,
        } => app.on_diff_loaded(&target, &head, result),
        Msg::DiffRendered {
            target,
            head,
            width,
            result,
        } => app.on_diff_rendered(&target, &head, width, result),
        Msg::DecisionsLoaded(result) => app.on_decisions_loaded(result),
        Msg::DecisionDone { feature, result } => app.on_decision_done(feature, result, &mut cmds),
        Msg::Capacity(report) => app.on_capacity(*report),
        Msg::CapacityRefreshed => app.on_capacity_refreshed(),
    }
    if let Some((filter, shown)) = picks {
        app.drop_hidden_picks(&filter, &shown);
    }
    app.sync_dialog_picks();
    app.expect_uses(&cmds, next);
    app.used_recommendation();
    app.sync(&mut cmds);
    app.sync_recent(input);
    app.dirty |= changed;
    cmds
}

mod actions;
mod activity;
mod capacity;
mod course;
mod decisions;
mod delegate;
mod deployments;
mod diff;
mod form;
mod history;
mod paths;
mod promote;
mod prs;
mod queue;
mod recent;
mod rename;
mod root_lock;
mod runs;
mod start;
mod task;
mod terminals;
mod usage;

pub use capacity::CapacityWindow;
pub use delegate::{
    Ask, DelegateCmd, DelegateMsg, DelegateView, DelegateWindow, RunData, RunView, TEXT_MARGIN,
    TEXT_WIDTH, text_columns,
};
pub use diff::{DiffEntry, DiffStatus, DiffTarget, DiffView, RenderedFiles};
pub use form::{BeadForm, FormField, is_newline};
pub use paths::{Check, FolderPicker, PathsWindow};
pub use prs::{GonePr, PR_INTERVAL, PrEntry, PrItem, PrListError};
use prs::{PrSend, not_listed_text};
pub use recent::RecentEntry;
pub use rename::{RenameDialog, RenameTarget};
pub use runs::done_text;
pub use start::{
    CoordinatedField, CoordinatedForm, DeliverForm, MODES, ModelOption, RunsState, StartChoice,
    StartField, StartForm, StartQuestion, StartRow, StartView, Work, WorkflowForm, no_model_text,
};

#[cfg(test)]
mod activity_tests;
#[cfg(test)]
mod capacity_tests;
#[cfg(test)]
mod decision_tests;
#[cfg(test)]
mod deployments_tests;
#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod full_screen_tests;
#[cfg(test)]
mod hidden_tests;
#[cfg(test)]
mod mouse_tests;
#[cfg(test)]
mod pr_tests;
#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod recent_tests;
#[cfg(test)]
mod rename_tests;
#[cfg(test)]
mod task_tests;
#[cfg(test)]
mod terminal_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod usage_tests;
