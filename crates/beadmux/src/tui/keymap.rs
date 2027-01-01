//! The key bindings, for the help overlay and the status bar hints.

/// The help key of the focus exit key. The help shows the configured key
/// (`ui.focus_exit_key`) in its place.
pub const EXIT_KEY: &str = "{exit}";

/// The help key of the full-screen key. The help and the status bar show
/// the configured key (`ui.full_screen_key`) in its place.
pub const FULL_SCREEN_KEY: &str = "{full}";

/// The hint of the full-screen key while the screen shows the two panels.
pub const FULL_SCREEN_HINT: (&str, &str) = (FULL_SCREEN_KEY, "full screen");

/// The hint of the full-screen key in the full-screen mode.
pub const TWO_PANELS_HINT: (&str, &str) = (FULL_SCREEN_KEY, "two panels");

/// The condition of a key in the help. The help grays out a key when its
/// condition is false: then the key does nothing now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// The key works on each row.
    Always,
    /// A bead row is selected.
    Bead,
    /// A bead row is selected, and the bead is not closed. With picked
    /// beads: one of them is not closed.
    OpenBead,
    /// A bead row is selected, and the bead is closed. With picked beads:
    /// one of them is closed.
    ClosedBead,
    /// A bead row is selected, or some beads are picked.
    BeadOrPicked,
    /// The row of a bead is selected, and not a row below it.
    BeadRow,
    /// Some beads are picked.
    Picked,
    /// tmux runs, and a bead or a row of the project section is selected.
    Start,
    /// As `Start`, and no bead is picked.
    StartWindow,
    /// tmux runs, and one of the picked beads has no live agent.
    StartPicked,
    /// tmux runs.
    Tmux,
    /// tmux runs, and the selected row is a terminal or has a live agent.
    Pane,
    /// tmux runs, and the selected row has an exited agent.
    Exited,
    /// tmux runs, and the selected row has a locked or an exited project
    /// session.
    Unlock,
    /// An agent asks for a pull of the project root.
    RootPull,
    /// The selected row has an agent with a worktree, and no pull request
    /// job of its branch runs.
    PullRequest,
    /// The selected row has two or more agents.
    TwoAgents,
    /// An agent waits for input.
    Waiting,
    /// The right panel has two views, or the screen shows one panel.
    Views,
    /// The screen shows the tree panel and the right panel side by side.
    Wide,
    /// The screen has the width for the two panels.
    FullScreen,
    /// The tree panel shows the pull request section.
    PrList,
    /// A row of the pull request section is selected.
    PrSection,
    /// A pull request row is selected, tmux is available, and no bead is
    /// picked.
    Review,
    /// `Alt-Tab` can go back to a live agent, a terminal, Activity, Queue
    /// or Deployments.
    LastPane,
    /// tmux runs, and the selected row is a terminal or has an agent.
    Rename,
    /// The selected row has an agent with expected paths.
    Paths,
    /// The diff view is open, or the selected row is an open pull request
    /// or has an agent with a worktree.
    Diff,
    /// The diff view is open.
    DiffOpen,
    Activity,
    ActivityRow,
    ActivityFocus,
    /// The Queue row is selected, without the focus on the panel.
    QueueRow,
    /// The Queue panel has the focus.
    QueueFocus,
    /// The Deployments row is selected, without the focus on the panel.
    DeploymentsRow,
    /// The Deployments panel has the focus.
    DeploymentsFocus,
    /// As `DeploymentsFocus`, with the highlight on a heading.
    DeploymentsHeading,
    /// As `DeploymentsFocus`, with the highlight on a deployment.
    DeploymentsItem,
}

/// One row of the help: the keys, the action and the condition.
pub type HelpRow = (&'static str, &'static str, When);

/// The groups of the help overlay: a title and the rows.
pub const HELP: &[(&str, &[HelpRow])] = &[
    (
        "Move",
        &[
            ("j k  ↓ ↑", "Move the selection", When::Always),
            ("J K  ⇧↓ ⇧↑", "Move the selection 13 rows", When::Always),
            (
                "g G",
                "Go to the project root or to the last bead",
                When::Always,
            ),
            ("⌥0", "Go to the project root", When::Always),
            (
                "⌥1-⌥9",
                "Go to a root bead in progress, then a closed one",
                When::Always,
            ),
            ("h l  ← →", "Collapse or expand a bead", When::Bead),
            ("H L  ⇧← ⇧→", "Collapse or expand all beads", When::Always),
            ("n N", "Next or previous agent that waits", When::Waiting),
            ("[ ]", "Previous or next agent of the bead", When::TwoAgents),
            (
                "⌥tab",
                "Go back to the last agent, terminal, Activity, Queue or Deployments",
                When::LastPane,
            ),
        ],
    ),
    (
        "View",
        &[
            ("/", "Filter the tree by id and title", When::Always),
            ("a", "Show or hide closed beads", When::Always),
            ("A", "Show only beads with an agent", When::Always),
            (
                "s",
                "Sort the beads: default, priority, updated, created",
                When::Always,
            ),
            ("tab", "Change the panel view", When::Views),
            ("< >", "Make the tree panel narrower or wider", When::Wide),
            (
                FULL_SCREEN_KEY,
                "Show only the active panel, or the two panels again",
                When::FullScreen,
            ),
            (
                "PgUp PgDn",
                "Scroll the right panel a few lines",
                When::Always,
            ),
            ("^u ^d", "Scroll the right panel a half page", When::Always),
            (
                "d",
                "Show the diff of the pull request or of the agent branch",
                When::Diff,
            ),
            (
                "i",
                "Open the decision inbox: the questions for the operator",
                When::Always,
            ),
            (
                "Q",
                "Go to the queue: the beads that bdm starts next",
                When::Always,
            ),
            (
                "%",
                "Show the usage limits of Claude Code and Codex",
                When::Always,
            ),
        ],
    ),
    (
        "Diff view",
        &[
            ("j k  ↓ ↑", "Scroll the diff one line", When::DiffOpen),
            (
                "g G",
                "Go to the start or to the end of the diff",
                When::DiffOpen,
            ),
            ("[ ]", "Previous or next file", When::DiffOpen),
            ("d  esc", "Close the diff", When::DiffOpen),
        ],
    ),
    (
        "Activity",
        &[
            ("⏎", "Give the focus to Activity", When::ActivityRow),
            (
                "j k  ↓ ↑",
                "Go to the next or previous item",
                When::ActivityFocus,
            ),
            ("⏎", "Select the item in the tree", When::ActivityFocus),
            ("v", "Show Today, Yesterday or 7 days", When::Activity),
            (
                "[ ]",
                "Go back or forward one day or one week",
                When::Activity,
            ),
            ("esc", "Go back to the tree", When::ActivityFocus),
            (EXIT_KEY, "Go back to the tree", When::ActivityFocus),
        ],
    ),
    (
        "Queue",
        &[
            ("⏎", "Give the focus to the queue", When::QueueRow),
            ("j k  ↓ ↑", "Select an entry", When::QueueFocus),
            (
                "g G",
                "Select the first or the last entry",
                When::QueueFocus,
            ),
            (
                "+",
                "Add the picked beads, or the bead selected before",
                When::QueueFocus,
            ),
            (
                "a",
                "Approve the entry of an agent, with its agent and stage",
                When::QueueFocus,
            ),
            (
                "J K  ⇧↓ ⇧↑",
                "Move the entry one place down or up",
                When::QueueFocus,
            ),
            (
                "x",
                "Remove the entry after a confirmation",
                When::QueueFocus,
            ),
            ("p", "Pause or continue the queue", When::QueueFocus),
            ("P", "Pause or continue the entry", When::QueueFocus),
            ("⏎", "Select the bead in the tree", When::QueueFocus),
            ("R", "Count the agent slots again", When::QueueFocus),
            (
                "Q  esc",
                "Go back to the row before Q, or to the tree",
                When::QueueFocus,
            ),
            (EXIT_KEY, "The same as esc", When::QueueFocus),
        ],
    ),
    (
        "Deployments",
        &[
            ("⏎", "Give the focus to Deployments", When::DeploymentsRow),
            (
                "j k  ↓ ↑",
                "Go to the next or previous deployment or heading",
                When::DeploymentsFocus,
            ),
            (
                "h l  space",
                "Close or open the section of an environment",
                When::DeploymentsFocus,
            ),
            (
                "⏎",
                "Open or close the section of the heading",
                When::DeploymentsHeading,
            ),
            (
                "⏎",
                "Select the bead or the pull request of the deployment",
                When::DeploymentsItem,
            ),
            (
                "y",
                "Copy the URL: in Preview, the URL of the branch",
                When::DeploymentsItem,
            ),
            ("Y", "Copy the URL of the deployment", When::DeploymentsItem),
            ("esc", "Go back to the tree", When::DeploymentsFocus),
            (EXIT_KEY, "Go back to the tree", When::DeploymentsFocus),
        ],
    ),
    (
        "Agents",
        &[
            (
                "t",
                "Start an agent in a worktree, a workflow or a terminal",
                When::StartWindow,
            ),
            ("t", "Start an agent on each picked bead", When::StartPicked),
            (
                "w",
                "Start an agent on the bead in the project root",
                When::Start,
            ),
            ("S", "Start an agent on the next ready bead", When::Tmux),
            (
                "P",
                "Start an agent in the project root, without a bead",
                When::Tmux,
            ),
            (
                "V",
                "Edit workflow: simulate or start steps for the bead or a Linear issue",
                When::Always,
            ),
            (
                "W",
                "Show the runs of the bead or the project: progress, questions, controls",
                When::Always,
            ),
            (
                "O",
                "Coordinate the beads with an agent, or show the run",
                When::Tmux,
            ),
            (
                "⏎",
                "Focus the agent or the terminal: keys go to it",
                When::Pane,
            ),
            (EXIT_KEY, "End the focus: keys go to bdm again", When::Pane),
            ("f", "Attach full screen (detach: ^b d)", When::Pane),
            ("x", "Stop the agent or the terminal", When::Pane),
            ("r", "Resume the exited agent", When::Exited),
            (
                "U",
                "Unlock the project files for the project session",
                When::Unlock,
            ),
            (
                "F",
                "Show the request of an agent to pull the project root",
                When::RootPull,
            ),
            ("E", "Rename the agent or the terminal", When::Rename),
            (
                "D",
                "Remove the exited agent and its worktree",
                When::Exited,
            ),
            (
                "u",
                "Push the branch of the agent and open a pull request",
                When::PullRequest,
            ),
            (
                "p",
                "Show or accept the changes outside the expected paths",
                When::Paths,
            ),
            (
                "T",
                "Start a terminal in the project root or a worktree",
                When::Tmux,
            ),
            (
                "Y",
                "Copy the directory of the agent or the terminal",
                When::Always,
            ),
        ],
    ),
    (
        "Beads",
        &[
            (
                "space",
                "Pick the bead, or remove it from the picked beads",
                When::BeadRow,
            ),
            (
                "esc",
                "Remove all beads from the picked beads",
                When::Picked,
            ),
            ("c", "Claim the bead, or the picked beads", When::OpenBead),
            (
                "m",
                "Change the status of the bead, or of the picked beads",
                When::OpenBead,
            ),
            (
                "C",
                "Close the bead, or the picked beads, with a reason",
                When::OpenBead,
            ),
            (
                "o",
                "Reopen a closed bead, or the closed picked beads",
                When::ClosedBead,
            ),
            ("+", "Create a new bead", When::Always),
            ("e", "Edit the bead in the form", When::Bead),
            (
                "y",
                "Copy the bead id, or the ids of the picked beads",
                When::BeadOrPicked,
            ),
            (
                "R",
                "Reload the beads, the pull requests and the deployments",
                When::Always,
            ),
        ],
    ),
    (
        "Pull requests",
        &[
            (
                "M",
                "Show your pull requests or those of all authors",
                When::PrList,
            ),
            (
                "h l  space",
                "Hide or show the rows of the pull request section",
                When::PrSection,
            ),
            (
                "t",
                "Start a review agent on the pull request",
                When::Review,
            ),
        ],
    ),
    (
        "Delegate window",
        &[
            (
                "tab",
                "Show the recovery summary or the report of the run",
                When::Tmux,
            ),
            ("c", "Give the run a new coordinator", When::Tmux),
            ("t", "Start a lost worker of the run again", When::Tmux),
            (
                "w",
                "Record the worker of a start that did not end",
                When::Tmux,
            ),
            (
                "s",
                "Settle a step that did not end, or its claim",
                When::Tmux,
            ),
        ],
    ),
    (
        "General",
        &[
            (
                "esc",
                "Close a dialog, go to the live end, clear the filter",
                When::Always,
            ),
            (
                "^g",
                "Open the text field of the bead form in the editor",
                When::Always,
            ),
            (
                "B",
                "Browse the conversation history of the project",
                When::Always,
            ),
            ("?", "Show this help", When::Always),
            (
                "q",
                "Quit after a confirmation. The agents continue to run",
                When::Always,
            ),
            ("^c", "Quit at once", When::Always),
        ],
    ),
];

/// The help hint. The status bar keeps a place for it at the end.
pub const HELP_HINT: (&str, &str) = ("?", "help");

/// The hints for a bead without an agent session.
pub const BEAD_HINTS: &[(&str, &str)] = &[
    ("t", "start"),
    ("V", "workflow"),
    ("w", "no worktree"),
    ("S", "next ready"),
    ("c", "claim"),
    ("m", "status"),
    ("C", "close"),
    ("e", "edit"),
    ("+", "new"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints while some beads are picked: the keys that apply to the
/// picked beads. `space` and `esc` come first, so they show on a narrow
/// screen.
pub const PICKED_HINTS: &[(&str, &str)] = &[
    ("space", "pick"),
    ("esc", "clear"),
    ("t", "start"),
    ("c", "claim"),
    ("m", "status"),
    ("C", "close"),
    ("o", "reopen"),
    ("y", "copy ids"),
];

/// The hints for the project section without a project session.
pub const PROJECT_START_HINTS: &[(&str, &str)] = &[
    ("⏎", "start"),
    ("tab", "view"),
    ("S", "next ready"),
    ("+", "new"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints for the title row of the project section: the right panel
/// shows the project summary.
pub const PROJECT_TITLE_HINTS: &[(&str, &str)] = &[
    ("t", "start"),
    ("T", "terminal"),
    ("PgDn", "scroll"),
    ("+", "new"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints for a bead with a live agent session.
pub const LIVE_HINTS: &[(&str, &str)] = &[
    ("⏎", "focus"),
    ("x", "stop"),
    ("f", "attach"),
    ("tab", "view"),
    ("t", "start more"),
    ("q", "quit"),
];

/// The hints for a terminal row.
pub const TERMINAL_HINTS: &[(&str, &str)] = &[
    ("⏎", "focus"),
    ("f", "attach"),
    ("x", "stop"),
    ("T", "new terminal"),
    ("tab", "view"),
    ("q", "quit"),
];

/// The hints for a row of the pull request section and for a pull request
/// row below a bead.
pub const PR_HINTS: &[(&str, &str)] = &[
    ("t", "review"),
    ("d", "diff"),
    ("space", "hide or show"),
    ("M", "mine or all"),
    ("R", "reload"),
    ("tab", "view"),
    ("/", "filter"),
    ("q", "quit"),
];

pub const ACTIVITY_ROW_HINTS: &[(&str, &str)] =
    &[("⏎", "focus Activity"), ("v", "view"), ("[ ]", "period")];
pub const ACTIVITY_HINTS: &[(&str, &str)] = &[
    ("j k", "move"),
    ("⏎", "select in the tree"),
    ("v", "view"),
    ("[ ]", "period"),
    ("esc", "back"),
];

/// The hints for the Deployments row. `tab` shows only when the screen
/// shows one panel.
pub const DEPLOYMENTS_ROW_HINTS: &[(&str, &str)] = &[
    ("⏎", "focus Deployments"),
    ("R", "reload"),
    ("tab", "view"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints while the Deployments panel has the focus.
/// `⏎` and `y` show only on a deployment.
pub const DEPLOYMENTS_HINTS: &[(&str, &str)] = &[
    ("j k", "move"),
    ("h l", "close or open"),
    ("⏎", "select in the tree"),
    ("y", "copy URL"),
    ("esc", "back"),
];

/// The hints while the diff view is open.
pub const DIFF_HINTS: &[(&str, &str)] = &[
    ("j k", "scroll"),
    ("[ ]", "file"),
    ("^u ^d", "half page"),
    ("esc", "close"),
];

/// The hint for a bead with more than one agent session.
pub const SESSIONS_HINT: (&str, &str) = ("[ ]", "agent");

/// The hints for a bead with an exited agent session.
pub const EXITED_HINTS: &[(&str, &str)] = &[
    ("r", "resume"),
    ("t", "start"),
    ("V", "workflow"),
    ("tab", "view"),
    ("c", "claim"),
    ("C", "close"),
    ("q", "quit"),
];

/// The hint for an exited agent session with a worktree.
pub const REMOVE_WORKTREE_HINT: (&str, &str) = ("D", "remove worktree");

/// The hint for an exited agent session without a worktree.
pub const REMOVE_HINT: (&str, &str) = ("D", "remove");

/// The hint for an agent session with commits that are not in the base
/// branch.
pub const PULL_REQUEST_HINT: (&str, &str) = ("u", "pull request");

/// The hints for a closed bead.
pub const CLOSED_HINTS: &[(&str, &str)] = &[
    ("o", "reopen"),
    ("e", "edit"),
    ("+", "new"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints while the filter input is open.
pub const FILTER_HINTS: &[(&str, &str)] = &[("⏎", "keep"), ("esc", "clear"), ("↑↓", "move")];

/// The hints while the input for the close reason is open.
pub const REASON_HINTS: &[(&str, &str)] = &[("⏎", "close the bead"), ("esc", "cancel")];

/// The hints for the close reason input of the picked beads.
pub const REASON_PICKED_HINTS: &[(&str, &str)] = &[("⏎", "close the beads"), ("esc", "cancel")];

/// The hints of the decision inbox (`i`).
pub const DECISIONS_HINTS: &[(&str, &str)] = &[
    ("1-9", "option"),
    ("a", "answer"),
    ("d", "defer"),
    ("u", "resume"),
    ("x", "reject"),
    ("t", "take over"),
    ("⏎", "source"),
    ("esc", "close"),
    ("s", "session"),
    ("tab", "all"),
    ("j k", "move"),
    ("PgUp PgDn", "scroll"),
    ("R", "reload"),
];

/// The hints for the Queue row. `tab` shows only when the screen shows one
/// panel.
pub const QUEUE_ROW_HINTS: &[(&str, &str)] = &[
    ("⏎", "focus the queue"),
    ("tab", "view"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints while the Queue panel has the focus. The last one stays on a
/// narrow screen, also in the two sets of the form.
pub const QUEUE_HINTS: &[(&str, &str)] = &[
    ("a", "approve"),
    ("+", "add"),
    ("x", "remove"),
    ("J K", "move"),
    ("p", "pause"),
    ("⏎", "bead"),
    ("j k", "select"),
    ("R", "count"),
    ("esc", "back"),
];

/// The hints of the form that approves an entry of the queue.
pub const QUEUE_APPROVE_HINTS: &[(&str, &str)] = &[
    ("⏎", "approve"),
    ("←→", "change"),
    ("tab ↑↓", "field"),
    ("esc", "cancel"),
];

/// The hints of the question before the removal of an entry of the queue.
pub const QUEUE_REMOVE_HINTS: &[(&str, &str)] = &[("y", "remove"), ("n", "cancel")];

/// The hints of the list of the workflow editor (`V`). The last
/// one of each set of the window stays on a narrow screen.
pub const COURSE_LIST_HINTS: &[(&str, &str)] = &[
    ("⏎", "open"),
    ("p", "preview"),
    ("t", "start…"),
    ("r", "simulate"),
    ("i", "issue"),
    ("tab", "section"),
    ("space", "mark"),
    ("s", "workflow from marks"),
    ("esc", "close"),
];

/// The hints of the editor of a workflow.
pub const COURSE_EDIT_HINTS: &[(&str, &str)] = &[
    ("⏎", "edit"),
    ("a", "add"),
    ("x", "remove"),
    ("J K", "move"),
    ("s", "save"),
    ("S", "save as"),
    ("p", "preview"),
    ("t", "start…"),
    ("r", "simulate"),
    ("c", "repeat"),
    ("n", "name"),
    ("i", "issue"),
    ("esc", "back"),
];

/// The hints of the editor of one step alone.
pub const COURSE_ACTION_HINTS: &[(&str, &str)] = &[
    ("⏎", "edit"),
    ("p", "preview"),
    ("t", "start…"),
    ("r", "simulate"),
    ("i", "issue"),
    ("esc", "back"),
];

/// The hints of an input of the window.
pub const COURSE_INPUT_HINTS: &[(&str, &str)] = &[("⏎", "done"), ("esc", "cancel")];

/// The hints of the list of the steps to add.
pub const COURSE_ADD_HINTS: &[(&str, &str)] = &[("j k", "move"), ("⏎", "add"), ("esc", "cancel")];

/// The hints of the question before a return gets another meaning.
pub const COURSE_CHANGE_HINTS: &[(&str, &str)] = &[("y", "make the change"), ("n", "cancel")];

/// The hints of the question before the changes of a workflow go away.
pub const COURSE_DISCARD_HINTS: &[(&str, &str)] = &[("y", "drop the changes"), ("n", "back")];

/// The hints of the preview of a plan.
pub const COURSE_PREVIEW_HINTS: &[(&str, &str)] =
    &[("r", "simulate"), ("PgUp PgDn", "scroll"), ("esc", "back")];

/// The hints of the question before a simulation.
pub const COURSE_CONFIRM_HINTS: &[(&str, &str)] = &[
    ("y", "simulate this plan"),
    ("p", "preview"),
    ("PgUp PgDn", "scroll"),
    ("n", "cancel"),
];

/// The hints of a choice in the form of a step.
pub const COURSE_CHOICE_HINTS: &[(&str, &str)] = &[
    ("←→", "change"),
    ("tab ↑↓", "field"),
    ("⏎", "done"),
    ("esc", "cancel"),
];

/// The hints of the checks in the form of a step.
pub const COURSE_CHECKS_HINTS: &[(&str, &str)] = &[
    ("←→", "select"),
    ("space", "mark"),
    ("tab ↑↓", "field"),
    ("⏎", "done"),
    ("esc", "cancel"),
];

/// The hints of a one-line field in the form of a step.
pub const COURSE_LINE_HINTS: &[(&str, &str)] =
    &[("tab ↑↓", "field"), ("⏎", "done"), ("esc", "cancel")];

/// The hints of the instructions in the form of a step.
pub const COURSE_TEXT_HINTS: &[(&str, &str)] = &[
    ("^j ⇧⏎", "new line"),
    ("tab", "field"),
    ("⏎", "done"),
    ("esc", "cancel"),
];

/// The hints of the editor of the remaining steps of a run.
pub const COURSE_REVISION_HINTS: &[(&str, &str)] = &[
    ("⏎", "edit"),
    ("a", "add"),
    ("x", "remove"),
    ("J K", "move"),
    ("s", "save the steps"),
    ("esc", "back"),
];

/// The hints of the question before a run gets new steps.
pub const COURSE_REVISE_HINTS: &[(&str, &str)] = &[("y", "save the steps"), ("n", "back")];

/// The hints of the question before a run gets more external scope.
pub const COURSE_AUTHORIZE_HINTS: &[(&str, &str)] = &[("A", "permit and save"), ("n", "back")];

/// The hints of the runs (`W`). The selected run is not a voyage, so its
/// controls are in another window.
pub const RUNS_HINTS: &[(&str, &str)] = &[
    ("⏎", "details"),
    ("←→", "filter"),
    ("tab", "bead or project"),
    ("a", "answer"),
    ("o", "controls"),
    ("s", "agent"),
    ("b", "bead"),
    ("esc", "close"),
];

/// The hints of the runs with a voyage selected.
pub const RUNS_VOYAGE_HINTS: &[(&str, &str)] = &[
    ("⏎", "details"),
    ("←→", "filter"),
    ("p", "pause"),
    ("r", "resume"),
    ("R", "retry"),
    ("a", "answer"),
    ("T", "take over"),
    ("e", "edit steps"),
    ("s", "agent"),
    ("tab", "bead or project"),
    ("b", "bead"),
    ("y", "copy the result"),
    ("esc", "close"),
];

/// The hints of the details of a run.
pub const RUN_HINTS: &[(&str, &str)] = &[
    ("a", "answer"),
    ("o", "controls"),
    ("s", "agent"),
    ("b", "bead"),
    ("i", "inbox"),
    ("y", "copy the result"),
    ("j k", "scroll"),
    ("esc", "list"),
];

/// The hints of the details of a voyage.
pub const RUN_VOYAGE_HINTS: &[(&str, &str)] = &[
    ("p", "pause"),
    ("r", "resume"),
    ("R", "retry"),
    ("a", "answer"),
    ("T", "take over"),
    ("e", "edit steps"),
    ("s", "agent"),
    ("b", "bead"),
    ("y", "copy the result"),
    ("j k", "scroll"),
    ("esc", "list"),
];

/// The hints of the questions about a voyage.
pub const VOYAGE_CONFIRM_HINTS: &[(&str, &str)] = &[("y", "yes"), ("n", "no")];

/// The hints of the options of a question of a voyage.
pub const VOYAGE_CHOICE_HINTS: &[(&str, &str)] =
    &[("j k", "move"), ("⏎", "select"), ("esc", "back")];

/// The hints of an input about a voyage.
pub const VOYAGE_INPUT_HINTS: &[(&str, &str)] = &[("⏎", "send"), ("esc", "back")];

/// The hints of the Capacity window (`%`).
pub const CAPACITY_HINTS: &[(&str, &str)] =
    &[("j k", "scroll"), ("PgUp PgDn", "page"), ("esc", "close")];

/// The hints of the input line of the decision inbox.
pub const DECISION_PROMPT_HINTS: &[(&str, &str)] = &[("⏎", "send"), ("esc", "back")];

/// The hints of the rename dialog (`E`).
pub const RENAME_HINTS: &[(&str, &str)] = &[
    ("⏎", "save the name"),
    ("^r", "default name"),
    ("esc", "cancel"),
];

/// The hints of the folder picker.
pub const FOLDERS_HINTS: &[(&str, &str)] = &[
    ("j k", "move"),
    ("←→", "close or open"),
    ("space", "select"),
    ("⏎", "done"),
    ("esc", "cancel"),
];

/// The hints of the window of the expected paths (`p`) with a change outside.
pub const PATHS_HINTS: &[(&str, &str)] = &[
    ("y", "accept the changes"),
    ("j k", "scroll"),
    ("esc", "close"),
];

/// The hints while the paths field of the bead form is active.
pub const FORM_PATHS_HINTS: &[(&str, &str)] = &[("space", "select folders"), ("tab ↑↓", "field")];

/// The hints while a one-line field of the bead form is active: the title,
/// the assignee or the labels. The status bar adds the hints of `⏎` and
/// `esc`.
pub const FORM_LINE_HINTS: &[(&str, &str)] = &[("tab ↑↓", "field")];

/// The hints while a multi-line field of the bead form is active.
pub const FORM_TEXT_HINTS: &[(&str, &str)] =
    &[("^j ⇧⏎", "new line"), ("^g", "editor"), ("tab", "field")];

/// The hints while the type field of the bead form is active.
pub const FORM_TYPE_HINTS: &[(&str, &str)] =
    &[("←→", "change"), ("t b f e c", "set"), ("tab ↑↓", "field")];

/// The hints while the status field of the bead form is active.
pub const FORM_STATUS_HINTS: &[(&str, &str)] =
    &[("←→", "change"), ("o i b d", "set"), ("tab ↑↓", "field")];

/// The hints while the priority field of the bead form is active.
pub const FORM_PRIORITY_HINTS: &[(&str, &str)] =
    &[("←→", "change"), ("0-4", "set"), ("tab ↑↓", "field")];

/// The hints while the parent field or the promotion field of the bead form
/// is active.
pub const FORM_PARENT_HINTS: &[(&str, &str)] = &[("←→", "change"), ("tab ↑↓", "field")];

/// The hint of `⏎` in the form for a new bead.
pub const FORM_CREATE_HINT: (&str, &str) = ("⏎", "create the bead");

/// The hint of `⏎` in the form that changes a bead.
pub const FORM_SAVE_HINT: (&str, &str) = ("⏎", "save the changes");

/// The last hint of the bead form.
pub const FORM_CANCEL_HINT: (&str, &str) = ("esc", "cancel");

/// The hints while the status menu is open.
pub const STATUS_HINTS: &[(&str, &str)] = &[
    ("j k", "move"),
    ("⏎", "set"),
    ("o i b d", "set at once"),
    ("esc", "cancel"),
];

/// The hints while a choice field of the start window is active.
pub const START_CHOICE_HINTS: &[(&str, &str)] = &[
    ("←→", "change"),
    ("tab ↑↓", "field"),
    ("⏎", "start"),
    ("esc", "cancel"),
];

/// The hints while a field of the task is active in the start window.
pub const START_TASK_HINTS: &[(&str, &str)] = &[
    ("←→", "change"),
    ("a", "use the recommended profile"),
    ("tab ↑↓", "field"),
    ("⏎", "start"),
    ("esc", "cancel"),
];

/// The hints while the model field of the start window is active. The
/// letters go to the filter.
pub const START_MODEL_HINTS: &[(&str, &str)] = &[
    ("←→", "change"),
    ("a-z", "filter"),
    ("tab ↑↓", "field"),
    ("⏎", "start"),
    ("esc", "cancel"),
];

/// The hints while the branch field of the start window is active.
pub const START_BRANCH_HINTS: &[(&str, &str)] =
    &[("tab ↑↓", "field"), ("⏎", "start"), ("esc", "cancel")];

/// The hints while another text field of the start window is active.
pub const START_TEXT_HINTS: &[(&str, &str)] =
    &[("tab ↑↓", "field"), ("⏎", "start"), ("esc", "cancel")];

/// The hints while the definition of a workflow is active in the start window.
pub const START_STEPS_HINTS: &[(&str, &str)] = &[
    ("←→", "change"),
    ("e", "edit the steps"),
    ("tab ↑↓", "field"),
    ("⏎", "start"),
    ("esc", "cancel"),
];

/// What `⏎` in the start window does for work that needs a plan.
pub const START_PLAN_HINT: (&str, &str) = ("⏎", "show the plan");

/// What `⏎` in the start window does for an agent through the queue.
pub const START_QUEUE_HINT: (&str, &str) = ("⏎", "add to the queue");

/// The hints while the executor makes the plan of a start.
pub const START_READING_HINTS: &[(&str, &str)] = &[("esc", "back to the form")];

/// The hints while an accepted plan starts.
pub const START_RUNS_HINTS: &[(&str, &str)] = &[("esc", "close")];

/// The hints while the terminal menu is open.
pub const TERMINAL_MENU_HINTS: &[(&str, &str)] =
    &[("j k", "move"), ("⏎", "start"), ("esc", "cancel")];

/// The hint of the terminal menu when bdm can open a window outside it.
pub const TERMINAL_WINDOW_HINT: (&str, &str) = ("w", "window");

/// The hints while the base branch menu of a pull request is open.
pub const PR_MENU_HINTS: &[(&str, &str)] = &[
    ("j k", "move"),
    ("⏎", "push and open the pull request"),
    ("esc", "cancel"),
];

/// The hints while the pull request confirmation is open.
pub const CONFIRM_PR_HINTS: &[(&str, &str)] =
    &[("y", "push and open the pull request"), ("n", "cancel")];

/// The hints while the stop confirmation is open.
pub const CONFIRM_STOP_HINTS: &[(&str, &str)] = &[("y", "stop the agent"), ("n", "cancel")];

/// The hints while the unlock confirmation of a project session is open.
pub const CONFIRM_UNLOCK_HINTS: &[(&str, &str)] = &[("y", "unlock"), ("n", "cancel")];

/// The hints while the request for a pull of the project root is open.
pub const CONFIRM_ROOT_PULL_HINTS: &[(&str, &str)] =
    &[("y", "run the pull"), ("n", "refuse"), ("esc", "later")];

/// The hint of a locked or an exited project session.
pub const UNLOCK_HINT: (&str, &str) = ("U", "unlock");

/// The hints while the stop confirmation of a terminal is open.
pub const CONFIRM_STOP_TERMINAL_HINTS: &[(&str, &str)] =
    &[("y", "stop the terminal"), ("n", "cancel")];

/// The hints while the worktree removal confirmation is open.
pub const CONFIRM_REMOVE_HINTS: &[(&str, &str)] = &[
    ("y", "remove"),
    ("b", "remove, delete the branch"),
    ("n", "cancel"),
];

/// The hints while the confirmation is open that removes an agent without a
/// worktree.
pub const CONFIRM_FORGET_HINTS: &[(&str, &str)] = &[("y", "remove"), ("n", "cancel")];

/// The hints while the start confirmation is open.
pub const CONFIRM_START_HINTS: &[(&str, &str)] = &[("y", "start the agent"), ("n", "cancel")];

/// The hints while the quit confirmation is open.
pub const CONFIRM_QUIT_HINTS: &[(&str, &str)] = &[("y", "quit"), ("n", "cancel")];

/// The hints while the help is open. The letters go to the search.
pub const HELP_HINTS: &[(&str, &str)] = &[
    ("↑↓", "scroll"),
    ("PgUp PgDn", "page"),
    ("^u", "clear"),
    ("esc", "close"),
];

/// The hints while an error dialog is open.
pub const DISMISS_HINTS: &[(&str, &str)] = &[("esc", "close")];
