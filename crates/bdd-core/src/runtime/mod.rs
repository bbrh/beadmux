//! The agent runtime: start, stop, resume and monitor agent sessions.
//!
//! WAVE 2 CONTRACT. The public signatures in this file are the interface
//! between the runtime and the TUI. Do not change a public signature without
//! an agreement with the TUI owner.
//!
//! One async mutex serializes the monitor ticks and the operations that
//! change sessions, so a tick never sees a half-done start or stop. A start
//! with a git worktree releases the mutex while git works, and reserves the
//! session name for this time. The session store is read again at each tick,
//! so sessions that a second `bdd` process starts or stops become visible.
//!
//! A bead can have more than one agent session. The sessions are
//! `bdd-<id>`, then `bdd-<id>-2`, `bdd-<id>-3`: a new session gets the first
//! name that has no live tmux session and no record of a different bead. The
//! user option `@bdd_bead` gives the bead of a session, never the name.
//!
//! A project session has no bead. It runs in the project root, and its
//! names are `bdd-root-<project directory>`, then `-2`, `-3` and so on. It has
//! no `@bdd_bead` option.

mod monitor;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use bdd_tmux::{
    CaptureOpts, NewSession, OPTION_AGENT, OPTION_BEAD, OPTION_PROJECT, PaneInfo, Tmux,
};
pub use bdd_tmux::{PaneCursor, PaneState};
use chrono::{DateTime, Utc};
use tokio::sync::{Mutex, Notify, watch};
use uuid::Uuid;

use crate::agent::hook::delete_hook_record;
use crate::agent::launch::{LaunchMode, LaunchPlan, LaunchRequest};
use crate::agent::prompt::BeadBrief;
use crate::error::{CoreError, io_err};
use crate::paths::canonical_path;
use crate::{
    AgentRegistry, AgentSession, AgentStatus, Config, Paths, Result, SessionStore, StatusTracker,
    WorktreeState, is_valid_session_name, session_name_for_bead, session_name_for_project,
    tmux_conf, worktree,
};

/// The user option that holds the agent session id. A second `bdd` process
/// reads it when it adopts a session without a record.
pub const OPTION_AGENT_SESSION: &str = "@bdd_agent_session";
/// The user option that holds the directory where the agent runs.
pub const OPTION_WORKDIR: &str = "@bdd_workdir";
/// The user option that holds the git worktree directory of the session.
pub const OPTION_WORKTREE: &str = "@bdd_worktree";
/// The user option that holds the branch of the git worktree.
pub const OPTION_BRANCH: &str = "@bdd_branch";

/// The default time between two monitor ticks.
pub const DEFAULT_MONITOR_INTERVAL: Duration = Duration::from_secs(1);

/// The fixed inputs of a runtime.
#[derive(Debug, Clone)]
pub struct RuntimeOptions {
    /// The tmux socket name (`tmux -L <socket>`).
    pub tmux_socket: String,
    /// The absolute path of the `bdd` executable. Hook commands call it.
    pub bdd_exe: PathBuf,
    /// The directory that contains the workspace. Agents start here.
    pub project_root: PathBuf,
    /// The beads workspace directory (the `path` of `bd where`).
    pub workspace: PathBuf,
    /// The time between two monitor ticks. The default is 1 second.
    pub monitor_interval: Duration,
}

/// The options of [`Runtime::start_agent_with`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartOptions {
    /// The pane size (columns, rows).
    pub size: (u16, u16),
    /// `Some(true)` starts the agent in a new git worktree, `Some(false)` in
    /// the project root. `None` uses the setting `agent.worktree`.
    pub worktree: Option<bool>,
    /// Start the agent also when the bead has a live session already.
    pub allow_more: bool,
}

/// The result of [`Runtime::start_agent_with`].
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    /// The new session.
    pub view: SessionView,
    /// A problem that did not stop the start.
    pub warning: Option<StartWarning>,
}

/// A problem that does not stop a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartWarning {
    /// The setting `agent.worktree` asks for a worktree, but the project root
    /// is not in a git repository. The agent runs in the project root.
    NotGitRepository,
}

impl fmt::Display for StartWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotGitRepository => f.write_str(
                "the project root is not in a git repository, so the agent runs there \
                 without a worktree. Set agent.worktree = false to stop this warning",
            ),
        }
    }
}

/// Where a new session runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorktreeMode {
    /// In the project root.
    Off,
    /// In a new git worktree. Outside git, in the project root with
    /// [`StartWarning::NotGitRepository`].
    Preferred,
    /// In a new git worktree. Outside git, the start fails with
    /// [`CoreError::NotGitRepository`].
    Required,
}

/// One agent session with its current status.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionView {
    pub session: AgentSession,
    pub status: AgentStatus,
    /// A tmux client is attached to the session.
    pub attached: bool,
    /// The time of the last agent activity: the last hook event of the
    /// current run, else the end or the start of the run.
    pub last_activity: DateTime<Utc>,
    /// The git state of the worktree of the session. `None` when the session
    /// has no worktree, or before the first check.
    pub worktree_state: Option<WorktreeState>,
}

impl SessionView {
    /// The tmux session exists and its pane is not dead.
    pub fn is_live(&self) -> bool {
        !matches!(self.status, AgentStatus::Exited { .. })
    }
}

/// What to capture from the pane of a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureRequest {
    /// Keep the ANSI escape codes (for the Agent view).
    pub ansi: bool,
    /// The number of history lines above the visible screen. 0 means only
    /// the visible screen.
    pub scrollback: u32,
}

/// The runtime of the agent sessions of one workspace. Cheap to clone.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

struct Inner {
    paths: Paths,
    config: Config,
    agents: AgentRegistry,
    /// The options, with canonical `workspace` and `project_root`.
    options: RuntimeOptions,
    /// The canonical workspace path as text: the value of `@bdd_project`.
    project_key: String,
    tmux: Tmux,
    store: SessionStore,
    sessions: watch::Sender<Arc<Vec<SessionView>>>,
    state: Mutex<State>,
    /// The session names of starts that wait for git, with their bead ids.
    /// A plain mutex, so that [`Reservation`] can release a name on drop.
    reserved: std::sync::Mutex<HashMap<String, String>>,
    /// Serializes the git work of starts, so that two starts do not choose
    /// the same branch.
    git: Mutex<()>,
    /// The result of the last worktree check of each session, by session
    /// name. A plain mutex: no lock holder waits for git or tmux.
    worktree_states: std::sync::Mutex<HashMap<String, monitor::CheckedWorktree>>,
    /// Starts a worktree check of the monitor before its next interval.
    worktree_wake: Notify,
}

/// A session name that a start holds while git works. Drop releases it,
/// also when the caller drops the start future.
struct Reservation<'a> {
    inner: &'a Inner,
    name: String,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.inner.reserved_names().remove(&self.name);
    }
}

impl Inner {
    fn reserved_names(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.reserved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn worktree_states(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, monitor::CheckedWorktree>> {
        self.worktree_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Default)]
struct State {
    /// The pane list of the last tick, all workspaces.
    panes: Vec<PaneInfo>,
    trackers: HashMap<String, StatusTracker>,
}

impl Runtime {
    /// Opens the runtime: loads the session store, reads tmux, reconciles
    /// them (ARCHITECTURE 10.2 step 6) and publishes the first session list.
    /// The tmux client reads `<data>/tmux.conf` unless `tmux.user_config`
    /// is true (see [`crate::tmux_conf`]).
    pub async fn open(
        paths: Paths,
        config: Config,
        agents: AgentRegistry,
        options: RuntimeOptions,
    ) -> Result<Runtime> {
        let tmux = tmux_conf::configure(&paths, &config, Tmux::new(options.tmux_socket.clone()))?;
        Self::open_with_tmux(paths, config, agents, options, tmux).await
    }

    /// Like [`Runtime::open`], with a tmux client from the caller, for
    /// example one with a tmux configuration file. The socket of `tmux`
    /// applies, not `options.tmux_socket`.
    pub async fn open_with_tmux(
        paths: Paths,
        config: Config,
        agents: AgentRegistry,
        options: RuntimeOptions,
        tmux: Tmux,
    ) -> Result<Runtime> {
        let workspace = canonical_path(&options.workspace);
        let project_key = workspace
            .to_str()
            .ok_or_else(|| CoreError::NonUtf8Path(workspace.clone()))?
            .to_owned();
        let options = RuntimeOptions {
            tmux_socket: tmux.socket().to_owned(),
            project_root: canonical_path(&options.project_root),
            workspace,
            ..options
        };
        let store = SessionStore::for_workspace(&paths, &options.workspace);
        let (sessions, _) = watch::channel(Arc::new(Vec::new()));
        let runtime = Runtime {
            inner: Arc::new(Inner {
                paths,
                config,
                agents,
                options,
                project_key,
                tmux,
                store,
                sessions,
                state: Mutex::new(State::default()),
                reserved: std::sync::Mutex::new(HashMap::new()),
                git: Mutex::new(()),
                worktree_states: std::sync::Mutex::new(HashMap::new()),
                worktree_wake: Notify::new(),
            }),
        };
        runtime.refresh().await?;
        Ok(runtime)
    }

    /// The current session list. It changes when a session starts, stops or
    /// changes its status.
    pub fn sessions(&self) -> watch::Receiver<Arc<Vec<SessionView>>> {
        self.inner.sessions.subscribe()
    }

    /// Starts the monitor loop (tmux liveness, hook records, pane parsing)
    /// and the worktree checks (see [`Runtime::refresh_worktrees`]). The
    /// checks run every 5 seconds, and when a session with a worktree starts
    /// or changes to `Idle` or `Exited`. The loops publish changes through
    /// `sessions()`. Abort the handle to stop them.
    pub fn spawn_monitor(&self) -> tokio::task::JoinHandle<()> {
        let runtime = self.clone();
        // One task polls both loops, so one abort stops both. A tick does not
        // wait for git.
        tokio::spawn(async move {
            tokio::join!(runtime.clone().monitor_loop(), runtime.worktree_loop());
        })
    }

    /// Runs one monitor tick now and publishes the result.
    pub async fn refresh(&self) -> Result<()> {
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, true).await
    }

    /// Reads the git state of the worktree of each session now, and
    /// publishes it in [`SessionView::worktree_state`] (ARCHITECTURE 8.9).
    /// git runs without the lock of the monitor. A missing worktree or a git
    /// error gives [`WorktreeState::Unknown`] and a log entry, not an error.
    pub async fn refresh_worktrees(&self) {
        self.check_worktrees().await;
    }

    /// Starts an agent on a bead. `size` is the pane size (columns, rows).
    /// Refuses when a live session for the bead exists. The setting
    /// `agent.worktree` decides about a git worktree. A [`StartWarning`]
    /// goes only to the log. The prompt has only the title, so the agent
    /// reads and claims the bead itself.
    pub async fn start_agent(
        &self,
        bead_id: &str,
        bead_title: &str,
        size: (u16, u16),
    ) -> Result<SessionView> {
        let options = StartOptions {
            size,
            ..StartOptions::default()
        };
        let bead = BeadBrief::title_only(bead_title);
        let started = self.start_agent_with(bead_id, &bead, options).await?;
        Ok(started.view)
    }

    /// Starts an agent on a bead with [`StartOptions`].
    ///
    /// Without `allow_more`, a live session of the bead gives
    /// [`CoreError::SessionLive`]. With a worktree, the agent runs in
    /// `<project root>/.bdd/worktrees/<session name>` (see
    /// [`crate::worktree`]), and the record has the worktree and its branch.
    /// When only the setting `agent.worktree` asks for a worktree and the
    /// project root is not in a git repository, the agent runs in the project
    /// root and the result has [`StartWarning::NotGitRepository`].
    /// An empty bead id gives [`CoreError::EmptyBeadId`].
    ///
    /// `bead` gives the bead content and the claim result for the prompt
    /// (see [`crate::agent::prompt`]). The runtime does not run `bd`.
    pub async fn start_agent_with(
        &self,
        bead_id: &str,
        bead: &BeadBrief,
        options: StartOptions,
    ) -> Result<Started> {
        if bead_id.is_empty() {
            return Err(CoreError::EmptyBeadId);
        }
        let mode = match options.worktree {
            Some(true) => WorktreeMode::Required,
            Some(false) => WorktreeMode::Off,
            None if self.inner.config.agent.worktree => WorktreeMode::Preferred,
            None => WorktreeMode::Off,
        };
        let base = session_name_for_bead(bead_id);
        let (size, allow_more) = (options.size, options.allow_more);
        self.start(bead_id, bead, base, mode, size, allow_more)
            .await
    }

    /// Starts a project session: an agent in the project root, without a
    /// bead. `size` is the pane size (columns, rows).
    ///
    /// The agent gets no prompt, so the operator types the first prompt. The
    /// session never has a worktree. The launch ignores the configured
    /// `args` and `permission_mode`, so the permission checks of the agent
    /// stay on (see [`crate::agent::launch`]). Without `allow_more`, a live
    /// project session gives [`CoreError::SessionLive`].
    pub async fn start_project_session(
        &self,
        size: (u16, u16),
        allow_more: bool,
    ) -> Result<SessionView> {
        let base = session_name_for_project(&self.inner.options.project_root);
        let started = self
            .start(
                "",
                &BeadBrief::default(),
                base,
                WorktreeMode::Off,
                size,
                allow_more,
            )
            .await?;
        Ok(started.view)
    }

    /// Starts an agent session. An empty `bead_id` gives a project session.
    /// `base` is the first session name to try.
    async fn start(
        &self,
        bead_id: &str,
        bead: &BeadBrief,
        base: String,
        mode: WorktreeMode,
        size: (u16, u16),
        allow_more: bool,
    ) -> Result<Started> {
        let inner = &self.inner;
        let mut state = inner.state.lock().await;
        self.tick(&mut state, false).await?;
        if !allow_more {
            self.refuse_live_bead(bead_id)?;
        }
        let name = self.free_session_name(&state, &base, bead_id);
        let mut warning = None;
        let (workdir, worktree) = if mode == WorktreeMode::Off {
            (inner.options.project_root.clone(), None)
        } else {
            // git can take seconds, so the monitor runs while git works.
            inner
                .reserved_names()
                .insert(name.clone(), bead_id.to_owned());
            let reservation = Reservation {
                inner,
                name: name.clone(),
            };
            drop(state);
            let git = inner.git.lock().await;
            let prepared = worktree::prepare(&inner.options.project_root, &name, bead_id).await;
            drop(git);
            state = inner.state.lock().await;
            drop(reservation);
            let prepared = match prepared {
                Ok(prepared) => Some(prepared),
                Err(CoreError::NotGitRepository { dir }) if mode == WorktreeMode::Preferred => {
                    tracing::warn!(dir = %dir.display(), "not in a git repository: no worktree");
                    warning = Some(StartWarning::NotGitRepository);
                    None
                }
                Err(err) => return Err(err),
            };
            // A second process can have used the name in the meantime.
            self.tick(&mut state, false).await?;
            if !allow_more {
                self.refuse_live_bead(bead_id)?;
            }
            if !self.name_is_free(&state, &name, bead_id) {
                return Err(bdd_tmux::TmuxError::DuplicateSession(name).into());
            }
            match prepared {
                Some(prepared) => (prepared.workdir, Some(prepared.worktree)),
                None => (inner.options.project_root.clone(), None),
            }
        };
        self.clear_dead_session(&state, &name).await?;

        let agent = inner.config.agent.default.clone();
        let def = inner.agents.require(&agent)?;
        let agent_config = inner.config.agent_config(&agent);
        let agent_session_id = Uuid::new_v4();
        let plan = LaunchPlan::build(&LaunchRequest {
            def,
            config: &agent_config,
            paths: &inner.paths,
            bead_id,
            bead,
            session_name: &name,
            agent_session_id,
            project_root: &workdir,
            workspace: &inner.options.workspace,
            bdd_exe: &inner.options.bdd_exe,
            mode: LaunchMode::Start,
        })?;
        plan.write_settings()?;
        delete_hook_record(&inner.paths, &name)?;

        let record = AgentSession {
            name: name.clone(),
            bead_id: bead_id.to_owned(),
            agent: agent.clone(),
            workdir: plan.workdir.clone(),
            agent_session_id: Some(agent_session_id),
            created_at: Utc::now(),
            resumed_at: None,
            ended_at: None,
            exit_code: None,
            worktree,
        };
        self.new_session(&record, plan, size).await?;
        inner.store.update(|records| {
            records.retain(|r| r.name != record.name);
            records.push(record.clone());
        })?;
        let project = record.is_project();
        tracing::info!(session = %name, bead = bead_id, project, "agent started");
        self.tick(&mut state, false).await?;
        let view = self
            .view(&name)
            .ok_or_else(|| CoreError::UnknownSession(name.clone()))?;
        Ok(Started { view, warning })
    }

    /// Starts an exited session again with `--resume`.
    pub async fn resume_agent(&self, name: &str, size: (u16, u16)) -> Result<SessionView> {
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, false).await?;
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        if view.is_live() {
            return Err(CoreError::SessionLive {
                name: name.to_owned(),
                bead_id: view.session.bead_id,
            });
        }
        let agent_session_id = view
            .session
            .agent_session_id
            .ok_or_else(|| CoreError::NoAgentSessionId(name.to_owned()))?;
        if !view.session.workdir.is_dir() {
            return Err(CoreError::WorkdirMissing {
                name: name.to_owned(),
                path: view.session.workdir,
            });
        }
        self.clear_dead_session(&state, name).await?;

        let inner = &self.inner;
        let mut record = view.session;
        let def = inner.agents.require(&record.agent)?;
        let agent_config = inner.config.agent_config(&record.agent);
        // The agent finds its old session only in the old working directory.
        let plan = LaunchPlan::build(&LaunchRequest {
            def,
            config: &agent_config,
            paths: &inner.paths,
            bead_id: &record.bead_id,
            bead: &BeadBrief::default(),
            session_name: name,
            agent_session_id,
            project_root: &record.workdir,
            workspace: &inner.options.workspace,
            bdd_exe: &inner.options.bdd_exe,
            mode: LaunchMode::Resume,
        })?;
        plan.write_settings()?;
        delete_hook_record(&inner.paths, name)?;

        record.resumed_at = Some(Utc::now());
        record.ended_at = None;
        record.exit_code = None;
        self.new_session(&record, plan, size).await?;
        inner.store.update(
            |records| match records.iter_mut().find(|r| r.name == record.name) {
                Some(stored) => {
                    stored.resumed_at = record.resumed_at;
                    stored.ended_at = None;
                    stored.exit_code = None;
                }
                None => records.push(record.clone()),
            },
        )?;
        tracing::info!(session = name, "agent resumed");
        self.tick(&mut state, false).await?;
        self.view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))
    }

    /// Kills the tmux session. The record stays, with the status `Exited`.
    pub async fn stop_agent(&self, name: &str) -> Result<()> {
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, false).await?;
        if self.view(name).is_none() {
            return Err(CoreError::UnknownSession(name.to_owned()));
        }
        self.kill_own_session(&state, name).await?;
        let now = Utc::now();
        self.inner.store.update(|records| {
            if let Some(record) = records.iter_mut().find(|r| r.name == name) {
                record.ended_at.get_or_insert(now);
            }
        })?;
        tracing::info!(session = name, "agent stopped");
        self.tick(&mut state, false).await
    }

    /// Removes the record of an exited session.
    pub async fn forget_session(&self, name: &str) -> Result<()> {
        // The name becomes part of file paths below.
        if !is_valid_session_name(name) {
            return Err(CoreError::InvalidSessionName(name.to_owned()));
        }
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, false).await?;
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        if view.is_live() {
            return Err(CoreError::SessionLive {
                name: name.to_owned(),
                bead_id: view.session.bead_id,
            });
        }
        // A dead pane that stays in tmux would come back as an adopted session.
        self.kill_own_session(&state, name).await?;
        self.inner
            .store
            .update(|records| records.retain(|r| r.name != name))?;
        delete_hook_record(&self.inner.paths, name)?;
        let dir = self.inner.paths.session_dir(name);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_err("delete", dir)(err)),
        }
        state.trackers.remove(name);
        tracing::info!(session = name, "agent session forgotten");
        self.tick(&mut state, false).await
    }

    /// Types a prompt into the agent and presses Enter.
    pub async fn send_prompt(&self, name: &str, text: &str) -> Result<()> {
        let view = self.live_view(name)?;
        let delay = self
            .inner
            .agents
            .get(&view.session.agent)
            .map_or(150, |def| def.launch.send_enter_delay_ms);
        self.inner
            .tmux
            .send_text(name, text, Duration::from_millis(delay))
            .await?;
        Ok(())
    }

    /// Sends named keys to a live agent, for example `Enter`, `BTab` or
    /// `C-c`.
    pub async fn send_keys(&self, name: &str, keys: &[&str]) -> Result<()> {
        self.live_view(name)?;
        self.inner.tmux.send_keys(name, keys).await?;
        Ok(())
    }

    /// Types text into a live agent. No `Enter` follows.
    pub async fn send_literal(&self, name: &str, text: &str) -> Result<()> {
        self.live_view(name)?;
        self.inner.tmux.send_literal(name, text).await?;
        Ok(())
    }

    /// Pastes text into a live agent as one bracketed paste.
    pub async fn paste(&self, name: &str, text: &str) -> Result<()> {
        self.live_view(name)?;
        self.inner.tmux.paste(name, text).await?;
        Ok(())
    }

    /// Captures the pane of a session.
    pub async fn capture(&self, name: &str, request: CaptureRequest) -> Result<String> {
        let opts = self.capture_opts(name, request)?;
        Ok(self.inner.tmux.capture(name, &opts).await?)
    }

    /// Captures the pane of a session, its cursor and its screen, with one
    /// tmux call.
    pub async fn capture_with_state(
        &self,
        name: &str,
        request: CaptureRequest,
    ) -> Result<(String, PaneState)> {
        let opts = self.capture_opts(name, request)?;
        Ok(self.inner.tmux.capture_with_state(name, &opts).await?)
    }

    /// Sets the pane size. Does nothing when a client is attached.
    pub async fn resize(&self, name: &str, width: u16, height: u16) -> Result<()> {
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        // An attached client sets the size. A dead pane draws nothing new.
        if view.attached || !view.is_live() {
            return Ok(());
        }
        self.inner
            .tmux
            .resize_window(name, width.max(1), height.max(1))
            .await?;
        Ok(())
    }

    /// The command that attaches the terminal of the user to a session.
    pub fn attach_command(&self, name: &str) -> Command {
        self.inner.tmux.attach_command(name)
    }

    /// Finds a session by its session name, else by its bead id. For a bead
    /// id, the live session comes first, then the last record. Returns
    /// `None` when nothing matches, or when the bead has more than one live
    /// session: [`Runtime::resolve_session`] tells the two cases apart.
    pub fn find_session(&self, key: &str) -> Option<SessionView> {
        self.resolve_session(key).ok()
    }

    /// Finds a session by its session name, else by its bead id, like
    /// [`Runtime::find_session`]. Gives [`CoreError::AmbiguousSession`] when
    /// the bead has more than one live session, and
    /// [`CoreError::UnknownSession`] when nothing matches.
    pub fn resolve_session(&self, key: &str) -> Result<SessionView> {
        if let Some(view) = self.view(key) {
            return Ok(view);
        }
        let sessions = self.bead_sessions(key);
        let live: Vec<&SessionView> = sessions.iter().filter(|view| view.is_live()).collect();
        if live.len() > 1 {
            return Err(CoreError::AmbiguousSession {
                bead_id: key.to_owned(),
                names: live.iter().map(|view| view.session.name.clone()).collect(),
            });
        }
        sessions
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::UnknownSession(key.to_owned()))
    }

    /// The sessions of a bead: the live sessions first, then the newest run
    /// first.
    pub fn bead_sessions(&self, bead_id: &str) -> Vec<SessionView> {
        let mut sessions: Vec<SessionView> = self
            .current()
            .iter()
            .filter(|view| view.session.bead_id == bead_id)
            .cloned()
            .collect();
        sessions
            .sort_by_key(|view| std::cmp::Reverse((view.is_live(), view.session.run_started_at())));
        sessions
    }

    /// The options of the runtime, with canonical paths.
    pub fn options(&self) -> &RuntimeOptions {
        &self.inner.options
    }

    fn capture_opts(&self, name: &str, request: CaptureRequest) -> Result<CaptureOpts> {
        if self.view(name).is_none() {
            return Err(CoreError::UnknownSession(name.to_owned()));
        }
        let start = (request.scrollback > 0)
            .then(|| -i32::try_from(request.scrollback).unwrap_or(i32::MAX));
        Ok(CaptureOpts {
            escapes: request.ansi,
            trailing_spaces: request.ansi,
            start,
            ..CaptureOpts::default()
        })
    }

    fn current(&self) -> Arc<Vec<SessionView>> {
        Arc::clone(&self.inner.sessions.borrow())
    }

    fn view(&self, name: &str) -> Option<SessionView> {
        self.current()
            .iter()
            .find(|view| view.session.name == name)
            .cloned()
    }

    fn live_view(&self, name: &str) -> Result<SessionView> {
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        if view.is_live() {
            Ok(view)
        } else {
            Err(CoreError::SessionNotLive(name.to_owned()))
        }
    }

    /// Refuses a start when the bead has a live session, or a start that
    /// waits for git.
    fn refuse_live_bead(&self, bead_id: &str) -> Result<()> {
        let live = self
            .current()
            .iter()
            .find(|view| view.is_live() && view.session.bead_id == bead_id)
            .map(|view| view.session.name.clone());
        let reserved = || {
            self.inner
                .reserved_names()
                .iter()
                .find(|(_, bead)| bead.as_str() == bead_id)
                .map(|(name, _)| name.clone())
        };
        match live.or_else(reserved) {
            Some(name) => Err(CoreError::SessionLive {
                name,
                bead_id: bead_id.to_owned(),
            }),
            None => Ok(()),
        }
    }

    /// The name for a new session of the bead: `base`, then `<base>-2`,
    /// `<base>-3`, the first name that is free.
    fn free_session_name(&self, state: &State, base: &str, bead_id: &str) -> String {
        std::iter::once(base.to_owned())
            .chain((2u32..).map(|n| format!("{base}-{n}")))
            .find(|name| self.name_is_free(state, name, bead_id))
            .unwrap_or_else(|| base.to_owned())
    }

    /// A name is free when no start reserves it, no tmux session of another
    /// workspace and no live tmux session has it, and no record of a
    /// different bead has it.
    fn name_is_free(&self, state: &State, name: &str, bead_id: &str) -> bool {
        let reserved = self.inner.reserved_names().contains_key(name);
        let tmux_taken = state.panes.iter().any(|pane| {
            pane.session_name == name
                && (pane.project.as_deref() != Some(&self.inner.project_key) || !pane.pane_dead)
        });
        let record_taken = self.current().iter().any(|view| {
            view.session.name == name && (view.session.bead_id != bead_id || view.is_live())
        });
        !reserved && !tmux_taken && !record_taken
    }

    /// The pane of the session `name` in this workspace, from the last tick.
    fn own_pane<'a>(&self, state: &'a State, name: &str) -> Option<&'a PaneInfo> {
        state.panes.iter().find(|pane| {
            pane.session_name == name && pane.project.as_deref() == Some(&self.inner.project_key)
        })
    }

    /// Prepares the name for a new tmux session: kills a dead session of this
    /// workspace, and refuses a session of another workspace.
    async fn clear_dead_session(&self, state: &State, name: &str) -> Result<()> {
        if self.own_pane(state, name).is_some() {
            return self.kill_own_session(state, name).await;
        }
        if state.panes.iter().any(|pane| pane.session_name == name) {
            return Err(bdd_tmux::TmuxError::DuplicateSession(name.to_owned()).into());
        }
        Ok(())
    }

    /// Kills the tmux session `name` only when it belongs to this workspace.
    async fn kill_own_session(&self, state: &State, name: &str) -> Result<()> {
        if self.own_pane(state, name).is_none() {
            return Ok(());
        }
        match self.inner.tmux.kill_session(name).await {
            Ok(()) => Ok(()),
            Err(err) if err.is_not_found() => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    async fn new_session(
        &self,
        record: &AgentSession,
        plan: LaunchPlan,
        (width, height): (u16, u16),
    ) -> Result<()> {
        let mut user_options = Vec::new();
        if !record.is_project() {
            user_options.push((OPTION_BEAD.to_owned(), record.bead_id.clone()));
        }
        user_options.extend([
            (OPTION_PROJECT.to_owned(), self.inner.project_key.clone()),
            (OPTION_AGENT.to_owned(), record.agent.clone()),
        ]);
        if let Some(id) = record.agent_session_id {
            user_options.push((OPTION_AGENT_SESSION.to_owned(), id.to_string()));
        }
        user_options.push((OPTION_WORKDIR.to_owned(), path_text(&record.workdir)?));
        if let Some(tree) = &record.worktree {
            user_options.push((OPTION_WORKTREE.to_owned(), path_text(&tree.path)?));
            user_options.push((OPTION_BRANCH.to_owned(), tree.branch.clone()));
        }
        let spec = NewSession {
            name: record.name.clone(),
            cwd: plan.workdir,
            width: width.max(1),
            height: height.max(1),
            env: plan.env,
            argv: plan.argv,
            user_options,
        };
        self.inner.tmux.new_session(&spec).await?;
        Ok(())
    }
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::NonUtf8Path(path.to_path_buf()))
}
