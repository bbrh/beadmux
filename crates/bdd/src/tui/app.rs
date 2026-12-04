//! The TUI state, the messages, the commands and the pure update function
//! (ARCHITECTURE 9.1). `update` does no I/O. The executor runs the commands.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use bdd_beads::{
    Bead, BeadDetail, BeadId, BeadStatus, BeadTree, BeadsError, Comment, Marks, TreeFilter,
    TreeRow, TreeState,
};
use bdd_core::AgentStatus;
use bdd_core::config::{PanelView, UiConfig};
use bdd_core::runtime::{PaneCursor, SessionView};
use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::Text;
use tui_input::backend::crossterm::EventHandler;
use tui_input::{Input, InputRequest};

use super::details;
use super::input::{self, AgentInput, ExitKey};
use super::layout::{self, Areas, Panel};
use super::mark::AgentMark;
use super::text;
use crate::context::ToolReport;

/// The largest scroll back in the Agent view, in lines.
pub const MAX_SCROLLBACK: u32 = 10_000;

/// A message to the update function.
#[derive(Debug, Clone)]
pub enum Msg {
    Key(KeyEvent),
    /// Text from a bracketed paste.
    Paste(String),
    Resize(u16, u16),
    /// The clock. It expires messages and updates the agent ages.
    Tick(DateTime<Utc>),
    BeadsLoaded(Result<Vec<Bead>, BeadsError>),
    DetailLoaded(BeadId, Result<Box<LoadedDetail>, BeadsError>),
    Sessions(Arc<Vec<SessionView>>),
    AgentStarted(SessionView),
    AgentFailed {
        bead: BeadId,
        error: String,
    },
    /// An agent action (stop, resume, prompt, attach) is complete.
    ActionDone(String),
    ActionFailed(String),
    PaneFrame {
        name: String,
        scrollback: u32,
        text: Text<'static>,
        /// The pane cursor. The stream reads it only for the live focus.
        cursor: Option<PaneCursor>,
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
}

/// A command for the executor.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Quit,
    Bell,
    ReloadBeads,
    LoadDetail(BeadId),
    StartAgent {
        bead: BeadId,
        title: String,
        size: (u16, u16),
    },
    ResumeAgent {
        name: String,
        size: (u16, u16),
    },
    StopAgent(String),
    SendPrompt {
        name: String,
        text: String,
    },
    /// Gives the terminal to `tmux attach` (the full-screen attach).
    Attach(String),
    /// Adds an input to the input queue of a session (the live focus).
    SendInput {
        name: String,
        input: AgentInput,
    },
    /// Captures the pane of a session for the Agent view, or stops the
    /// capture with `None`.
    StreamPane(Option<StreamTarget>),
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

/// The last pane capture of a session.
#[derive(Debug, Clone)]
pub struct PaneView {
    pub text: Text<'static>,
    pub cursor: Option<PaneCursor>,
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
    Help,
    Filter(Input),
    Prompt {
        bead: BeadId,
        name: String,
        input: Input,
    },
    ConfirmStop {
        bead: BeadId,
        name: String,
    },
    Error {
        title: String,
        body: String,
    },
}

/// The inputs of a new [`App`].
#[derive(Debug, Clone)]
pub struct AppInit {
    /// The workspace label in the tree title.
    pub workspace: String,
    pub tools: ToolReport,
    /// `Err` with the reason when tmux does not work.
    pub tmux: Result<(), String>,
    pub ui: UiConfig,
    pub show_closed: bool,
    pub warnings: Vec<String>,
    pub clock: DateTime<Utc>,
    pub screen: (u16, u16),
}

/// The complete TUI state.
#[derive(Debug)]
pub struct App {
    pub workspace: String,
    pub tools: ToolReport,
    pub tmux: Result<(), String>,
    ui: UiConfig,
    pub clock: DateTime<Utc>,
    pub screen: Rect,
    /// The visible panel of the narrow layout.
    pub panel: Panel,
    narrow_toggled: bool,
    pub tree: Option<BeadTree<AgentMark>>,
    pub tree_state: TreeState,
    pub tree_offset: usize,
    pub filter: TreeFilter,
    pub beads_error: Option<String>,
    pub sessions: Arc<Vec<SessionView>>,
    sessions_seen: bool,
    pub details: HashMap<BeadId, DetailEntry>,
    /// The right panel view that the user selected last.
    pub view: PanelView,
    pub overlay: Option<Overlay>,
    pub flash: Option<Flash>,
    notices: VecDeque<(Level, String)>,
    pub detail_scroll: usize,
    pub agent_scroll: u32,
    pub frames: HashMap<String, PaneView>,
    pub pane_errors: HashMap<String, String>,
    pub starting: HashSet<BeadId>,
    /// The live focus on an agent, if any.
    pub focus: Option<Focus>,
    pub exit_key: ExitKey,
    selected: Option<BeadId>,
    stream: Option<StreamTarget>,
    dirty: bool,
}

impl App {
    pub fn new(init: AppInit) -> Self {
        let exit_key = ExitKey::parse(&init.ui.focus_exit_key);
        let mut app = Self {
            workspace: init.workspace,
            tools: init.tools,
            tmux: init.tmux,
            view: init.ui.default_view,
            ui: init.ui,
            clock: init.clock,
            screen: Rect::new(0, 0, init.screen.0, init.screen.1),
            panel: Panel::Tree,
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
            sessions_seen: false,
            details: HashMap::new(),
            overlay: None,
            flash: None,
            notices: VecDeque::new(),
            detail_scroll: 0,
            agent_scroll: 0,
            frames: HashMap::new(),
            pane_errors: HashMap::new(),
            starting: HashSet::new(),
            focus: None,
            exit_key: exit_key.as_ref().copied().unwrap_or_default(),
            selected: None,
            stream: None,
            dirty: true,
        };
        for warning in init.warnings {
            app.notice(Level::Warn, warning);
        }
        if let Err(e) = exit_key {
            let label = app.exit_key.label();
            app.notice(
                Level::Warn,
                format!("ui.focus_exit_key: {e}. bdd uses {label}."),
            );
        }
        app
    }

    /// Returns true once after each change of the state that needs a draw.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn areas(&self) -> Areas {
        layout::compute(self.screen, self.panel)
    }

    pub fn is_narrow(&self) -> bool {
        layout::is_narrow(self.screen)
    }

    /// True when the right panel is on the screen.
    pub fn right_visible(&self) -> bool {
        !self.is_narrow() || self.panel == Panel::Right
    }

    pub fn selected_id(&self) -> Option<&BeadId> {
        self.tree_state.selected()
    }

    pub fn selected_bead(&self) -> Option<&Bead> {
        self.tree.as_ref()?.bead(self.selected_id()?)
    }

    /// The session of a bead: the live one, else the newest one.
    pub fn session_for(&self, id: &BeadId) -> Option<&SessionView> {
        let mut found: Option<&SessionView> = None;
        for view in self
            .sessions
            .iter()
            .filter(|s| s.session.bead_id == id.as_str())
        {
            found = match found {
                Some(prev) if prev.is_live() && !view.is_live() => Some(prev),
                Some(prev)
                    if prev.is_live() == view.is_live()
                        && prev.session.created_at > view.session.created_at =>
                {
                    Some(prev)
                }
                _ => Some(view),
            };
        }
        found
    }

    pub fn selected_session(&self) -> Option<&SessionView> {
        self.session_for(self.selected_id()?)
    }

    /// The view of the right panel: the selected view when the bead has an
    /// agent session, else Details (ARCHITECTURE 9.3).
    pub fn right_view(&self) -> PanelView {
        if self.selected_session().is_some() {
            self.view
        } else {
            PanelView::Details
        }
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

    /// The number of tree rows on the screen.
    pub fn tree_height(&self) -> usize {
        let height = self.areas().tree.map_or(0, |r| usize::from(r.height));
        height.saturating_sub(usize::from(self.filter_line()))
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

    fn marks(&self) -> Marks<AgentMark> {
        let mut marks: Marks<AgentMark> = HashMap::new();
        for view in self.sessions.iter() {
            marks
                .entry(BeadId::new(view.session.bead_id.clone()))
                .or_default()
                .push(AgentMark(view.status));
        }
        marks
    }

    fn apply_marks(&mut self) {
        let marks = self.marks();
        if let Some(tree) = &mut self.tree {
            tree.set_marks(&marks);
        }
    }

    fn apply_filter(&mut self) {
        if let Some(tree) = &mut self.tree {
            tree.set_filter(&self.filter);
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

    fn with_tree(&mut self, f: impl FnOnce(&mut TreeState, &BeadTree<AgentMark>)) {
        if let Some(tree) = &self.tree {
            f(&mut self.tree_state, tree);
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

    /// Scrolls the right panel. A negative value scrolls up.
    fn scroll(&mut self, delta: isize) {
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

    fn detail_max_scroll(&self) -> usize {
        let Some(id) = self.selected_id() else {
            return 0;
        };
        let (w, h) = self.areas().right_size();
        let lines = details::lines(self, id, w).len();
        lines.saturating_sub(usize::from(h))
    }

    fn on_key(&mut self, key: KeyEvent, cmds: &mut Vec<Cmd>) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if let Some(focus) = &self.focus {
            if self.exit_key.matches(&key) {
                self.focus = None;
            } else if let Some(input) = input::agent_input(&key) {
                let name = focus.name.clone();
                self.send_input(name, input, cmds);
            }
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            cmds.push(Cmd::Quit);
            return;
        }
        match self.overlay.take() {
            Some(overlay) => self.overlay = self.on_overlay_key(overlay, key, cmds),
            None if ctrl => match key.code {
                KeyCode::Char('u') => self.scroll(-self.page() / 2),
                KeyCode::Char('d') => self.scroll(self.page() / 2),
                _ => {}
            },
            None => self.on_normal_key(key.code, cmds),
        }
    }

    /// Sends an input to the focused agent. Input brings the Agent view
    /// back to the live end.
    fn send_input(&mut self, name: String, input: AgentInput, cmds: &mut Vec<Cmd>) {
        self.agent_scroll = 0;
        cmds.push(Cmd::SendInput { name, input });
    }

    /// Inserts pasted text into the open input. A line break becomes a
    /// space, so a paste cannot send a prompt. With the live focus, the
    /// text goes to the agent as one paste.
    fn on_paste(&mut self, pasted: String, cmds: &mut Vec<Cmd>) {
        if let Some(focus) = &self.focus {
            let name = focus.name.clone();
            self.send_input(name, AgentInput::Paste(pasted), cmds);
            return;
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
            Some(Overlay::Prompt { input, .. }) => insert(input),
            _ => {}
        }
    }

    fn on_overlay_key(
        &mut self,
        overlay: Overlay,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match overlay {
            Overlay::Help | Overlay::Error { .. } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '?') => None,
                _ => Some(overlay),
            },
            Overlay::Filter(mut input) => match key.code {
                KeyCode::Esc => {
                    self.filter.query.clear();
                    self.apply_filter();
                    None
                }
                KeyCode::Enter => None,
                KeyCode::Up => {
                    self.with_tree(TreeState::up);
                    Some(Overlay::Filter(input))
                }
                KeyCode::Down => {
                    self.with_tree(TreeState::down);
                    Some(Overlay::Filter(input))
                }
                _ => {
                    if input.handle_event(&Event::Key(key)).is_some() {
                        self.filter.query = input.value().to_owned();
                        self.apply_filter();
                    }
                    Some(Overlay::Filter(input))
                }
            },
            Overlay::Prompt {
                bead,
                name,
                mut input,
            } => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => {
                    let text = input.value().trim().to_owned();
                    if text.is_empty() {
                        return Some(Overlay::Prompt { bead, name, input });
                    }
                    self.flash(Level::Info, format!("Sending the prompt to {bead}…"));
                    cmds.push(Cmd::SendPrompt { name, text });
                    None
                }
                _ => {
                    input.handle_event(&Event::Key(key));
                    Some(Overlay::Prompt { bead, name, input })
                }
            },
            Overlay::ConfirmStop { bead, name } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.flash(Level::Info, format!("Stopping the agent on {bead}…"));
                    cmds.push(Cmd::StopAgent(name));
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => Some(Overlay::ConfirmStop { bead, name }),
            },
        }
    }

    fn on_normal_key(&mut self, code: KeyCode, cmds: &mut Vec<Cmd>) {
        let right_focus = self.is_narrow() && self.panel == Panel::Right;
        match code {
            KeyCode::Char('q') => cmds.push(Cmd::Quit),
            KeyCode::Esc => self.escape(),
            KeyCode::Char('j') | KeyCode::Down if right_focus => self.scroll(1),
            KeyCode::Char('k') | KeyCode::Up if right_focus => self.scroll(-1),
            KeyCode::Char('j') | KeyCode::Down => self.with_tree(TreeState::down),
            KeyCode::Char('k') | KeyCode::Up => self.with_tree(TreeState::up),
            KeyCode::Char('h') | KeyCode::Left => self.with_tree(TreeState::collapse_or_parent),
            KeyCode::Char('l') | KeyCode::Right => self.with_tree(TreeState::expand),
            KeyCode::Char(' ') => self.with_tree(TreeState::toggle),
            KeyCode::Char('g') | KeyCode::Home => self.with_tree(TreeState::top),
            KeyCode::Char('G') | KeyCode::End => self.with_tree(TreeState::bottom),
            KeyCode::PageUp => self.scroll(-self.page()),
            KeyCode::PageDown => self.scroll(self.page()),
            KeyCode::Char('/') => {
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
            }
            KeyCode::Char('n') => self.jump_waiting(true),
            KeyCode::Char('N') => self.jump_waiting(false),
            KeyCode::Tab | KeyCode::BackTab => self.tab(),
            KeyCode::Char('s') => self.start_agent(cmds),
            KeyCode::Enter => self.enter(),
            KeyCode::Char('f') => self.attach(cmds),
            KeyCode::Char('p') => self.open_prompt(),
            KeyCode::Char('x') => self.confirm_stop(),
            KeyCode::Char('r') => self.resume(cmds),
            KeyCode::Char('R') => {
                for entry in self.details.values_mut() {
                    entry.key = None;
                }
                self.flash(Level::Info, "Reloading the beads…");
                cmds.push(Cmd::ReloadBeads);
            }
            KeyCode::Char('?') => self.overlay = Some(Overlay::Help),
            _ => {}
        }
    }

    fn escape(&mut self) {
        if self.right_visible() && self.right_view() == PanelView::Agent && self.agent_scroll > 0 {
            self.agent_scroll = 0;
        } else if self.is_narrow() && self.panel == Panel::Right {
            self.panel = Panel::Tree;
        } else if !self.filter.query.is_empty() {
            self.filter.query.clear();
            self.apply_filter();
        }
    }

    fn jump_waiting(&mut self, forward: bool) {
        let waiting = |m: &AgentMark| m.status() == AgentStatus::Waiting;
        let mut found = false;
        self.with_tree(|state, tree| {
            found = if forward {
                state.next_marked(tree, waiting)
            } else {
                state.prev_marked(tree, waiting)
            };
        });
        if !found {
            self.flash(Level::Info, "No agent waits for input.");
        }
    }

    fn tab(&mut self) {
        let has_session = self.selected_session().is_some();
        if self.is_narrow() {
            match self.panel {
                Panel::Tree => {
                    self.panel = Panel::Right;
                    self.narrow_toggled = false;
                }
                Panel::Right if has_session && !self.narrow_toggled => {
                    self.toggle_view();
                    self.narrow_toggled = true;
                }
                Panel::Right => self.panel = Panel::Tree,
            }
        } else if has_session {
            self.toggle_view();
        } else if let Some(id) = self.selected_id() {
            let text = format!("No agent on {id}. Press s to start one.");
            self.flash(Level::Info, text);
        }
    }

    fn toggle_view(&mut self) {
        self.view = match self.view {
            PanelView::Agent => PanelView::Details,
            PanelView::Details => PanelView::Agent,
        };
    }

    fn show_agent(&mut self) {
        self.view = PanelView::Agent;
        if self.is_narrow() {
            self.panel = Panel::Right;
            self.narrow_toggled = true;
        }
    }

    fn start_agent(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.require_tmux() {
            return;
        }
        let Some(bead) = self.selected_bead() else {
            return;
        };
        let (id, title) = (bead.id.clone(), bead.title.clone());
        if self.session_for(&id).is_some_and(SessionView::is_live) {
            self.flash(
                Level::Info,
                format!("An agent already runs on {id}. Press ⏎ to focus it."),
            );
            return;
        }
        if !self.starting.insert(id.clone()) {
            self.flash(Level::Info, format!("The agent on {id} is starting."));
            return;
        }
        self.show_agent();
        self.flash(Level::Info, format!("Starting an agent on {id}…"));
        cmds.push(Cmd::StartAgent {
            bead: id,
            title,
            size: self.pane_size(),
        });
    }

    /// Enter: gives the live focus to the agent of the selected bead. For a
    /// bead without a live agent, Enter expands or collapses the children,
    /// or shows how to start or resume an agent.
    fn enter(&mut self) {
        let Some(id) = self.selected_id().cloned() else {
            return;
        };
        let session = self
            .session_for(&id)
            .map(|s| (s.session.name.clone(), s.is_live()));
        if let Some((name, true)) = session {
            if self.require_tmux() {
                self.agent_scroll = 0;
                self.show_agent();
                self.focus = Some(Focus { bead: id, name });
            }
            return;
        }
        if self.current_row().is_some_and(|r| r.has_children) {
            self.with_tree(TreeState::toggle);
            return;
        }
        self.no_live_agent(&id, session.is_some());
    }

    /// `f`: the full-screen attach to the agent of the selected bead.
    fn attach(&mut self, cmds: &mut Vec<Cmd>) {
        let Some(id) = self.selected_id().cloned() else {
            return;
        };
        match self
            .session_for(&id)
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
            self.flash(
                Level::Info,
                format!("The agent on {id} exited. Press r to resume it."),
            );
        } else if self.require_tmux() {
            self.flash(
                Level::Info,
                format!("No agent on {id}. Press s to start one."),
            );
        }
    }

    /// The selected bead and its live session name, or a message.
    fn live_session(&mut self) -> Option<(BeadId, String)> {
        if !self.require_tmux() {
            return None;
        }
        let id = self.selected_id()?.clone();
        let text = match self.session_for(&id) {
            Some(s) if s.is_live() => return Some((id, s.session.name.clone())),
            Some(_) => format!("The agent on {id} exited. Press r to resume it."),
            None => format!("No agent on {id}. Press s to start one."),
        };
        self.flash(Level::Info, text);
        None
    }

    fn open_prompt(&mut self) {
        if let Some((bead, name)) = self.live_session() {
            self.overlay = Some(Overlay::Prompt {
                bead,
                name,
                input: Input::default(),
            });
        }
    }

    fn confirm_stop(&mut self) {
        if let Some((bead, name)) = self.live_session() {
            self.overlay = Some(Overlay::ConfirmStop { bead, name });
        }
    }

    fn resume(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.require_tmux() {
            return;
        }
        let Some(id) = self.selected_id().cloned() else {
            return;
        };
        let session = self
            .session_for(&id)
            .map(|s| (s.session.name.clone(), s.is_live()));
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
            None => self.flash(
                Level::Info,
                format!("No agent on {id}. Press s to start one."),
            ),
        }
    }

    fn on_beads(&mut self, result: Result<Vec<Bead>, BeadsError>) {
        match result {
            Ok(beads) => {
                let first = self.tree.is_none();
                let tree = BeadTree::build(beads, &self.filter, &self.marks());
                if first {
                    for bead in tree.beads() {
                        let open = bead.status != BeadStatus::Closed;
                        if open && tree.children(&bead.id).next().is_some() {
                            self.tree_state.set_expanded(bead.id.clone(), true);
                        }
                    }
                }
                self.tree = Some(tree);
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
        let newly_waiting: Vec<String> =
            list.iter()
                .filter(|s| s.status == AgentStatus::Waiting)
                .filter(|s| {
                    !self.sessions.iter().any(|o| {
                        o.session.name == s.session.name && o.status == AgentStatus::Waiting
                    })
                })
                .map(|s| s.session.bead_id.clone())
                .collect();
        if self.sessions_seen && !newly_waiting.is_empty() {
            if self.ui.bell_on_waiting {
                cmds.push(Cmd::Bell);
            }
            let text = format!(
                "{} waits for input. Press n to go there.",
                newly_waiting.join(", ")
            );
            self.flash(Level::Warn, text);
        }
        for view in list.iter().filter(|s| s.is_live()) {
            self.starting
                .remove(&BeadId::new(view.session.bead_id.clone()));
        }
        self.sessions = list;
        self.sessions_seen = true;
        self.apply_marks();
    }

    fn on_started(&mut self, view: SessionView) {
        let bead = BeadId::new(view.session.bead_id.clone());
        self.starting.remove(&bead);
        let name = view.session.name.clone();
        let mut list: Vec<SessionView> = self.sessions.as_ref().clone();
        list.retain(|s| s.session.name != name);
        list.push(view);
        self.sessions = Arc::new(list);
        self.apply_marks();
        self.flash(
            Level::Info,
            format!("The agent on {bead} started in {name}."),
        );
    }

    /// Makes the derived state agree with the state: the selection, the
    /// detail load and the pane stream.
    fn sync(&mut self, cmds: &mut Vec<Cmd>) {
        let index = match &self.tree {
            Some(tree) => self.tree_state.sync(tree),
            None => None,
        };
        let selected = self.tree_state.selected().cloned();
        if selected != self.selected {
            self.detail_scroll = 0;
            self.agent_scroll = 0;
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
        self.sync_focus();
        self.sync_detail(cmds);
        self.sync_stream(cmds);
    }

    /// Keeps the live focus on a live agent of the selected bead, with the
    /// Agent view on the screen. Ends the focus with a message when the
    /// agent exits or goes away.
    fn sync_focus(&mut self) {
        let Some(focus) = &self.focus else {
            return;
        };
        let session = self.sessions.iter().find(|s| s.session.name == focus.name);
        let text = match session {
            None => format!("The session {} is gone.", focus.name),
            Some(s) if !s.is_live() => format!("The agent on {} exited.", focus.bead),
            Some(_) if self.selected_id() != Some(&focus.bead) => {
                format!("{} is not in the tree.", focus.bead)
            }
            Some(_) => {
                self.view = PanelView::Agent;
                if self.is_narrow() {
                    self.panel = Panel::Right;
                }
                return;
            }
        };
        self.focus = None;
        self.flash(Level::Warn, format!("{text} The keys go to bdd again."));
    }

    fn scroll_tree_to(&mut self, index: usize) {
        let height = self.tree_height().max(1);
        if index < self.tree_offset {
            self.tree_offset = index;
        } else if index >= self.tree_offset + height {
            self.tree_offset = index + 1 - height;
        }
        let rows = self.rows().len();
        self.tree_offset = self.tree_offset.min(rows.saturating_sub(height));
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

    fn sync_stream(&mut self, cmds: &mut Vec<Cmd>) {
        let target = if self.right_visible() && self.right_view() == PanelView::Agent {
            self.selected_session().map(|s| StreamTarget {
                name: s.session.name.clone(),
                size: self.pane_size(),
                scrollback: self.agent_scroll,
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

/// Applies one message to the state and returns the commands to run.
pub fn update(app: &mut App, msg: Msg) -> Vec<Cmd> {
    let mut cmds = Vec::new();
    let mut changed = true;
    match msg {
        Msg::Key(key) => app.on_key(key, &mut cmds),
        Msg::Paste(text) => app.on_paste(text, &mut cmds),
        Msg::Resize(w, h) => app.screen = Rect::new(0, 0, w, h),
        Msg::Tick(now) => {
            let age = app.age_label();
            app.clock = now;
            let expired = app.expire_flash();
            changed = expired || app.age_label() != age;
        }
        Msg::BeadsLoaded(result) => app.on_beads(result),
        Msg::DetailLoaded(id, result) => app.on_detail(id, result),
        Msg::Sessions(list) => app.on_sessions(list, &mut cmds),
        Msg::AgentStarted(view) => app.on_started(view),
        Msg::AgentFailed { bead, error } => {
            app.starting.remove(&bead);
            let title = format!("Cannot start an agent on {bead}");
            if app.focus.is_some() {
                // A dialog would take keys from the agent.
                app.flash(Level::Error, format!("{title}: {error}"));
            } else {
                app.overlay = Some(Overlay::Error { title, body: error });
            }
        }
        Msg::ActionDone(text) => app.flash(Level::Info, text),
        Msg::ActionFailed(text) => app.flash(Level::Error, text),
        Msg::PaneFrame {
            name,
            scrollback,
            text,
            cursor,
        } => {
            let current = app
                .stream
                .as_ref()
                .is_some_and(|t| t.name == name && t.scrollback == scrollback);
            if current {
                app.pane_errors.remove(&name);
                app.frames.insert(name, PaneView { text, cursor });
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
    }
    app.sync(&mut cmds);
    app.dirty |= changed;
    cmds
}

#[cfg(test)]
mod tests;
