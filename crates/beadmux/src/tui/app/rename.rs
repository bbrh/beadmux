//! The rename dialog (`E`, ARCHITECTURE 9.5): a custom name for an agent
//! session or a terminal. The custom name replaces the default label in
//! the tree, in the Agent view and in the project summary.

use beadmux_core::runtime::SessionView;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::Input;

use super::{App, Cmd, Level, Overlay};
use crate::tui::textarea;

/// The agent session or the terminal of the rename dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameTarget {
    /// An agent session, by its session name.
    Session(String),
    /// A terminal, by its tmux session name.
    Terminal(String),
}

impl RenameTarget {
    /// The tmux session name.
    pub fn name(&self) -> &str {
        match self {
            Self::Session(name) | Self::Terminal(name) => name,
        }
    }

    /// `agent` or `terminal`, for the messages.
    pub fn noun(&self) -> &'static str {
        match self {
            Self::Session(_) => "agent",
            Self::Terminal(_) => "terminal",
        }
    }

    /// The message after a rename. `named` is false after a reset.
    pub fn done_text(&self, named: bool) -> String {
        let (noun, name) = (self.noun(), self.name());
        if named {
            format!("Renamed the {noun} {name}.")
        } else {
            format!("The {noun} {name} shows its default name again.")
        }
    }
}

/// The rename dialog of an agent session or a terminal.
#[derive(Debug, Clone)]
pub struct RenameDialog {
    pub target: RenameTarget,
    /// The text field. It starts with the custom name. Without a custom
    /// name it is empty, and it shows the default label as a hint.
    pub input: Input,
    /// The custom name when the dialog opened.
    pub current: Option<String>,
    /// The label without a custom name.
    pub default: String,
}

impl RenameDialog {
    fn new(target: RenameTarget, current: Option<String>, default: String) -> Self {
        Self {
            target,
            input: Input::new(current.clone().unwrap_or_default()),
            current,
            default,
        }
    }
}

impl App {
    /// The label of a session without a custom name: the pane title, else
    /// the agent and the start time.
    fn default_session_label(&self, view: &SessionView) -> String {
        match &view.pane_title {
            Some(title) => title.clone(),
            None => format!("{} · {}", view.session.agent, self.started_text(view)),
        }
    }

    /// `E`: opens the rename dialog of the selected terminal, else of the
    /// selected agent session.
    pub(super) fn open_rename(&mut self) {
        if !self.require_tmux() {
            return;
        }
        let dialog = if let Some(terminal) = self.selected_terminal() {
            RenameDialog::new(
                RenameTarget::Terminal(terminal.name.clone()),
                terminal.custom_name.clone(),
                terminal.default_label().to_owned(),
            )
        } else if let Some(view) = self.selected_session() {
            RenameDialog::new(
                RenameTarget::Session(view.session.name.clone()),
                view.session.custom_name.clone(),
                self.default_session_label(view),
            )
        } else {
            self.flash(Level::Info, "Select an agent or a terminal to rename it.");
            return;
        };
        self.overlay = Some(Overlay::Rename(dialog));
    }

    /// The keys of the rename dialog: `Enter` saves the name, `Ctrl-r`
    /// resets it to the default label, `Esc` closes the dialog. An empty
    /// name also resets it.
    pub(super) fn on_rename_key(
        &mut self,
        mut dialog: RenameDialog,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match key.code {
            KeyCode::Esc => None,
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.rename(dialog, None, cmds);
                None
            }
            KeyCode::Enter => {
                let text = dialog.input.value().trim().to_owned();
                self.rename(dialog, (!text.is_empty()).then_some(text), cmds);
                None
            }
            _ => {
                textarea::edit(&mut dialog.input, key);
                Some(Overlay::Rename(dialog))
            }
        }
    }

    /// Sends the new custom name, `None` for the default label. A name
    /// that does not change sends nothing.
    fn rename(&mut self, dialog: RenameDialog, name: Option<String>, cmds: &mut Vec<Cmd>) {
        if name == dialog.current {
            return;
        }
        let target = dialog.target;
        let text = match &name {
            Some(name) => format!(
                "Renaming the {} {} to {name}…",
                target.noun(),
                target.name()
            ),
            None => format!(
                "Resetting the name of the {} {}…",
                target.noun(),
                target.name()
            ),
        };
        self.flash(Level::Info, text);
        cmds.push(Cmd::Rename { target, name });
    }
}
