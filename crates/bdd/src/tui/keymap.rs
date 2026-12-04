//! The key bindings, for the help overlay and the status bar hints.

/// The help key of the focus exit key. The help shows the configured key
/// (`ui.focus_exit_key`) in its place.
pub const EXIT_KEY: &str = "{exit}";

/// The rows of the help overlay: keys and action.
pub const HELP: &[(&str, &str)] = &[
    ("j k  ↓ ↑", "Move the selection"),
    ("h l  ← →", "Collapse or expand a bead"),
    ("space", "Collapse or expand a bead"),
    ("g G", "Go to the first or last bead"),
    ("/", "Filter the tree by id and title"),
    ("esc", "Close a dialog, clear the filter"),
    ("a", "Show or hide closed beads"),
    ("A", "Show only beads with an agent"),
    ("n N", "Next or previous agent that waits"),
    ("tab", "Change the panel view"),
    ("PgUp PgDn", "Scroll the right panel"),
    ("^u ^d", "Scroll the right panel a half page"),
    ("s", "Start an agent on the bead"),
    ("⏎", "Focus the agent: keys go to the agent"),
    (EXIT_KEY, "End the focus: keys go to bdd again"),
    ("f", "Attach full screen (detach: ^b d)"),
    ("p", "Send a prompt to the agent"),
    ("x", "Stop the agent"),
    ("r", "Resume the exited agent"),
    ("R", "Reload the beads"),
    ("?", "Show this help"),
    ("q  ^c", "Quit. The agents continue to run"),
];

/// The hints of the status bar in the normal mode.
pub const HINTS: &[(&str, &str)] = &[
    ("s", "start"),
    ("⏎", "focus"),
    ("p", "prompt"),
    ("x", "stop"),
    ("tab", "view"),
    ("/", "filter"),
    ("?", "help"),
    ("q", "quit"),
];

/// The hints while the filter input is open.
pub const FILTER_HINTS: &[(&str, &str)] = &[("⏎", "keep"), ("esc", "clear"), ("↑↓", "move")];

/// The hints while the prompt input is open.
pub const PROMPT_HINTS: &[(&str, &str)] = &[("⏎", "send"), ("esc", "cancel")];

/// The hints while a confirmation is open.
pub const CONFIRM_HINTS: &[(&str, &str)] = &[("y", "stop the agent"), ("n", "cancel")];

/// The hints while the help or an error dialog is open.
pub const CLOSE_HINTS: &[(&str, &str)] = &[("esc", "close")];
