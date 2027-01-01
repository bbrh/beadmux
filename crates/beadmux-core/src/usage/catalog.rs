//! The features that `bdm` can count, and the things that it cannot count.
//!
//! To add a feature:
//!
//! 1. Add one line to [`Feature`]. The doc comment is the rule: which result
//!    counts as one use, by which routes.
//! 2. Give a new id. An id is in the files of the users, so never change it and
//!    never use it again for another feature. The name can change.
//! 3. Give the availability. Use a condition for something that can be absent
//!    for a full period, for example a program or a setting. Do not use it for
//!    the selected row.
//!
//! An element that only shows has no sign that a person read it. It goes into
//! [`PASSIVE`]. A command goes into [`COMMANDS`].

/// When the operator can use a feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    /// At all times.
    Always,
    /// Only on this condition. The store does not record the condition, so a
    /// zero can also mean that the feature was not available.
    When(&'static str),
}

/// If an action, for example a command or a key, counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// The action can give a use of these features. The options and the result
    /// of the action select them.
    Counts(&'static [Feature]),
    /// The action never counts, for this reason.
    NotCounted(&'static str),
}

/// An element of `bdm` that has no counter. It is not a [`Feature`], so no code
/// can count it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Passive {
    /// The stable id. It is different from each id of a feature.
    pub id: &'static str,
    /// The name for the operator.
    pub name: &'static str,
    /// Why `bdm` cannot measure it.
    pub reason: &'static str,
}

/// The policy of one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandPolicy {
    /// The names of the command and its subcommands, with one space between
    /// them, for example `queue add`. Empty: `bdm` without a command.
    pub command: &'static str,
    /// If it counts.
    pub policy: Policy,
}

const ALWAYS: Availability = Availability::Always;
const TMUX: Availability = Availability::When("tmux is installed");
const GH: Availability = Availability::When("gh is installed and has a login");
const WIDE: Availability = Availability::When("the terminal has 100 columns or more");
const PATHS: Availability = Availability::When("a bead of the work has expected paths");
const VERCEL: Availability =
    Availability::When("the project has a link to Vercel, and ui.deployments is not off");
const HISTORY: Availability = Availability::When("history.enabled is true");
const DELEGATE: Availability =
    Availability::When("tmux is installed, and delegate.enabled is not false");

const PROFILES: Availability =
    Availability::When("tmux is installed, and the global configuration file has a profile");
const LISTS: Availability =
    Availability::When("the global configuration file has a list of profiles for a type of task");
const RECOMMENDS: Availability = Availability::When(
    "the global configuration file has a list of profiles, and routing.mode is \"recommend\"",
);
const ROUTES: Availability = Availability::When(
    "tmux is installed, delegate.enabled is not false, and the global configuration file has a \
     list of profiles",
);

macro_rules! features {
    ($($(#[doc = $rule:literal])+ $feature:ident($id:literal, $name:literal, $when:expr),)+) => {
        /// An action of the operator that `bdm` can count. Equivalent keys,
        /// mouse actions, menus and commands give the same feature. An action
        /// counts one time when it takes effect, also for some beads. A
        /// cancelled or refused action does not count.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Feature {
            $($(#[doc = $rule])+ $feature,)+
        }

        impl Feature {
            /// All features.
            pub const ALL: &'static [Self] = &[$(Self::$feature,)+];

            /// The stable id: it is the key in the usage file.
            pub const fn id(self) -> &'static str {
                match self {
                    $(Self::$feature => $id,)+
                }
            }

            /// The name for the operator. It names no key.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$feature => $name,)+
                }
            }

            /// When the operator can use the feature.
            pub const fn availability(self) -> Availability {
                match self {
                    $(Self::$feature => $when,)+
                }
            }
        }
    };
}

features! {
    // The screen.
    /// The TUI opens. One use for each run of `bdm` without a command.
    ScreenOpen("screen.open", "Open the bdm screen", ALWAYS),
    /// The help opens.
    ScreenHelp("screen.help", "Show the help", ALWAYS),
    /// The operator loads the beads, the pull requests and the deployments again. It counts when
    /// the beads come.
    ScreenReload("screen.reload", "Load the data again", ALWAYS),
    /// The right panel changes between Details and Agent, by key or by tab.
    ScreenPanelView("screen.panel-view", "Change the view of the right panel", ALWAYS),
    /// The full-screen mode starts. Its end does not count.
    ScreenFull("screen.full", "Show one panel on the full screen", WIDE),
    /// The width of the tree panel changes. A drag is one use, and each step of a key also.
    ScreenPanelWidth("screen.panel-width", "Change the width of the tree panel", WIDE),
    /// A selection with the mouse goes to the clipboard.
    ScreenCopyText("screen.copy-text", "Copy text with the mouse", Availability::When("ui.mouse is true")),

    // The tree.
    /// The operator sets a new filter that is not empty. The letters do not count.
    TreeFilter("tree.filter", "Filter the tree", ALWAYS),
    /// The closed beads show or hide.
    TreeClosed("tree.closed", "Show or hide the closed beads", ALWAYS),
    /// The tree shows only the beads with an agent, or all beads again.
    TreeWithAgent("tree.with-agent", "Show only the beads with an agent", ALWAYS),
    /// The sort mode changes.
    TreeSort("tree.sort", "Change the order of the beads", ALWAYS),
    /// One bead collapses or expands, by key or by its arrow.
    TreeExpand("tree.expand", "Collapse or expand a bead", ALWAYS),
    /// All beads collapse or expand.
    TreeExpandAll("tree.expand-all", "Collapse or expand all beads", ALWAYS),
    /// A number key selects the project root or a root bead.
    TreeNumberKeys("tree.number-keys", "Go to a root bead by its number", ALWAYS),
    /// The selection goes to an agent that waits for the operator.
    TreeWaitingAgent("tree.waiting-agent", "Go to an agent that waits", TMUX),
    /// The selection goes to another agent of the same bead.
    TreeNextAgent("tree.next-agent", "Go to another agent of the bead", TMUX),
    /// The selection goes back to the last agent, terminal or panel. A focus that goes with it does
    /// not count.
    TreeLastPane("tree.last-pane", "Go back to the last pane", ALWAYS),

    // The beads.
    /// The first bead goes into the picked beads. More picks do not count until no bead is picked.
    BeadPick("bead.pick", "Pick beads for one action", ALWAYS),
    /// A claim of the operator is complete. The claim of an agent start does not count.
    BeadClaim("bead.claim", "Claim beads", ALWAYS),
    /// The status menu changes the status.
    BeadStatus("bead.status", "Change the status of beads", ALWAYS),
    /// The operator closes beads.
    BeadClose("bead.close", "Close beads", ALWAYS),
    /// The operator opens closed beads again.
    BeadReopen("bead.reopen", "Reopen beads", ALWAYS),
    /// The form creates a bead.
    BeadCreate("bead.create", "Create a bead", ALWAYS),
    /// The form saves a change of a bead.
    BeadEdit("bead.edit", "Edit a bead", ALWAYS),
    /// The editor gives a changed text back to the form.
    BeadEditor("bead.editor", "Write a bead text in the editor", ALWAYS),
    /// The promotion stage, the feature branch or the expected paths of a bead change: `bdm set`
    /// with an option, or a save of the form with such a value, also for a new bead. The create or
    /// the edit counts also.
    BeadPromotion("bead.promotion", "Set the promotion or the paths of a bead", ALWAYS),
    /// The ids go to the clipboard.
    BeadCopyId("bead.copy-id", "Copy bead ids", ALWAYS),

    // The agents.
    /// An agent starts on beads in a worktree, from the start window or with `bdm start <bead>`.
    AgentStart("agent.start", "Start an agent on a bead", TMUX),
    /// An agent starts on beads without a worktree, by each route.
    AgentStartInRoot("agent.start-in-root", "Start an agent on a bead in the project root", TMUX),
    /// An agent starts on the next ready bead that `bdm` selects, with or without a worktree.
    AgentStartNext("agent.start-next", "Start an agent on the next ready bead", TMUX),
    /// A project session starts.
    AgentStartProject("agent.start-project", "Start a project session", TMUX),
    /// An agent, also a review agent, starts with the values of a named profile, from the start
    /// window or with `bdm start --profile`. The start counts also. A profile does not count after
    /// the operator changed one of its values in the window.
    AgentStartProfile("agent.start-profile", "Start an agent with a profile", PROFILES),
    /// `bdm recommend` gives its answer, or the start window shows the first answer for a task that
    /// the operator selects. This is one use for each window. A hold is also an answer.
    RoutingRecommend("routing.recommend", "Get a recommendation of a profile", LISTS),
    /// The operator puts the recommended profile into the start window. The start does not matter.
    RoutingAccept("routing.accept", "Use the recommended profile", RECOMMENDS),
    /// A review agent starts on a pull request.
    ReviewPullRequest("review.pull-request", "Review a pull request", TMUX),
    /// A review agent starts on a branch without a pull request.
    ReviewBranch("review.branch", "Review a branch", TMUX),
    /// The agents that `bdm ls` lists. The tree of the TUI does not count.
    SessionList("session.list", "List the agent sessions", ALWAYS),
    /// The operator gives the keys to an agent or a terminal. The keys that it gets, and the focus
    /// that a new terminal gets, do not count.
    SessionFocus("session.focus", "Focus an agent or a terminal", TMUX),
    /// The terminal of the operator goes to `tmux attach`. The TUI counts it at the detach.
    SessionAttach("session.attach", "Attach to an agent or a terminal", TMUX),
    /// A prompt goes to an idle agent with `bdm send`.
    SessionSend("session.send", "Send a prompt from a file", TMUX),
    /// `bdm wait`, or `bdm send --wait`, gets to the end of the wait. The time limit does not count.
    SessionWait("session.wait", "Wait for an agent", TMUX),
    /// `bdm result` prints a result file.
    SessionResult("session.result", "Read the result of a helper session", ALWAYS),
    /// An agent or a terminal stops because the operator asked for it.
    SessionStop("session.stop", "Stop an agent or a terminal", TMUX),
    /// An exited agent starts again, also without its lock.
    SessionResume("session.resume", "Resume an agent", TMUX),
    /// A project session starts or resumes without the lock of the project files, by each route. The
    /// start of a session, or the resume of an exited session, counts also. A live session stops and
    /// resumes only for the unlock, so this is one use.
    SessionUnlock("session.unlock", "Unlock the project files for an agent", TMUX),
    /// The name of an agent or a terminal changes.
    SessionRename("session.rename", "Rename an agent or a terminal", TMUX),
    /// The record of an exited agent goes away, with its worktree if it has one.
    SessionRemove("session.remove", "Remove an exited agent", ALWAYS),
    /// The path goes to the clipboard.
    SessionCopyPath("session.copy-path", "Copy the directory of an agent", ALWAYS),
    /// The changes outside the expected paths show.
    PathsShow("paths.show", "Show the changes outside the expected paths", PATHS),
    /// The operator accepts these changes.
    PathsAccept("paths.accept", "Accept changes outside the expected paths", PATHS),
    /// The operator moves finished work with `bdm promote`. The automatic step does not count.
    WorkPromote("work.promote", "Move finished work to the next stage", Availability::When("a stage or a feature branch applies to the work")),
    /// The operator approves or refuses the pull that an agent asked for.
    RootPull("root.pull", "Answer a request to pull the project root", Availability::When("an agent asks for a pull of the project root")),
    /// A terminal starts in `bdm`.
    TerminalStart("terminal.start", "Start a terminal", TMUX),
    /// A directory opens in a window outside `bdm`.
    TerminalWindow("terminal.window", "Open a window outside bdm", Availability::When("tmux runs around bdm, or ui.terminal_command is set")),

    // The pull requests.
    /// The branch of an agent gets a push and a pull request.
    PullRequestOpen("pull-request.open", "Open a pull request", GH),
    /// `bdm prs` lists the pull requests.
    PullRequestList("pull-request.list", "List the pull requests in a shell", GH),
    /// The scope changes between the own pull requests and those of all authors.
    PullRequestScope("pull-request.scope", "Show the pull requests of all authors", GH),
    /// The rows of the section hide or show.
    PullRequestSection("pull-request.section", "Hide or show the pull requests", GH),
    /// The diff view opens.
    DiffShow("diff.show", "Show a diff", ALWAYS),
    /// The diff view goes to another file.
    DiffFile("diff.file", "Go to another file of a diff", ALWAYS),

    // The panels of the project section.
    /// The Activity panel gets the focus.
    ActivityOpen("activity.open", "Open the Activity panel", ALWAYS),
    /// The panel changes between Today, Yesterday and 7 days.
    ActivityView("activity.view", "Change the view of the Activity panel", ALWAYS),
    /// The panel goes to an earlier or a later period.
    ActivityPeriod("activity.period", "Go to another period of the Activity panel", ALWAYS),
    /// The tree selects the item of the panel.
    ActivitySelect("activity.select", "Go to an item of the Activity panel", ALWAYS),
    /// The Deployments panel gets the focus.
    DeploymentsOpen("deployments.open", "Open the Deployments panel", VERCEL),
    /// The tree selects the bead or the pull request of a deployment.
    DeploymentsSelect("deployments.select", "Go to the bead of a deployment", VERCEL),
    /// The section of an environment closes or opens.
    DeploymentsSection("deployments.section", "Close or open a section of the Deployments panel", VERCEL),
    /// The URL goes to the clipboard.
    DeploymentsCopyUrl("deployments.copy-url", "Copy the URL of a deployment", VERCEL),

    // The decision inbox.
    /// The inbox opens, or a command lists or shows records.
    DecisionsOpen("decisions.open", "Open the decision inbox", ALWAYS),
    /// The operator answers a record with an option or a text.
    DecisionsAnswer("decisions.answer", "Answer a decision", ALWAYS),
    /// The operator defers a record.
    DecisionsDefer("decisions.defer", "Defer a decision", ALWAYS),
    /// The operator ends a deferral.
    DecisionsResume("decisions.resume", "End the deferral of a decision", ALWAYS),
    /// The operator refuses a proposal.
    DecisionsReject("decisions.reject", "Reject the proposal of a decision", ALWAYS),
    /// The operator takes the work over.
    DecisionsTakeOver("decisions.take-over", "Take over the work of a decision", ALWAYS),
    /// The operator closes a question that no longer applies.
    DecisionsWithdraw("decisions.withdraw", "Withdraw a decision", ALWAYS),
    /// The selection goes from the inbox to the bead or the agent of a record.
    DecisionsSource("decisions.source", "Go to the source of a decision", ALWAYS),

    // The conversation history.
    /// The browser opens, or `bdm history list` runs.
    HistoryOpen("history.open", "Browse the conversation history", HISTORY),
    /// A search ends without an error. Its words do not go into the data. The same search with
    /// another filter does not count again.
    HistorySearch("history.search", "Search the conversation history", HISTORY),
    /// The filter by provider, bead or period changes in the browser.
    HistoryFilter("history.filter", "Filter the conversation history", HISTORY),
    /// One conversation opens.
    HistoryShow("history.show", "Read a past conversation", HISTORY),
    /// Entries go to an agent.
    HistoryShare("history.share", "Share a past conversation with an agent", HISTORY),
    /// `bdm history status` runs, also with the history off.
    HistoryStatus("history.status", "Show the setup of the history", ALWAYS),

    // The delegated runs.
    /// The run of the project shows. The start form does not count.
    DelegateShow("delegate.show", "Show a delegated run", DELEGATE),
    /// A plan run starts.
    DelegatePlan("delegate.plan", "Start a plan run", DELEGATE),
    /// An implement run starts.
    DelegateImplement("delegate.implement", "Start an implement run", DELEGATE),
    /// An implement run starts that selects a profile for each bead. The start counts also.
    DelegateRouteWorkers("delegate.route-workers", "Let a run select a profile for each bead", ROUTES),
    /// A deliver run starts.
    DelegateDeliver("delegate.deliver", "Start a deliver run", DELEGATE),
    /// The operator pauses the run.
    DelegatePause("delegate.pause", "Pause a delegated run", DELEGATE),
    /// The operator continues the run.
    DelegateResume("delegate.resume", "Continue a delegated run", DELEGATE),
    /// The operator ends the run.
    DelegateHandoff("delegate.handoff", "End a delegated run", DELEGATE),
    /// The operator takes a bead of the run over.
    DelegateTakeover("delegate.takeover", "Take over a bead of a run", DELEGATE),
    /// The operator releases the branch of a bead that they took over, with `bdm delegate release`.
    DelegateRelease("delegate.release", "Release the branch of a bead that you took over", DELEGATE),
    /// `bdm delegate proposal` shows the proposal of a plan run. The TUI shows it only as a part of
    /// the question before the accept, and this does not count.
    DelegateProposal("delegate.proposal", "Show the proposal of a plan run", DELEGATE),
    /// The accept writes the beads of a plan run.
    DelegateApply("delegate.apply", "Accept the proposal of a plan run", DELEGATE),
    /// The operator refuses the proposal of a deliver run.
    DelegateReject("delegate.reject", "Reject the proposal of a deliver run", DELEGATE),
    /// The run gets a new coordinator.
    DelegateReplaceCoordinator("delegate.replace-coordinator", "Give a run a new coordinator", DELEGATE),
    /// A lost worker starts again.
    DelegateRestart("delegate.restart", "Start a lost worker again", DELEGATE),
    /// The session of a start that did not end becomes the worker.
    DelegateAdopt("delegate.adopt", "Record the worker of a stopped start", DELEGATE),
    /// A step or a claim that did not end gets a clear state.
    DelegateSettle("delegate.settle", "Settle a stopped step of a run", DELEGATE),
    /// The operator does a step of the coordinator, for example `bdm delegate verify`.
    DelegateStep("delegate.step", "Do a step of a run by hand", DELEGATE),

    // The queue. An automatic start of the queue is not an action of the operator.
    /// The Queue panel gets the focus, or `bdm queue list` runs.
    QueueList("queue.list", "Show the queue", ALWAYS),
    /// The operator adds beads, also some picked beads.
    QueueAdd("queue.add", "Add a bead to the queue", ALWAYS),
    /// A bead gets another position.
    QueueMove("queue.move", "Move a bead in the queue", ALWAYS),
    /// The operator removes a bead.
    QueueRemove("queue.remove", "Remove a bead from the queue", ALWAYS),
    /// The operator approves entries.
    QueueApprove("queue.approve", "Approve beads in the queue", ALWAYS),
    /// The queue pauses.
    QueuePause("queue.pause", "Pause the queue", ALWAYS),
    /// The queue continues.
    QueueResume("queue.resume", "Continue the queue", ALWAYS),
    /// The operator goes from an entry of the Queue panel to its bead in the tree.
    QueueSource("queue.source", "Go to the bead of a queue entry", ALWAYS),

    // The machine.
    /// `bdm slots` runs.
    MachineSlots("machine.slots", "Show the agent slots", ALWAYS),
    /// The Capacity window opens, or `bdm capacity` runs.
    MachineCapacity("machine.capacity", "Show the usage limits of Claude Code and Codex", ALWAYS),
    /// The operator runs a command in the slot for heavy commands. Its exit status does not matter.
    MachineHeavy("machine.heavy", "Run a heavy command in the slot", ALWAYS),
    /// `bdm resources` runs.
    MachineResources("machine.resources", "Show the resources of the machine", ALWAYS),
    /// `bdm beads` runs.
    BeadCounts("bead.counts", "Show the number of beads of each status", ALWAYS),
    /// `bdm doctor` runs, also when it finds a problem.
    MachineDoctor("machine.doctor", "Check the setup", ALWAYS),
}

const ONLY_SHOWS: &str = "It only shows. bdm cannot see if a person reads it.";
const AUTOMATIC: &str = "bdm does it without an action of the operator.";

/// The elements without a counter. A report must show them as not measured, and
/// never as a zero.
pub const PASSIVE: &[Passive] = &[
    Passive {
        id: "label.last-change",
        name: "The age of the last change of a bead",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.agent-status",
        name: "The status of the agents in the tree",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.bead-details",
        name: "The details of the selected bead",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.project-summary",
        name: "The project summary",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.pull-requests",
        name: "The pull requests in the tree",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.agent-output",
        name: "The live output of an agent",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.key-hints",
        name: "The key hints and the numbers of the root beads",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.queue-approvals",
        name: "The number of queue entries that wait for an approval",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "label.terminal-title",
        name: "The terminal title",
        reason: ONLY_SHOWS,
    },
    Passive {
        id: "auto.notification",
        name: "The desktop notifications and the bell",
        reason: AUTOMATIC,
    },
    Passive {
        id: "auto.queue-start",
        name: "The starts of the queue",
        reason: AUTOMATIC,
    },
    Passive {
        id: "auto.promotion",
        name: "The promotion at the end of an agent, and its evaluator",
        reason: AUTOMATIC,
    },
    Passive {
        id: "auto.sandbox",
        name: "The sandbox and the lock of the project files",
        reason: AUTOMATIC,
    },
];

/// The command of the action counts itself.
const ACTION: Policy = Policy::NotCounted("It runs another command, which counts.");
const INTERNAL: Policy = Policy::NotCounted("Only bdm or an agent runs this internal command.");
const FOR_AGENTS: Policy = Policy::NotCounted("Only the agent that asks runs this command.");
const STEP: Policy = Policy::Counts(&[Feature::DelegateStep]);

macro_rules! commands {
    ($($command:literal => $policy:expr,)+) => {
        /// The policy of each command, also of the hidden commands. A command
        /// of an agent, a script or a probe never counts, also when its policy
        /// has features.
        pub const COMMANDS: &[CommandPolicy] =
            &[$(CommandPolicy { command: $command, policy: $policy },)+];
    };
}

commands! {
    "" => Policy::Counts(&[Feature::ScreenOpen]),
    "start" => Policy::Counts(&[
        Feature::AgentStart,
        Feature::AgentStartInRoot,
        Feature::AgentStartNext,
        Feature::AgentStartProject,
        Feature::AgentStartProfile,
        Feature::SessionUnlock,
    ]),
    "review" => Policy::Counts(&[Feature::ReviewPullRequest, Feature::ReviewBranch]),
    "ls" => Policy::Counts(&[Feature::SessionList]),
    "attach" => Policy::Counts(&[Feature::SessionAttach]),
    "wait" => Policy::Counts(&[Feature::SessionWait]),
    "result" => Policy::Counts(&[Feature::SessionResult]),
    "send" => Policy::Counts(&[Feature::SessionSend, Feature::SessionWait]),
    "stop" => Policy::Counts(&[Feature::SessionStop]),
    "resume" => Policy::Counts(&[Feature::SessionResume, Feature::SessionUnlock]),
    "remove" => Policy::Counts(&[Feature::SessionRemove]),
    "pr" => Policy::Counts(&[Feature::PullRequestOpen]),
    "set" => Policy::Counts(&[Feature::BeadPromotion]),
    "paths" => Policy::Counts(&[Feature::PathsShow, Feature::PathsAccept]),
    "promote" => Policy::Counts(&[Feature::WorkPromote]),
    "prs" => Policy::Counts(&[Feature::PullRequestList]),
    "pull-root" => Policy::NotCounted(
        "The agent of a project session asks with it. The answer of the operator counts.",
    ),
    "decisions" => Policy::Counts(&[Feature::DecisionsOpen]),
    "decisions list" => Policy::Counts(&[Feature::DecisionsOpen]),
    "decisions show" => Policy::Counts(&[Feature::DecisionsOpen]),
    "decisions ask" => FOR_AGENTS,
    "decisions answer" => Policy::Counts(&[Feature::DecisionsAnswer]),
    "decisions defer" => Policy::Counts(&[Feature::DecisionsDefer]),
    "decisions resume" => Policy::Counts(&[Feature::DecisionsResume]),
    "decisions reject" => Policy::Counts(&[Feature::DecisionsReject]),
    "decisions take-over" => Policy::Counts(&[Feature::DecisionsTakeOver]),
    "decisions deliver" => FOR_AGENTS,
    "decisions withdraw" => Policy::Counts(&[Feature::DecisionsWithdraw]),
    "history" => Policy::NotCounted("It only groups its subcommands."),
    "history status" => Policy::Counts(&[Feature::HistoryStatus]),
    "history list" => Policy::Counts(&[Feature::HistoryOpen]),
    "history search" => Policy::Counts(&[Feature::HistorySearch]),
    "history show" => Policy::Counts(&[Feature::HistoryShow]),
    "history share" => Policy::Counts(&[Feature::HistoryShare]),
    "doctor" => Policy::Counts(&[Feature::MachineDoctor]),
    "course" => Policy::NotCounted("It only groups its subcommands."),
    "course list" => Policy::NotCounted("It only reads the library."),
    "course preview" => Policy::NotCounted("It only checks a definition."),
    "course start" => Policy::NotCounted("Courses have no counter yet."),
    "course status" => Policy::NotCounted("It only reads a voyage."),
    "course summary" => Policy::NotCounted("It only reads voyages."),
    "course history" => Policy::NotCounted("It only reads voyages."),
    "course pause" => Policy::NotCounted("Courses have no counter yet."),
    "course resume" => Policy::NotCounted("Courses have no counter yet."),
    "course retry" => Policy::NotCounted("Courses have no counter yet."),
    "course answer" => Policy::NotCounted("Courses have no counter yet."),
    "course take-over" => Policy::NotCounted("Courses have no counter yet."),
    "course drive" => INTERNAL,
    "workflow" => Policy::NotCounted("It only groups its subcommands."),
    "workflow list" => Policy::NotCounted("It only reads workflows."),
    "workflow show" => Policy::NotCounted("It only reads a workflow."),
    "run" => Policy::NotCounted("It only groups its subcommands."),
    "run list" => Policy::NotCounted("It only reads runs."),
    "run status" => Policy::NotCounted("It only reads a run."),
    "run answer" => ACTION,
    "run approve" => ACTION,
    "run pause" => ACTION,
    "run resume" => ACTION,
    "run retry" => ACTION,
    "run recover" => ACTION,
    "run take-over" => ACTION,
    "run remove" => ACTION,
    "run attention" => Policy::NotCounted("It only reads runs."),
    "run summary" => Policy::NotCounted("It only reads runs."),
    "delegate" => Policy::NotCounted("It only groups its subcommands."),
    "delegate plan" => Policy::Counts(&[Feature::DelegatePlan]),
    "delegate implement" => Policy::Counts(&[
        Feature::DelegateImplement,
        Feature::DelegateRouteWorkers,
    ]),
    "delegate deliver" => Policy::Counts(&[Feature::DelegateDeliver]),
    "delegate status" => Policy::Counts(&[Feature::DelegateShow]),
    "delegate pause" => Policy::Counts(&[Feature::DelegatePause]),
    "delegate resume" => Policy::Counts(&[Feature::DelegateResume]),
    "delegate recover" => Policy::Counts(&[Feature::DelegateShow]),
    "delegate replace-coordinator" => Policy::Counts(&[Feature::DelegateReplaceCoordinator]),
    "delegate restart" => Policy::Counts(&[Feature::DelegateRestart]),
    "delegate adopt" => Policy::Counts(&[Feature::DelegateAdopt]),
    "delegate settle" => Policy::Counts(&[Feature::DelegateSettle]),
    "delegate takeover" => Policy::Counts(&[Feature::DelegateTakeover]),
    "delegate release" => Policy::Counts(&[Feature::DelegateRelease]),
    "delegate handoff" => Policy::Counts(&[Feature::DelegateHandoff]),
    "delegate proposal" => Policy::Counts(&[Feature::DelegateProposal]),
    "delegate apply" => Policy::Counts(&[Feature::DelegateApply]),
    "delegate reject" => Policy::Counts(&[Feature::DelegateReject]),
    "delegate propose" => STEP,
    "delegate dispatch" => STEP,
    "delegate verify" => STEP,
    "delegate retry" => STEP,
    "delegate escalate" => STEP,
    "delegate integrate" => STEP,
    "delegate review" => STEP,
    "delegate findings" => Policy::NotCounted("It only groups its subcommands."),
    "delegate findings add" => STEP,
    "delegate findings fixed" => STEP,
    "delegate findings dismiss" => STEP,
    "delegate findings dispute" => STEP,
    "delegate fix" => STEP,
    "delegate check" => STEP,
    "delegate summary" => STEP,
    "delegate publish" => STEP,
    "queue" => Policy::NotCounted("It only groups its subcommands."),
    "queue list" => Policy::Counts(&[Feature::QueueList]),
    "queue add" => Policy::Counts(&[Feature::QueueAdd]),
    "queue move" => Policy::Counts(&[Feature::QueueMove]),
    "queue remove" => Policy::Counts(&[Feature::QueueRemove]),
    "queue approve" => Policy::Counts(&[Feature::QueueApprove]),
    "queue start" => Policy::Counts(&[Feature::QueueApprove]),
    "queue pause" => Policy::Counts(&[Feature::QueuePause]),
    "queue resume" => Policy::Counts(&[Feature::QueueResume]),
    "slots" => Policy::Counts(&[Feature::MachineSlots]),
    "capacity" => Policy::Counts(&[Feature::MachineCapacity]),
    "recommend" => Policy::Counts(&[Feature::RoutingRecommend]),
    "heavy" => Policy::Counts(&[Feature::MachineHeavy]),
    "resources" => Policy::Counts(&[Feature::MachineResources]),
    "beads" => Policy::Counts(&[Feature::BeadCounts]),
    "usage" => Policy::NotCounted("The report about the counts does not change them."),
    "usage reset" => Policy::NotCounted("A use after the reset would measure the day again."),
    "hook" => INTERNAL,
    "status-line" => Policy::NotCounted("Claude Code runs it for its status line."),
    "agent-exec" => INTERNAL,
    "run-checks" => INTERNAL,
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::usage::store::is_feature_id;

    #[test]
    fn each_id_and_each_name_is_unique_and_valid() {
        let features = Feature::ALL.iter().map(|f| (f.id(), f.name()));
        let entries: Vec<_> = features
            .chain(PASSIVE.iter().map(|p| (p.id, p.name)))
            .collect();
        let ids: HashSet<_> = entries.iter().map(|(id, _)| id).collect();
        let names: HashSet<_> = entries.iter().map(|(_, name)| name).collect();
        assert_eq!(ids.len(), entries.len(), "an id is there two times");
        assert_eq!(names.len(), entries.len(), "a name is there two times");
        for (id, name) in entries {
            assert!(is_feature_id(id), "{id}");
            assert!(!name.is_empty(), "{id}");
        }
    }

    #[test]
    fn each_condition_and_each_reason_has_a_text() {
        for feature in Feature::ALL {
            if let Availability::When(condition) = feature.availability() {
                assert!(!condition.is_empty(), "{}", feature.id());
            }
        }
        assert!(PASSIVE.iter().all(|passive| !passive.reason.is_empty()));
        let mut commands = HashSet::new();
        for CommandPolicy { command, policy } in COMMANDS {
            assert!(commands.insert(command), "`{command}` is there two times");
            match policy {
                Policy::Counts(features) => assert!(!features.is_empty(), "{command}"),
                Policy::NotCounted(reason) => assert!(!reason.is_empty(), "{command}"),
            }
        }
    }
}
