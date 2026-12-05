//! The key bindings, for the help overlay and the status bar hints.

/// The help key of the focus exit key. The help shows the configured key
/// (`ui.focus_exit_key`) in its place.
pub const EXIT_KEY: &str = "{exit}";

/// The rows of the help overlay: keys and action.
pub const HELP: &[(&str, &str)] = &[
    ("j k  ↓ ↑", "Move the selection"),
    ("J K  ⇧↓ ⇧↑", "Move the selection 13 rows"),
    ("h l  ← →", "Collapse or expand a bead"),
    ("space", "Collapse or expand a bead"),
    ("H L  ⇧← ⇧→", "Collapse or expand all beads"),
    ("g G", "Go to the project root or to the last bead"),
    ("/", "Filter the tree by id and title"),
    (
        "esc",
        "Close a dialog, go to the live end, clear the filter",
    ),
    ("a", "Show or hide closed beads"),
    ("A", "Show only beads with an agent"),
    ("n N", "Next or previous agent that waits"),
    ("tab", "Change the panel view"),
    ("< >", "Make the tree panel narrower or wider"),
    ("PgUp PgDn", "Scroll the right panel"),
    ("^u ^d", "Scroll the right panel a half page"),
    ("s", "Start an agent on the bead, by default in a worktree"),
    ("w", "Start an agent on the bead in the project root"),
    ("S", "Start an agent on the next ready bead"),
    ("P", "Start an agent in the project root, without a bead"),
    ("t", "Select the agent, then start it on the bead"),
    ("T", "Start a terminal in the project root or a worktree"),
    ("[ ]", "Previous or next agent of the bead"),
    ("⏎", "Focus the agent or the terminal: keys go to it"),
    (EXIT_KEY, "End the focus: keys go to bdm again"),
    ("f", "Attach full screen (detach: ^b d)"),
    ("p", "Send a prompt to the agent"),
    ("x", "Stop the agent or the terminal"),
    ("r", "Resume the exited agent"),
    (
        "D",
        "Remove the worktree and the record of the exited agent",
    ),
    ("u", "Push the branch of the agent and open a pull request"),
    ("c", "Claim the bead"),
    ("m", "Change the status of the bead"),
    ("C", "Close the bead with a reason"),
    ("o", "Reopen a closed bead"),
    ("+", "Create a new bead"),
    ("e", "Edit the bead in the form"),
    ("^g", "Open the text field or the prompt in the editor"),
    ("R", "Reload the beads"),
    ("?", "Show this help"),
    ("q", "Quit after a confirmation. The agents continue to run"),
    ("^c", "Quit at once"),
];

/// The help hint. The status bar keeps a place for it at the end.
pub const HELP_HINT: (&str, &str) = ("?", "help");

/// The hints for a bead without an agent session.
pub const BEAD_HINTS: &[(&str, &str)] = &[
    ("s", "start"),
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

/// The hints for the project section without a project session.
pub const PROJECT_START_HINTS: &[(&str, &str)] = &[
    ("⏎", "start an agent"),
    ("tab", "view"),
    ("S", "next ready"),
    ("+", "new"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints for the title row of the project section: the right panel
/// shows the project summary.
pub const PROJECT_TITLE_HINTS: &[(&str, &str)] = &[
    ("s", "start an agent"),
    ("T", "terminal"),
    ("PgDn", "scroll"),
    ("+", "new"),
    ("/", "filter"),
    ("q", "quit"),
];

/// The hints for a bead with a live agent session.
pub const LIVE_HINTS: &[(&str, &str)] = &[
    ("⏎", "focus"),
    ("p", "prompt"),
    ("x", "stop"),
    ("f", "full screen"),
    ("tab", "view"),
    ("s", "start more"),
    ("q", "quit"),
];

/// The hints for a terminal row.
pub const TERMINAL_HINTS: &[(&str, &str)] = &[
    ("⏎", "focus"),
    ("f", "full screen"),
    ("x", "stop"),
    ("T", "new terminal"),
    ("tab", "view"),
    ("q", "quit"),
];

/// The hint for a bead with more than one agent session.
pub const SESSIONS_HINT: (&str, &str) = ("[ ]", "agent");

/// The hints for a bead with an exited agent session.
pub const EXITED_HINTS: &[(&str, &str)] = &[
    ("r", "resume"),
    ("s", "start"),
    ("tab", "view"),
    ("c", "claim"),
    ("C", "close"),
    ("q", "quit"),
];

/// The hint for an exited agent session with a worktree.
pub const REMOVE_WORKTREE_HINT: (&str, &str) = ("D", "remove worktree");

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

/// The hints while the prompt input is open.
pub const PROMPT_HINTS: &[(&str, &str)] = &[("⏎", "send"), ("^g", "editor"), ("esc", "cancel")];

/// The hints while the input for the close reason is open.
pub const REASON_HINTS: &[(&str, &str)] = &[("⏎", "close the bead"), ("esc", "cancel")];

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

/// The hints while the priority field of the bead form is active.
pub const FORM_PRIORITY_HINTS: &[(&str, &str)] =
    &[("←→", "change"), ("0-4", "set"), ("tab ↑↓", "field")];

/// The hints while the parent field of the bead form is active.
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

/// The hints while the agent menu of a bead is open.
pub const AGENT_MENU_HINTS: &[(&str, &str)] = &[
    ("j k", "move"),
    ("⏎", "start"),
    ("w", "no worktree"),
    ("esc", "cancel"),
];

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

/// The hints while the agent menu of the project section is open.
pub const AGENT_MENU_PROJECT_HINTS: &[(&str, &str)] =
    &[("j k", "move"), ("⏎", "start"), ("esc", "cancel")];

/// The hints while the stop confirmation is open.
pub const CONFIRM_STOP_HINTS: &[(&str, &str)] = &[("y", "stop the agent"), ("n", "cancel")];

/// The hints while the stop confirmation of a terminal is open.
pub const CONFIRM_STOP_TERMINAL_HINTS: &[(&str, &str)] =
    &[("y", "stop the terminal"), ("n", "cancel")];

/// The hints while the worktree removal confirmation is open.
pub const CONFIRM_REMOVE_HINTS: &[(&str, &str)] = &[
    ("y", "remove"),
    ("b", "remove, delete the branch"),
    ("n", "cancel"),
];

/// The hints while the start confirmation is open.
pub const CONFIRM_START_HINTS: &[(&str, &str)] = &[("y", "start the agent"), ("n", "cancel")];

/// The hints while the quit confirmation is open.
pub const CONFIRM_QUIT_HINTS: &[(&str, &str)] = &[("y", "quit"), ("n", "cancel")];

/// The hints while the help is open.
pub const HELP_HINTS: &[(&str, &str)] = &[("j k", "scroll"), ("esc", "close")];

/// The hints while an error dialog is open.
pub const DISMISS_HINTS: &[(&str, &str)] = &[("esc", "close")];
