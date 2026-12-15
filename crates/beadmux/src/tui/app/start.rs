//! The start window (`t`, ARCHITECTURE 9.5): one window that starts an
//! agent or a terminal on the selected row. The window opens with the
//! default values, so `t` then `Enter` starts the default agent.

use beadmux_beads::BeadId;
use beadmux_core::runtime::session_name_for_branch;
use beadmux_core::terminal::TerminalDir;
use beadmux_core::worktree::{BRANCH_MAX, default_branch, is_valid_branch_name};
use beadmux_core::{EffortChoice, session_name_for_bead};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::{Input, InputRequest};

use super::prs::not_listed_text;
use super::terminals::terminal_label;
use super::{AgentChoice, App, Cmd, Level, Overlay, PROJECT_ID, PrItem, review_number};
use crate::tui::textarea;

/// The choices of an agent start. The default value starts with the settings
/// `agent.default`, `agent.worktree` and `agents.<id>.effort`, and with the
/// first prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartChoice {
    /// `Some(true)`: a new worktree. `Some(false)`: the project root.
    /// `None`: the setting `agent.worktree`.
    pub worktree: Option<bool>,
    /// The agent id. `None`: the setting `agent.default`.
    pub agent: Option<String>,
    /// The branch of the new worktree, for example `bug/abc-123`. `None`:
    /// the default branch `bead/<id>`.
    pub branch: Option<String>,
    /// Start the agent without its first prompt.
    pub no_prompt: bool,
    /// The effort of the agent. `None`: the setting `agents.<id>.effort`.
    pub effort: Option<EffortChoice>,
}

/// A field of the start window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartField {
    /// The agent or the terminal.
    Start,
    /// The effort of an agent that has effort levels.
    Effort,
    /// A new worktree or the project root for an agent, the directory of a
    /// terminal.
    Directory,
    /// The branch of an agent on a bead with a new worktree.
    Branch,
    /// The first prompt of an agent, or no prompt.
    Prompt,
}

impl StartField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Effort => "Effort",
            Self::Directory => "Directory",
            Self::Branch => "Branch",
            Self::Prompt => "Prompt",
        }
    }
}

/// The row of the start window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartRow {
    Bead,
    /// The project section: an agent is a project session (ARCHITECTURE
    /// 8.12). It always runs in the project root, without a prompt.
    Project,
    /// A pull request: an agent is a review agent (ARCHITECTURE 8.17). It
    /// always runs in a new worktree.
    Review,
}

/// The state of the start window.
#[derive(Debug, Clone)]
pub struct StartForm {
    /// The row key: a bead id, [`PROJECT_ID`] or a review key.
    pub bead: BeadId,
    /// The title of the bead or of the pull request.
    pub title: String,
    pub field: StartField,
    /// The agents of [`App::agents`].
    pub agents: Vec<AgentChoice>,
    /// The index of the agent in `agents`. The index after the last agent is
    /// the terminal.
    pub start: usize,
    /// The index of the effort: 0 is the default of the agent, then come
    /// its levels. `None`: a terminal, or the setting `agents.<id>.effort`
    /// has a level that the agent does not have and the operator did not
    /// select an effort.
    pub effort: Option<usize>,
    /// An agent on a bead runs in a new worktree, else in the project root.
    pub worktree: bool,
    /// The value of `worktree` that the setting `agent.worktree` gives.
    worktree_default: bool,
    /// The directories of a terminal: the project root, then the worktrees
    /// of the agent sessions of the row.
    pub dirs: Vec<TerminalDir>,
    /// The index of the directory of a terminal in `dirs`.
    pub dir: usize,
    /// The branch of the new worktree. Empty: the default branch.
    pub branch: Input,
    /// The default branch `bead/<id>`, the hint of the branch field.
    pub default_branch: String,
    /// The agent gets its first prompt.
    pub prompt: bool,
}

impl StartForm {
    pub fn row(&self) -> StartRow {
        if self.bead == PROJECT_ID {
            StartRow::Project
        } else if review_number(&self.bead).is_some() {
            StartRow::Review
        } else {
            StartRow::Bead
        }
    }

    /// The agent that the window starts. `None`: a terminal.
    pub fn agent(&self) -> Option<&AgentChoice> {
        self.agents.get(self.start)
    }

    /// True when the window starts a terminal.
    pub fn terminal(&self) -> bool {
        self.agent().is_none()
    }

    /// The fields that the window shows, in their order.
    pub fn fields(&self) -> Vec<StartField> {
        let mut fields = vec![StartField::Start];
        if self.agent().is_some_and(|agent| !agent.efforts.is_empty()) {
            fields.push(StartField::Effort);
        }
        fields.push(StartField::Directory);
        if self.terminal() {
            return fields;
        }
        if self.has_branch() {
            fields.push(StartField::Branch);
        }
        if self.row() != StartRow::Project {
            fields.push(StartField::Prompt);
        }
        fields
    }

    /// Selects the next or the previous field. The order wraps around.
    fn step(&mut self, forward: bool) {
        let fields = self.fields();
        let count = fields.len();
        let index = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        let next = if forward {
            (index + 1) % count
        } else {
            (index + count - 1) % count
        };
        self.field = fields[next];
    }

    /// Selects the next or the previous value of the active field. The
    /// order wraps around. A change of the agent resets the effort.
    fn change(&mut self, forward: bool) {
        let cycle = |index: usize, count: usize| {
            if count == 0 {
                0
            } else if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            }
        };
        match self.field {
            StartField::Start => {
                self.start = cycle(self.start, self.agents.len() + 1);
                self.effort = self.agent().and_then(AgentChoice::default_effort);
            }
            StartField::Effort => {
                let levels = self.agent().map_or(0, |agent| agent.efforts.len());
                self.effort = Some(match self.effort {
                    Some(index) => cycle(index, levels + 1),
                    None if forward => 0,
                    None => levels,
                });
            }
            StartField::Directory if self.terminal() => {
                self.dir = cycle(self.dir, self.dirs.len());
            }
            StartField::Directory if self.row() == StartRow::Bead => {
                self.worktree = !self.worktree;
            }
            StartField::Prompt => self.prompt = !self.prompt,
            StartField::Directory | StartField::Branch => {}
        }
    }

    /// True when the window has the branch field: an agent on a bead with
    /// a new worktree. The worktree of a review has no branch.
    pub fn has_branch(&self) -> bool {
        !self.terminal() && self.row() == StartRow::Bead && self.worktree
    }

    /// The branch that the operator typed, without spaces at the ends.
    /// Empty: the default branch.
    fn typed_branch(&self) -> &str {
        self.branch.value().trim()
    }

    /// The session name and the worktree directory that the start gives,
    /// without the suffix `-<n>` of a second session. A branch that is not
    /// valid gives `None`.
    pub fn session_name(&self) -> Option<String> {
        match self.typed_branch() {
            "" => Some(session_name_for_bead(self.bead.as_str())),
            branch if branch == self.default_branch => {
                Some(session_name_for_bead(self.bead.as_str()))
            }
            branch if is_valid_branch_name(branch) => Some(session_name_for_branch(branch)),
            _ => None,
        }
    }

    /// Types a key into the branch field.
    fn type_branch(&mut self, key: KeyEvent) {
        if let KeyCode::Char(c) = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.insert_branch(&c.to_string());
            return;
        }
        textarea::edit(&mut self.branch, key);
    }

    /// Inserts the characters of `text` that a branch name can have (ASCII
    /// letters, digits, `-`, `_`, `.` and `/`), up to [`BRANCH_MAX`]
    /// characters. A space becomes `-`. The other characters do not go in.
    pub(super) fn insert_branch(&mut self, text: &str) {
        let chars = text.chars().map(|c| if c == ' ' { '-' } else { c });
        for c in chars.filter(|c| is_branch_char(*c)) {
            if self.branch.value().chars().count() >= BRANCH_MAX {
                break;
            }
            self.branch.handle(InputRequest::InsertChar(c));
        }
    }

    /// The effort that the operator selected. The value that the window
    /// opens with gives `None`: the start uses the setting, and thus reports
    /// a level that the agent does not have.
    fn effort_choice(&self) -> Option<EffortChoice> {
        let agent = self.agent()?;
        if self.effort == agent.default_effort() {
            return None;
        }
        match self.effort? {
            0 => Some(EffortChoice::NoFlag),
            index => agent
                .efforts
                .get(index - 1)
                .map(|level| EffortChoice::Level(level.clone())),
        }
    }

    /// The choices of an agent start. An effort, a directory or a branch
    /// that is the default value gives `None`.
    fn choice(&self) -> StartChoice {
        let worktree = (self.row() == StartRow::Bead && self.worktree != self.worktree_default)
            .then_some(self.worktree);
        let branch = self.typed_branch();
        let branch = (self.has_branch() && !branch.is_empty() && branch != self.default_branch)
            .then(|| branch.to_owned());
        StartChoice {
            worktree,
            agent: self.agent().map(|agent| agent.id.clone()),
            branch,
            no_prompt: !self.prompt && self.row() != StartRow::Project,
            effort: self.effort_choice(),
        }
    }
}

/// True for a character of a branch name that the operator can choose.
fn is_branch_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
}

impl App {
    /// `t`: opens the start window for the selected row: a bead, the project
    /// section or a pull request. The default agent is selected first.
    pub(super) fn open_start_form(&mut self) {
        if !self.require_tmux() {
            return;
        }
        let Some(id) = self.agent_owner() else {
            return;
        };
        let title = match self.selected_pr() {
            Some(PrItem::Open(pr)) => pr.title.clone(),
            Some(PrItem::Gone(gone)) => {
                self.flash(Level::Info, not_listed_text(gone.number));
                return;
            }
            None => self
                .selected_bead()
                .map(|b| b.title.clone())
                .unwrap_or_default(),
        };
        let agents = self.agents.clone();
        let start = agents
            .iter()
            .position(|a| a.id == self.default_agent)
            .unwrap_or(0);
        let effort = agents.get(start).and_then(AgentChoice::default_effort);
        let dirs = self.start_dirs(&id);
        let current = self
            .selected_session()
            .and_then(|s| s.session.worktree.as_ref())
            .map(|tree| tree.path.clone());
        let dir = current
            .and_then(|path| dirs.iter().position(|dir| dir.path == path))
            .unwrap_or(0);
        let worktree = self.project.agent.worktree;
        let default_branch = default_branch(id.as_str());
        self.overlay = Some(Overlay::StartForm(Box::new(StartForm {
            bead: id,
            title,
            field: StartField::Start,
            agents,
            start,
            effort,
            worktree,
            worktree_default: worktree,
            dirs,
            dir,
            branch: Input::default(),
            default_branch,
            prompt: true,
        })));
    }

    /// The directories of a terminal on the row `id`: the project root,
    /// then the worktrees of the agent sessions of the row.
    fn start_dirs(&self, id: &BeadId) -> Vec<TerminalDir> {
        let mut dirs = vec![TerminalDir::root(&self.project.root)];
        for view in self.sessions_of(id) {
            let Some(tree) = &view.session.worktree else {
                continue;
            };
            if dirs.iter().any(|dir| dir.path == tree.path) {
                continue;
            }
            dirs.push(TerminalDir {
                path: tree.path.clone(),
                branch: Some(tree.branch.clone()).filter(|b| !b.is_empty()),
                root: false,
            });
        }
        dirs
    }

    /// The keys of the start window. `Tab`, `↑` and `↓` select a field.
    /// `←` `→` (also `h` `l` `j` `k` and space outside the branch field)
    /// change the value. `⏎` starts. `esc`, and `q` outside the branch
    /// field, close the window.
    pub(super) fn on_start_key(
        &mut self,
        mut form: Box<StartForm>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let text = form.field == StartField::Branch;
        match key.code {
            KeyCode::Esc => return None,
            KeyCode::Enter => return self.submit_start(*form, cmds),
            KeyCode::Tab | KeyCode::Down => form.step(true),
            KeyCode::BackTab | KeyCode::Up => form.step(false),
            _ if text => form.type_branch(key),
            KeyCode::Char('q') => return None,
            KeyCode::Right | KeyCode::Char('l' | 'j' | ' ') => form.change(true),
            KeyCode::Left | KeyCode::Char('h' | 'k') => form.change(false),
            _ => {}
        }
        Some(Overlay::StartForm(form))
    }

    /// Starts the agent or the terminal of the start window. On a row with
    /// a live agent, the start confirmation follows and keeps the choices.
    /// A branch that is not valid keeps the window open on the branch field.
    fn submit_start(&mut self, mut form: StartForm, cmds: &mut Vec<Cmd>) -> Option<Overlay> {
        if form.has_branch() && form.session_name().is_none() {
            let branch = form.typed_branch().to_owned();
            self.flash(Level::Error, invalid_branch_text(&branch));
            form.field = StartField::Branch;
            return Some(Overlay::StartForm(Box::new(form)));
        }
        if form.terminal() {
            let dir = form.dirs.into_iter().nth(form.dir)?;
            let label = terminal_label(&dir);
            self.flash(Level::Info, format!("Starting a terminal in {label}…"));
            cmds.push(Cmd::StartTerminal {
                dir: dir.path,
                label,
                size: self.pane_size(),
            });
            return None;
        }
        let choice = form.choice();
        self.start_or_ask(form.bead, form.title, choice, cmds);
        self.overlay.take()
    }
}

/// The message for a branch that is not valid.
fn invalid_branch_text(branch: &str) -> String {
    format!("Not a valid branch: {branch}. Use prefix/name, for example bug/abc-123.")
}
