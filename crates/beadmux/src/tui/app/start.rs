//! The start window (`t`, ARCHITECTURE 9.5): one window that starts an
//! agent or a terminal on the selected row. The window opens with the
//! defaults of `s`, so `Enter` without a change starts as `s` does.

use beadmux_beads::BeadId;
use beadmux_core::terminal::TerminalDir;
use beadmux_core::{session_name_for_bead, session_name_for_review};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tui_input::backend::crossterm::EventHandler;
use tui_input::{Input, InputRequest};

use super::prs::not_listed_text;
use super::terminals::terminal_label;
use super::{App, Cmd, Level, Overlay, PROJECT_ID, PrItem, review_number};

/// The most characters of a session name in the name field.
pub const NAME_MAX: usize = 64;

/// The start of each agent session name (ARCHITECTURE 8.2). The name field
/// shows it in front of the input.
pub const NAME_PREFIX: &str = "bdm-";

/// The choices of an agent start. The default value gives the start of `s`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartChoice {
    /// `Some(true)`: a new worktree. `Some(false)`: the project root.
    /// `None`: the setting `agent.worktree`.
    pub worktree: Option<bool>,
    /// The agent id. `None`: the setting `agent.default`.
    pub agent: Option<String>,
    /// The session name without [`NAME_PREFIX`]. `None`: the default name.
    pub name: Option<String>,
    /// Start the agent without its first prompt.
    pub no_prompt: bool,
}

/// A field of the start window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartField {
    /// The agent or the terminal.
    Start,
    /// A new worktree or the project root for an agent, the directory of a
    /// terminal.
    Directory,
    /// The session name of an agent with a new worktree.
    Name,
    /// The first prompt of an agent, or no prompt.
    Prompt,
}

impl StartField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Directory => "Directory",
            Self::Name => "Name",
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
    /// The number of agent definitions in [`App::agents`].
    pub agents: usize,
    /// The index of the agent in [`App::agents`]. `agents` is the terminal.
    pub start: usize,
    /// An agent on a bead runs in a new worktree, else in the project root.
    pub worktree: bool,
    /// The value of `worktree` that the setting `agent.worktree` gives.
    worktree_default: bool,
    /// The directories of a terminal: the project root, then the worktrees
    /// of the agent sessions of the row.
    pub dirs: Vec<TerminalDir>,
    /// The index of the directory of a terminal in `dirs`.
    pub dir: usize,
    /// The session name without [`NAME_PREFIX`]. Empty: the default name.
    pub name: Input,
    /// The default session name without [`NAME_PREFIX`], the hint of the
    /// name field.
    pub default_name: String,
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

    /// True when the window starts a terminal.
    pub fn terminal(&self) -> bool {
        self.start >= self.agents
    }

    /// True when an agent start gets a new worktree.
    pub fn new_worktree(&self) -> bool {
        match self.row() {
            StartRow::Bead => self.worktree,
            StartRow::Project => false,
            StartRow::Review => true,
        }
    }

    /// The fields that the window shows, in their order.
    pub fn fields(&self) -> Vec<StartField> {
        let mut fields = vec![StartField::Start, StartField::Directory];
        if self.terminal() {
            return fields;
        }
        if self.new_worktree() {
            fields.push(StartField::Name);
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
    /// order wraps around.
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
            StartField::Start => self.start = cycle(self.start, self.agents + 1),
            StartField::Directory if self.terminal() => {
                self.dir = cycle(self.dir, self.dirs.len());
            }
            StartField::Directory if self.row() == StartRow::Bead => {
                self.worktree = !self.worktree;
            }
            StartField::Prompt => self.prompt = !self.prompt,
            StartField::Directory | StartField::Name => {}
        }
    }

    /// Types a key into the name field.
    fn type_name(&mut self, key: KeyEvent) {
        if let KeyCode::Char(c) = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.insert_name(&c.to_string());
            return;
        }
        self.name.handle_event(&Event::Key(key));
    }

    /// Inserts the characters of `text` that a session name can have
    /// (ASCII letters, digits, `-` and `_`), up to [`NAME_MAX`] characters.
    /// A space becomes `-`. The other characters do not go in.
    pub(super) fn insert_name(&mut self, text: &str) {
        let chars = text.chars().map(|c| if c == ' ' { '-' } else { c });
        for c in chars.filter(|c| is_name_char(*c)) {
            if self.name.value().chars().count() >= NAME_MAX {
                break;
            }
            self.name.handle(InputRequest::InsertChar(c));
        }
    }

    /// The choices of an agent start. A value that is the default of `s`
    /// gives `None`, so that the start is the start of `s`.
    fn choice(&self, agent: Option<String>) -> StartChoice {
        let worktree = (self.row() == StartRow::Bead && self.worktree != self.worktree_default)
            .then_some(self.worktree);
        let name = self.name.value().trim();
        let name = (self.new_worktree() && !name.is_empty()).then(|| name.to_owned());
        StartChoice {
            worktree,
            agent,
            name,
            no_prompt: !self.prompt && self.row() != StartRow::Project,
        }
    }
}

/// True for a character of a session name.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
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
        let (title, default_name) = match self.selected_pr() {
            Some(PrItem::Open(pr)) => {
                let name = session_name_for_review(&self.project.root, pr.number);
                (pr.title.clone(), name)
            }
            Some(PrItem::Gone(gone)) => {
                self.flash(Level::Info, not_listed_text(gone.number));
                return;
            }
            None => {
                let title = self
                    .selected_bead()
                    .map(|b| b.title.clone())
                    .unwrap_or_default();
                (title, session_name_for_bead(id.as_str()))
            }
        };
        let agents = self.agents.len();
        let start = self
            .agents
            .iter()
            .position(|a| a.id == self.default_agent)
            .unwrap_or(0);
        let dirs = self.start_dirs(&id);
        let current = self
            .selected_session()
            .and_then(|s| s.session.worktree.as_ref())
            .map(|tree| tree.path.clone());
        let dir = current
            .and_then(|path| dirs.iter().position(|dir| dir.path == path))
            .unwrap_or(0);
        let worktree = self.project.agent.worktree;
        let default_name = default_name
            .strip_prefix(NAME_PREFIX)
            .map(str::to_owned)
            .unwrap_or(default_name);
        self.overlay = Some(Overlay::StartForm(Box::new(StartForm {
            bead: id,
            title,
            field: StartField::Start,
            agents,
            start: start.min(agents),
            worktree,
            worktree_default: worktree,
            dirs,
            dir,
            name: Input::default(),
            default_name,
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
    /// `←` `→` (also `h` `l` `j` `k` and space outside the name field)
    /// change the value. `⏎` starts. `esc`, and `q` outside the name field,
    /// close the window.
    pub(super) fn on_start_key(
        &mut self,
        mut form: Box<StartForm>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let text = form.field == StartField::Name;
        match key.code {
            KeyCode::Esc => return None,
            KeyCode::Enter => return self.submit_start(*form, cmds),
            KeyCode::Tab | KeyCode::Down => form.step(true),
            KeyCode::BackTab | KeyCode::Up => form.step(false),
            _ if text => form.type_name(key),
            KeyCode::Char('q') => return None,
            KeyCode::Right | KeyCode::Char('l' | 'j' | ' ') => form.change(true),
            KeyCode::Left | KeyCode::Char('h' | 'k') => form.change(false),
            _ => {}
        }
        Some(Overlay::StartForm(form))
    }

    /// Starts the agent or the terminal of the start window. On a row with
    /// a live agent, the start confirmation follows and keeps the choices.
    fn submit_start(&mut self, form: StartForm, cmds: &mut Vec<Cmd>) -> Option<Overlay> {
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
        let agent = self.agents.get(form.start).map(|a| a.id.clone());
        let choice = form.choice(agent);
        self.start_or_ask(form.bead, form.title, choice, cmds);
        self.overlay.take()
    }
}
