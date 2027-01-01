//! The agent runtime: start, stop, resume and monitor agent sessions.
//!
//! WAVE 2 CONTRACT. The public signatures in this file are the interface
//! between the runtime and the TUI. Do not change a public signature without
//! an agreement with the TUI owner.
//!
//! One async mutex serializes the monitor ticks and the operations that
//! change sessions, so a tick never sees a half-done start or stop. A start
//! with a git worktree releases the mutex while git works. The session store
//! is read again at each tick, so sessions that a second `bdm` process starts
//! or stops become visible.
//!
//! A start holds a file lock on its session name until its record exists, so
//! two starts, also in two processes, never select the same name. A resume,
//! a forget and a worktree removal hold the name lock of their session too,
//! so only one operation changes a session at a time. A worktree start holds
//! the worktree lock of the project while it selects the branch and runs
//! `git worktree add`, and a worktree removal holds it while git removes the
//! worktree (see [`locks`]).
//!
//! All file I/O of the runtime, the session store and the hook records
//! included, runs on blocking threads ([`crate::fsutil::blocking`]), so it
//! never holds an async worker thread.
//!
//! A bead can have more than one agent session. The sessions are
//! `bdm-<id>`, then `bdm-<id>-2`, `bdm-<id>-3`: a new session gets the first
//! name that has no live tmux session and no record of a different bead. The
//! user option `@bdm_bead` gives the bead of a session, never the name.
//!
//! A project session has no bead. It runs in the project root, and its
//! names are `bdm-root-<project directory>`, then `-2`, `-3` and so on. It has
//! no `@bdm_bead` option.
//!
//! A review session (ARCHITECTURE 8.17) reviews an open pull request
//! ([`Runtime::start_review`]) or a local branch without a pull request
//! ([`Runtime::start_branch_review`]) in a new detached worktree. It is not
//! a session of its bead and not a project session. Its key in the name
//! locks starts with `#`, so a record of another session never gives its
//! name to a review.
//!
//! A helper session (ARCHITECTURE 8.20) is a session that a project session
//! started with `bdm`. Its record has the owner: the name of that project
//! session. [`Runtime::check_caller`] gives the owner, and refuses a helper
//! session as the caller. tmux does not keep the owner. A helper session
//! gets the result note at the end of its first prompt, and its sandbox can
//! write its result directory. Each start removes the old result directory
//! of its session name ([`prepare_result_dir`]). `bdm wait` runs
//! [`Runtime::refresh`] one time each second, and [`WaitState`] decides from
//! the status when the wait ends. The status trackers of the runtime keep
//! their state between these ticks. `bdm send` gives a follow-up prompt
//! only to an idle session ([`Runtime::send_prompt`]).
//!
//! A terminal (ARCHITECTURE 8.14) is a shell session for the user, with the
//! user option `@bdm_terminal` and without `@bdm_project`, so the
//! reconciliation never adopts it. The monitor tick publishes the terminals
//! of the workspace in [`Runtime::terminals`].
//!
//! With the setting `agent.sandbox` (the default), a bead agent session
//! starts in the sandbox of its agent definition (ARCHITECTURE 8.13). The
//! runtime reads the git directories of the session and gives the sandbox
//! rules to the launch plan. A project session never has a sandbox.

pub(crate) mod agent_cli;
pub(crate) mod locks;
mod mirror;
mod models;
mod monitor;
mod session_ids;
mod wait;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use beadmux_beads::BeadsClient;
use beadmux_tmux::{
    CaptureOpts, NewSession, NewShell, OPTION_AGENT, OPTION_BEAD, OPTION_CUSTOM_NAME,
    OPTION_PROJECT, OPTION_TERMINAL, PaneInfo, Tmux, TmuxError,
};
pub use beadmux_tmux::{CursorStyle, OPTION_WORKDIR, PaneCursor, PaneMouse, PaneState};
use chrono::{DateTime, Utc};
pub use mirror::{MirrorStats, PaneMirror};
pub use models::{ModelListError, agent_models};
use tokio::sync::{Mutex, Notify, watch};
use uuid::Uuid;
pub use wait::{IDLE_SETTLE, WaitEnd, WaitState};

use crate::agent::ancestry::ancestor_in;
use crate::agent::def::{AgentDef, WRITE_FILE_ENTRIES_PLACEHOLDER};
use crate::agent::hook::delete_hook_record;
use crate::agent::launch::{
    EffortChoice, LaunchMode, LaunchPlan, LaunchRequest, ModelChoice, check_bd_server,
    check_sandbox, check_validation, start_effort, start_model,
};
use crate::agent::prompt::{
    BeadBrief, ChecksBrief, ReadingBrief, ReviewBrief, ReviewTarget, check_prompt,
    check_send_prompt,
};
use crate::agent::root_lock::{
    LockInput, LockProgram, LockState, RootLock, check_operator, root_is_writable,
};
use crate::agent::sandbox::{
    BdServer, SandboxInput, SandboxRules, home_dir, program_read_paths, socket_paths,
};
use crate::agent::status::shows_dialog;
use crate::agent::title::custom_name;
use crate::capacity::{Provider, Source, status_line};
use crate::delegate::deliver::{CheckRequest, proposal_branch};
use crate::error::{CoreError, io_err};
use crate::expected::{self, PathState, Permitted, SessionPaths};
use crate::fsutil::{blocking, create_private_dir};
use crate::history::CLAUDE_DIR_ENV;
use crate::merged::{MergeCommits, MergedHeads};
use crate::paths::{CHANGE_FILE_NAME, canonical_path, workspace_hash};
use crate::promote::SessionPromotion;
use crate::promoter::{self, BeadFacts, Evaluator, Place, Release, Report, Work};
use crate::pull_request::{PullRequestError, SystemRunner};
use crate::root_changes::{self, RootChanges, RootStart};
use crate::root_pull::RootPullFiles;
use crate::session::model::{BranchReview, Reading, Review, Validation};
use crate::slots::{self, Full, Room, Slots, StartSlot};
use crate::terminal::{self, TerminalView, WindowMode};
use crate::worktree_copy::{self, CopyWarning};
use crate::{
    AgentRegistry, AgentSession, AgentStatus, Config, Paths, ProjectGit, Result, RootState,
    SessionStore, StatusTracker, Worktree, WorktreeState, is_valid_session_name, project_git,
    session_name_for_bead, session_name_for_branch_review, session_name_for_project,
    session_name_for_reading, session_name_for_review, session_name_for_validation, tmux_conf,
    worktree,
};

/// The user option that holds the agent session id. A second `bdm` process
/// reads it when it adopts a session without a record.
pub const OPTION_AGENT_SESSION: &str = "@bdm_agent_session";
/// The user option that holds the git worktree directory of the session.
pub const OPTION_WORKTREE: &str = "@bdm_worktree";
/// The user option that holds the branch of the git worktree.
pub const OPTION_BRANCH: &str = "@bdm_branch";

/// The most `tmux new-session` calls of one terminal start. Each call that
/// finds its name taken tries the next name.
const TERMINAL_TRIES: usize = 10;

/// The default time between two monitor ticks.
pub const DEFAULT_MONITOR_INTERVAL: Duration = Duration::from_secs(1);

/// The time between the paste of a follow-up prompt and its `Enter`
/// ([`Runtime::send_prompt`]). Codex takes fast key input as a part of a
/// paste. In a real run, an `Enter` without a delay did not submit the text.
/// 300 ms is the old Codex value of the removed setting
/// `send_enter_delay_ms`, and the largest one.
const SEND_ENTER_DELAY: Duration = Duration::from_millis(300);

/// How long a send waits for another send to the same session. A holder
/// needs [`IDLE_SETTLE`], a few tmux calls and [`SEND_ENTER_DELAY`].
const SEND_LOCK_LIMIT: Duration = Duration::from_secs(20);

/// The time between two status checks of a send that comes soon after
/// another send.
const SEND_SETTLE_POLL: Duration = Duration::from_millis(200);

/// The time between two worktree checks without a wake signal. The TUI
/// reads the git data of the project summary at the same interval.
pub const WORKTREE_INTERVAL: Duration = Duration::from_secs(5);

/// The fixed inputs of a runtime.
#[derive(Debug, Clone)]
pub struct RuntimeOptions {
    /// The tmux socket name (`tmux -L <socket>`).
    pub tmux_socket: String,
    /// The option `--bd` of this `bdm`, for the `bdm` commands of the agents.
    /// `None`: they use `beads.bd_path` of the configuration.
    pub bd: Option<String>,
    /// The absolute path of the `bdm` executable. Hook commands call it.
    pub bdm_exe: PathBuf,
    /// The directory that contains the workspace. Agents start here.
    pub project_root: PathBuf,
    /// The beads workspace directory (the `path` of `bd where`).
    pub workspace: PathBuf,
    /// The time between two monitor ticks. The default is 1 second.
    pub monitor_interval: Duration,
    /// The `gh` program for the heads of the merged pull requests
    /// ([`crate::merged`]): a name on the `PATH` or a path.
    pub gh: PathBuf,
    /// The program that locks the project root (ARCHITECTURE 8.29). `None`:
    /// the program of the system ([`LockProgram::find`]). No setting gives
    /// it, because an agent could change the setting.
    pub lock_program: Option<LockProgram>,
}

/// The options of [`Runtime::start_agent_with`] and
/// [`Runtime::start_project_session_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartOptions {
    /// The pane size (columns, rows).
    pub size: (u16, u16),
    /// `Some(true)` starts the agent in a new git worktree, `Some(false)` in
    /// the project root. `None` uses the setting `agent.worktree`.
    pub worktree: Option<bool>,
    /// Start the agent also when the bead has a live session already.
    pub allow_more: bool,
    /// The agent definition id. `None` uses the setting `agent.default`.
    pub agent: Option<String>,
    /// Start a bead agent without the setting `agent.wrapper`.
    pub no_wrapper: bool,
    /// The branch of the worktree of a bead session, for example
    /// `bug/abc-123` (8.9). The session name and the worktree directory
    /// come from it: `bdm-bug-abc-123`. `None`, a blank name or the default
    /// branch `bead/<bead id>` gives the default branch and the default
    /// session name. A branch makes the worktree required, except with
    /// `worktree: Some(false)`: then the branch has no effect. A review
    /// session and a project session ignore it.
    pub branch: Option<String>,
    /// Start the agent without its first prompt: the operator types it. The
    /// system prompt stays.
    pub no_prompt: bool,
    /// The first prompt of a project session, for example the text of
    /// `bdm start --project --prompt-file` (ARCHITECTURE 8.12). The agent
    /// gets it as one argument, without a change: `bdm` expands no
    /// placeholder in it. `None`: no prompt. A bead session and a review
    /// session ignore it.
    pub project_prompt: Option<String>,
    /// The model of the agent, also of a review session and of a project
    /// session. `None` uses the setting `agents.<id>.model`.
    /// `Some(ModelChoice::NoFlag)` gives no model arguments, also when the
    /// setting has a value.
    pub model: Option<ModelChoice>,
    /// The effort of the agent, also of a review session and of a project
    /// session. `None` uses the setting `agents.<id>.effort`.
    /// `Some(EffortChoice::NoFlag)` gives no effort arguments, also when
    /// the setting has a value.
    pub effort: Option<EffortChoice>,
    /// The agent session that asks for the start (ARCHITECTURE 8.20).
    /// `None`: the operator, for example the TUI. [`Runtime::check_caller`]
    /// gives the owner of the new session from it.
    pub caller: Option<String>,
    /// The promotion of the bead ([`crate::promote::PromoteConfig::for_session`],
    /// ARCHITECTURE 8.25). The worktree starts from its base branch, and the
    /// record keeps it. `None`: a new branch starts at `HEAD` of the project
    /// root. Only a bead session with a worktree uses it.
    pub promotion: Option<SessionPromotion>,
    /// The operator saw the stage of `promotion` and confirmed it. Without
    /// it, and with a `caller`, the record gets the stage `none`.
    pub stage_confirmed: bool,
    /// The expected paths of the bead
    /// ([`crate::promote::PromoteConfig::for_start`], ARCHITECTURE 8.26). The
    /// record keeps the folders, and the prompt gives them to the agent. Only
    /// a bead session with a worktree uses them.
    pub paths: Option<SessionPaths>,
    /// The session branch has no work of the bead. Thus the record gets its
    /// head as the start commit, also in the worktree of an earlier start:
    /// the branch possibly moved to the present base.
    pub no_earlier_work: bool,
    /// Start a project session without the lock of the project root
    /// (ARCHITECTURE 8.29). Only the operator can do this
    /// ([`check_operator`]). Other sessions ignore it.
    pub unlock: bool,
    /// The agent slot of the start, when the caller took it before the claim
    /// of the bead ([`Runtime::take_slot`]). `None`: the start takes one
    /// itself, and a warning goes only to the log.
    pub slot: Option<StartSlot>,
    /// The voyage that starts this worker (ARCHITECTURE 8.41). It must own the
    /// bead. `None`: a start on a bead of a voyage fails.
    pub voyage: Option<String>,
    /// The id of the queued run that this start executes (ARCHITECTURE 8.30).
    /// The record of the session keeps it.
    pub run: Option<String>,
}

impl StartOptions {
    /// The branch that the operator chose for the bead `bead_id`
    /// ([`StartOptions::branch`]). `None` for the default branch. A name
    /// that is not valid gives [`CoreError::InvalidBranch`].
    fn chosen_branch(&self, bead_id: &str) -> Result<Option<String>> {
        let branch = self.branch.as_deref().map(str::trim);
        let Some(branch) = branch.filter(|branch| !branch.is_empty()) else {
            return Ok(None);
        };
        if branch == worktree::default_branch(bead_id) {
            return Ok(None);
        }
        if !worktree::is_valid_branch_name(branch) {
            return Err(CoreError::InvalidBranch {
                name: branch.to_owned(),
                rule: worktree::BranchRule::Session,
            });
        }
        Ok(Some(branch.to_owned()))
    }

    /// The promotion for the record of a session with a worktree, and the
    /// warning for a stage that the operator did not confirm.
    fn recorded_promotion(&self) -> (Option<SessionPromotion>, Option<StartWarning>) {
        let confirmed = self.stage_confirmed && self.caller.is_none();
        match self.promotion.clone() {
            Some(found) if !confirmed && !found.is_none() => {
                let warning = StartWarning::StageNotConfirmed(found.to.clone());
                (Some(found.without_stage()), Some(warning))
            }
            found => (found, None),
        }
    }
}

/// The first session name to try for a session on the chosen branch
/// `branch`: `bdm-` and the branch with `-` for each `/`, for example
/// `bdm-bug-abc-123` for `bug/abc-123`.
pub fn session_name_for_branch(branch: &str) -> String {
    session_name_for_bead(&branch.replace('/', "-"))
}

/// The result of [`Runtime::start_agent_with`].
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    /// The new session.
    pub view: SessionView,
    /// The problems that did not stop the start.
    pub warnings: Vec<StartWarning>,
}

/// A problem that does not stop a start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartWarning {
    /// The setting `agent.worktree` asks for a worktree, but the project root
    /// is not in a git repository. The agent runs in the project root.
    NotGitRepository,
    /// The bead has this stage, but the operator did not confirm it for the
    /// session. The record has the stage `none`.
    StageNotConfirmed(String),
    /// A problem of the copy into the new worktree (the setting
    /// `agent.worktree_copy`).
    WorktreeCopy(CopyWarning),
}

impl fmt::Display for StartWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotGitRepository => f.write_str(
                "the project root is not in a git repository, so the agent runs there \
                 without a worktree. Set agent.worktree = false to stop this warning",
            ),
            Self::StageNotConfirmed(stage) => write!(
                f,
                "nobody confirmed the stage {stage} for this session, so its work stays on the \
                 session branch"
            ),
            Self::WorktreeCopy(warning) => warning.fmt(f),
        }
    }
}

/// The result of [`Runtime::remove_worktree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedWorktree {
    /// The worktree that git removed, with its branch.
    pub worktree: Worktree,
    /// What happened to the branch.
    pub branch: BranchOutcome,
    /// The number of terminals in the worktree that the removal stopped.
    pub terminals: usize,
}

/// The key of a review session in the name locks and in the name test:
/// `#<number>`. A bead id never starts with `#`, so a review never holds a
/// bead, and a record of another session never gives its name to a review.
fn review_key(number: u64) -> String {
    format!("#{number}")
}

/// The key of a branch review session in the name locks and in the name
/// test: `#<branch>`. The rules of [`review_key`] apply. The key of the
/// branch `7` is the key of the pull request 7. This has no effect: the
/// name test and the live test of a bead start compare a key only with
/// bead ids.
fn branch_review_key(branch: &str) -> String {
    format!("#{branch}")
}

/// The key of a validation session in the name locks and in the name test:
/// `#checks/<run id>`. The rules of [`review_key`] apply.
fn validation_key(run: &str) -> String {
    format!("#checks/{run}")
}

/// The key of a reader session in the name locks and in the name test:
/// `#read/<operation>`. The rules of [`review_key`] apply.
fn reading_key(operation: Uuid) -> String {
    format!("#read/{operation}")
}

/// The key of a new session in the name locks: the review key of a review
/// session, else the bead id.
fn target_key(bead_id: &str, review: Option<ReviewTarget<'_>>) -> String {
    match review {
        Some(ReviewTarget::PullRequest(review)) => review_key(review.number),
        Some(ReviewTarget::Branch(review)) => branch_review_key(&review.branch),
        Some(ReviewTarget::Checks(brief)) => validation_key(&brief.run),
        Some(ReviewTarget::Reading(brief)) => reading_key(brief.operation),
        None => bead_id.to_owned(),
    }
}

/// The key of the session `session` in the name locks ([`target_key`]).
fn name_key(session: &AgentSession) -> String {
    if let Some(reading) = &session.reading {
        return reading_key(reading.operation);
    }
    match (&session.review, &session.branch_review, &session.validation) {
        (Some(review), _, _) => review_key(review.number),
        (None, Some(review), _) => branch_review_key(&review.branch),
        (None, None, Some(validation)) => validation_key(&validation.run),
        (None, None, None) => session.bead_id.clone(),
    }
}

/// What [`Runtime::remove_worktree`] did with the branch of the worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchOutcome {
    /// The caller did not ask for a deletion, so the branch stays.
    Kept,
    /// `git branch -d` deleted the branch, or `git update-ref -d` deleted
    /// the branch of a merged pull request.
    Deleted,
    /// `git branch -d` refused, for example because the branch has commits
    /// that are not merged, and no merged pull request has the branch head.
    /// The branch stays. The text is the error of `git branch -d`.
    NotDeleted(String),
}

/// Makes the branch directories that the sandbox of a worktree session
/// opens: `bead` and the directory of the chosen branch `chosen`, for
/// example `bug` for `bug/abc-123`, below `refs/heads` and
/// `logs/refs/heads` of the common git directory `common`. The agent cannot
/// make them, bubblewrap cannot bind a path that does not exist, and `git
/// pack-refs` can remove the directory of a packed branch.
///
/// An agent can write below `refs/heads/bead`, and an agent in the project
/// root can write most of `common`, so it can put a symbolic link there.
/// The sandbox would then open the target of the link. Thus each part of
/// the path below `common` must be a directory and not a symbolic link,
/// else [`CoreError::RefDirLink`]. `create_dir` does not follow a link. It
/// blocks the thread.
fn make_branch_dirs(common: &Path, chosen: Option<&str>) -> Result<()> {
    let bead = worktree::BRANCH_PREFIX.trim_end_matches('/');
    let dirs = std::iter::once(bead).chain(chosen.and_then(worktree::branch_dir));
    for dir in dirs {
        for base in ["refs/heads", "logs/refs/heads"] {
            let mut path = common.to_path_buf();
            for part in Path::new(base).join(dir).components() {
                path.push(part);
                match path.symlink_metadata() {
                    // `symlink_metadata` does not follow a link, so a link
                    // is not a directory.
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => return Err(CoreError::RefDirLink(path)),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        std::fs::create_dir(&path).map_err(io_err("create", path.clone()))?;
                    }
                    Err(err) => return Err(io_err("read", path)(err)),
                }
            }
        }
    }
    Ok(())
}

/// The base in the record of the newest session with the branch `branch`.
fn recorded_base<'a>(sessions: &'a [SessionView], branch: &str) -> Option<&'a str> {
    sessions
        .iter()
        .map(|view| &view.session)
        .filter(|s| s.worktree.as_ref().is_some_and(|t| t.branch == branch))
        .max_by_key(|s| s.created_at)?
        .base()
}

/// Adds the paths `accepted` to the record of the session `name`
/// ([`Runtime::accept_paths`]).
fn accept_in(records: &mut [AgentSession], name: &str, accepted: Vec<String>) -> Result<()> {
    let record = records.iter_mut().find(|record| record.name == name);
    let record = record.ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
    let paths = record.paths.as_mut();
    let paths = paths.ok_or_else(|| CoreError::NoExpectedPaths(name.to_owned()))?;
    paths.accepted.extend(accepted);
    paths.accepted.sort();
    paths.accepted.dedup();
    Ok(())
}

/// What a new session works on: a bead, a pull request, a branch, or
/// nothing for a project session.
#[derive(Debug, Clone, Copy)]
struct Target<'a> {
    /// The bead id. Empty for a project session and for a review without a
    /// bead.
    bead_id: &'a str,
    /// The pull request or the branch of a review session, or the checks of a
    /// validation session.
    review: Option<ReviewTarget<'a>>,
    /// The branch that the operator chose ([`StartOptions::branch`]).
    branch: Option<&'a str>,
    /// The worktree of an earlier session that the session goes on in.
    earlier: Option<&'a EarlierWork>,
}

/// The work of an earlier session on a bead, for
/// [`Runtime::continue_agent_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierWork {
    /// The name of the earlier session. The new session gets it when it is
    /// free.
    pub session: String,
    /// The worktree with its branch.
    pub worktree: Worktree,
    /// The commit that the branch must have at the start.
    pub head: String,
    /// The commit where the work on the bead started, for the record of the
    /// new session when the earlier session has no record.
    pub start_commit: String,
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
    /// The changes of the project root since the start of the current run
    /// ([`AgentSession::root_start`]). `None` for no change, for a session
    /// that is not a live project session, and before the first check. The
    /// check does not know who made the changes.
    pub root_changes: Option<RootChanges>,
    /// The title that the agent set for its pane, without control
    /// characters and without the status glyph of the agent. `None` when
    /// the tmux session is missing, or when the agent set no title, an empty
    /// title, or only its own name.
    pub pane_title: Option<String>,
}

impl SessionView {
    /// The tmux session exists and its pane is not dead.
    pub fn is_live(&self) -> bool {
        !matches!(self.status, AgentStatus::Exited { .. })
    }

    /// How the changes of the session agree with its expected paths
    /// (ARCHITECTURE 8.26), from the record and the last worktree check. Call
    /// [`Runtime::refresh_worktrees`] first for the present state. A session
    /// with expected paths and without a result gives [`PathState::Unknown`],
    /// never [`PathState::Inside`].
    pub fn path_state(&self) -> PathState {
        let Some(paths) = &self.session.paths else {
            return PathState::NotSet;
        };
        match &self.worktree_state {
            Some(WorktreeState::Known(counts)) => counts
                .outside
                .as_ref()
                .map_or(PathState::Unknown, |outside| paths.state(outside)),
            Some(WorktreeState::Unknown) | None => PathState::Unknown,
        }
    }

    /// The title of the session in the views: the custom name, else the
    /// pane title.
    pub fn title(&self) -> Option<&str> {
        self.session
            .custom_name
            .as_deref()
            .or(self.pane_title.as_deref())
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
    /// The canonical workspace path as text: the value of `@bdm_project`.
    project_key: String,
    /// The hash of the canonical workspace path: the value of
    /// `@bdm_terminal`.
    terminal_key: String,
    tmux: Tmux,
    store: SessionStore,
    /// The directory of the name lock files ([`locks`]).
    starts_dir: PathBuf,
    /// The worktree lock file of the project ([`locks`]).
    worktree_lock: PathBuf,
    sessions: watch::Sender<Arc<Vec<SessionView>>>,
    /// The terminals of the workspace, the oldest first.
    terminals: watch::Sender<Arc<Vec<TerminalView>>>,
    state: Mutex<State>,
    /// Orders the git work of the starts of this process. The worktree lock
    /// file orders the starts of all processes, but the order of its waiters
    /// is not known.
    git: Mutex<()>,
    /// The results of the last git checks. A plain mutex: no lock holder
    /// waits for git or tmux.
    checks: std::sync::Mutex<monitor::Checks>,
    /// Starts a worktree check of the monitor before its next interval.
    worktree_wake: Notify,
    /// The git state of the project root from the last check.
    root_state: watch::Sender<Option<RootState>>,
    /// The runner of `gh` for the heads of the merged pull requests.
    gh: SystemRunner,
    /// The heads of the merged pull requests for the worktree checks.
    merged: MergedHeads,
    /// The merge commits of the branch heads of manual beads (8.21).
    merge_commits: MergeCommits,
    /// The home directory, for the read rules of the sandbox.
    home: Option<PathBuf>,
    /// A tick does not write the session records ([`Runtime::look`]).
    only_reads: bool,
}

impl Inner {
    fn checks(&self) -> std::sync::MutexGuard<'_, monitor::Checks> {
        self.checks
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
        let tmux = Tmux::new(options.tmux_socket.clone());
        let tmux = {
            let (paths, config) = (paths.clone(), config.clone());
            blocking(move || tmux_conf::configure(&paths, &config, tmux)).await?
        };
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
        let runtime = Self::assemble(paths, config, agents, options, tmux, false).await?;
        runtime.refresh().await?;
        Ok(runtime)
    }

    /// Like [`Runtime::open`], for a command that only reads. The open and the
    /// refresh write nothing: no session record, also not for a session that
    /// `bdm` finds in tmux without a record, and no tmux configuration. A
    /// session that ended has no time of its end until a writer records it. Do
    /// not start an agent with it.
    pub async fn open_to_read(
        paths: Paths,
        config: Config,
        agents: AgentRegistry,
        options: RuntimeOptions,
    ) -> Result<Runtime> {
        let tmux = Tmux::new(options.tmux_socket.clone());
        let runtime = Self::assemble(paths, config, agents, options, tmux, true).await?;
        runtime.refresh().await?;
        Ok(runtime)
    }

    /// The agent sessions now, with the values of [`Runtime::sessions`]. It
    /// writes nothing ([`Runtime::open_to_read`]).
    pub async fn look(
        paths: Paths,
        config: Config,
        agents: AgentRegistry,
        options: RuntimeOptions,
    ) -> Result<Vec<SessionView>> {
        let runtime = Self::open_to_read(paths, config, agents, options).await?;
        Ok(runtime.current().to_vec())
    }

    async fn assemble(
        paths: Paths,
        config: Config,
        agents: AgentRegistry,
        options: RuntimeOptions,
        tmux: Tmux,
        only_reads: bool,
    ) -> Result<Runtime> {
        let files = {
            let (paths, workspace, root) = (
                paths.clone(),
                options.workspace.clone(),
                options.project_root.clone(),
            );
            blocking(move || {
                let workspace = canonical_path(&workspace);
                Ok(OpenFiles {
                    project_root: canonical_path(&root),
                    store: SessionStore::for_workspace(&paths, &workspace),
                    starts_dir: paths.starts_dir(&workspace),
                    worktree_lock: paths.worktree_lock_file(&workspace),
                    workspace,
                })
            })
            .await?
        };
        let workspace = files.workspace;
        let project_key = workspace
            .to_str()
            .ok_or_else(|| CoreError::NonUtf8Path(workspace.clone()))?
            .to_owned();
        let terminal_key = workspace_hash(&workspace);
        let options = RuntimeOptions {
            tmux_socket: tmux.socket().to_owned(),
            project_root: files.project_root,
            workspace,
            ..options
        };
        let store = files.store;
        let (sessions, _) = watch::channel(Arc::new(Vec::new()));
        let (terminals, _) = watch::channel(Arc::new(Vec::new()));
        let (root_state, _) = watch::channel(None);
        let gh = SystemRunner::with_gh(options.gh.clone());
        Ok(Runtime {
            inner: Arc::new(Inner {
                paths,
                config,
                agents,
                options,
                project_key,
                terminal_key,
                tmux,
                store,
                starts_dir: files.starts_dir,
                worktree_lock: files.worktree_lock,
                sessions,
                terminals,
                state: Mutex::new(State::default()),
                git: Mutex::new(()),
                checks: std::sync::Mutex::new(monitor::Checks::default()),
                worktree_wake: Notify::new(),
                root_state,
                gh,
                merged: MergedHeads::default(),
                merge_commits: MergeCommits::default(),
                home: home_dir(),
                only_reads,
            }),
        })
    }

    /// The current session list. It changes when a session starts, stops or
    /// changes its status.
    pub fn sessions(&self) -> watch::Receiver<Arc<Vec<SessionView>>> {
        self.inner.sessions.subscribe()
    }

    /// The current terminal list, the oldest first. It changes when a
    /// terminal starts or ends, and when its program or its title changes.
    pub fn terminals(&self) -> watch::Receiver<Arc<Vec<TerminalView>>> {
        self.inner.terminals.subscribe()
    }

    /// The git state of the project root: its branch and the files with
    /// changes. `None` before the first check, and when git cannot read the
    /// project root, for example outside a git repository.
    pub fn root_state(&self) -> watch::Receiver<Option<RootState>> {
        self.inner.root_state.subscribe()
    }

    /// Starts the monitor loop (tmux liveness, hook records, pane parsing),
    /// the worktree checks (see [`Runtime::refresh_worktrees`]) and the
    /// search for the agent session ids that agents such as OpenCode select
    /// themselves. The checks run every 5 seconds, when a session with a
    /// worktree starts, and when a session changes to `Idle` or `Exited`.
    /// The loops publish changes through `sessions()` and `root_state()`.
    /// Abort the handle to stop them.
    pub fn spawn_monitor(&self) -> tokio::task::JoinHandle<()> {
        let runtime = self.clone();
        // One task polls all loops, so one abort stops all. A tick does not
        // wait for git or for a session list.
        tokio::spawn(async move {
            tokio::join!(
                runtime.clone().monitor_loop(),
                runtime.clone().worktree_loop(),
                runtime.session_id_loop(),
            );
        })
    }

    /// Runs one monitor tick now and publishes the result.
    pub async fn refresh(&self) -> Result<()> {
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, true).await
    }

    /// The names of the tmux sessions at the last monitor tick, also of the
    /// sessions whose agent exited. After a reboot, a session record has no
    /// tmux session.
    pub async fn tmux_sessions(&self) -> HashSet<String> {
        let state = self.inner.state.lock().await;
        let names = state.panes.iter().map(|pane| pane.session_name.clone());
        names.collect()
    }

    /// Reads the git state of the project root and of the worktree of each
    /// session now. Publishes them in [`Runtime::root_state`] and in
    /// [`SessionView::worktree_state`] (ARCHITECTURE 8.9). The commit count
    /// uses the heads of the merged pull requests ([`crate::merged`]), so it
    /// can run `gh`. git runs without the lock of the monitor. A missing
    /// worktree or a git error gives [`WorktreeState::Unknown`] and a log
    /// entry, not an error.
    pub async fn refresh_worktrees(&self) {
        self.check_worktrees().await;
    }

    /// Reads the git data of the project summary of the TUI (ARCHITECTURE
    /// 9.7). The worktrees of the sessions keep the states of the last
    /// worktree check, so git checks only the worktrees without a session
    /// record. git runs without the lock of the monitor.
    pub async fn project_git(&self) -> Result<ProjectGit> {
        let known: HashMap<String, WorktreeState> = self
            .current()
            .iter()
            .filter_map(|view| {
                let tree = view.session.worktree.as_ref()?;
                let state = view.worktree_state.clone()?;
                let name = view.session.name.as_str();
                (tree.path.file_name()? == name).then(|| (name.to_owned(), state))
            })
            .collect();
        let (options, agent) = (&self.inner.options, &self.inner.config.agent);
        // Without a base branch, `read` gives the error.
        let merged = worktree::base_branch(&options.project_root, agent.base_branch.as_deref())
            .await
            .map(|base| self.inner.merged.last(&base))
            .unwrap_or_default();
        project_git::read(
            &options.project_root,
            &agent.worktree_dir,
            agent.base_branch.as_deref(),
            &known,
            &merged,
            &self.root_mount_points(),
        )
        .await
    }

    /// The merge commits of the merged pull requests from `branch` with the
    /// head `head` ([`crate::merged::merge_commits`]). `gh` runs at most once
    /// in [`crate::merged::MERGED_INTERVAL`] for one head.
    pub(crate) async fn merge_commits(
        &self,
        branch: &str,
        head: &str,
    ) -> std::result::Result<Vec<String>, String> {
        let inner = &self.inner;
        let (root, scope) = (&inner.options.project_root, inner.config.ui.pull_requests);
        let now = std::time::Instant::now();
        inner
            .merge_commits
            .get(&inner.gh, root, scope, (branch, head), now)
            .await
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
    /// `<worktree dir>/<session name>` (setting `agent.worktree_dir`, see
    /// [`crate::worktree`]), and the record has the worktree and its branch.
    /// `options.promotion` gives the base branch of a new branch and goes to
    /// the record ([`Runtime::check_promotion`]).
    /// `options.branch` changes the branch, the session name and the
    /// worktree directory. When only the setting `agent.worktree` asks for
    /// a worktree and the project root is not in a git repository, the
    /// agent runs in the project root and the result has
    /// [`StartWarning::NotGitRepository`].
    /// An empty bead id gives [`CoreError::EmptyBeadId`].
    ///
    /// `bead` gives the bead content and the claim result for the prompt
    /// (see [`crate::agent::prompt`]). The runtime does not run `bd`.
    ///
    /// `options.caller` gives the owner of the session
    /// ([`Runtime::check_caller`]). A helper session as the caller gives
    /// [`CoreError::HelperCaller`] before the start takes a name. This
    /// applies to each start function.
    pub async fn start_agent_with(
        &self,
        bead_id: &str,
        bead: &BeadBrief,
        options: StartOptions,
    ) -> Result<Started> {
        if bead_id.is_empty() {
            return Err(CoreError::EmptyBeadId);
        }
        let branch = options.chosen_branch(bead_id)?;
        let mode = self.worktree_mode(options.worktree, branch.is_some());
        self.check_promotion(bead_id, &options).await?;
        let branch = branch.filter(|_| mode != WorktreeMode::Off);
        let base = match &branch {
            Some(branch) => session_name_for_branch(branch),
            None => session_name_for_bead(bead_id),
        };
        let target = Target {
            bead_id,
            review: None,
            branch: branch.as_deref(),
            earlier: None,
        };
        self.start(target, bead, base, mode, &options).await
    }

    /// Starts an agent on a bead like [`Runtime::start_agent_with`], in the
    /// worktree and on the branch of an earlier session. `bdm` makes no
    /// worktree and changes no file, no commit and no branch in it. A
    /// worktree or a branch that does not agree with `earlier` gives
    /// [`CoreError::WorktreeConflict`], and nothing starts. The session has
    /// the sandbox of the settings, as each start. `options.worktree` and
    /// `options.branch` have no effect.
    pub async fn continue_agent_with(
        &self,
        bead_id: &str,
        bead: &BeadBrief,
        earlier: &EarlierWork,
        options: StartOptions,
    ) -> Result<Started> {
        if bead_id.is_empty() {
            return Err(CoreError::EmptyBeadId);
        }
        // The name becomes a part of file paths.
        if !is_valid_session_name(&earlier.session) {
            return Err(CoreError::InvalidSessionName(earlier.session.clone()));
        }
        let options = StartOptions {
            worktree: Some(true),
            branch: None,
            ..options
        };
        self.check_promotion(bead_id, &options).await?;
        let target = Target {
            bead_id,
            review: None,
            branch: None,
            earlier: Some(earlier),
        };
        let (base, mode) = (earlier.session.clone(), WorktreeMode::Required);
        self.start(target, bead, base, mode, &options).await
    }

    /// Where a bead session runs. `chosen`: the operator chose the branch.
    fn worktree_mode(&self, worktree: Option<bool>, chosen: bool) -> WorktreeMode {
        match (worktree, chosen) {
            (Some(true), _) | (None, true) => WorktreeMode::Required,
            (Some(false), _) => WorktreeMode::Off,
            (None, false) if self.inner.config.agent.worktree => WorktreeMode::Preferred,
            (None, false) => WorktreeMode::Off,
        }
    }

    /// True when a bead session with `options` gets a worktree, so that the
    /// promotion of the bead applies ([`StartOptions::promotion`]).
    pub fn uses_worktree(&self, options: &StartOptions) -> bool {
        let chosen = options
            .branch
            .as_deref()
            .is_some_and(|b| !b.trim().is_empty());
        self.worktree_mode(options.worktree, chosen) != WorktreeMode::Off
    }

    /// Checks the promotion of a start on the bead `bead_id`: the base
    /// branch exists ([`worktree::base_head`]), and the branch that the
    /// operator chose is not in the directory of a branch that gets work
    /// ([`crate::promote::PromoteConfig::check_session_branch`]). The TUI and
    /// `bdm start` call it before the claim. [`Runtime::start_agent_with`]
    /// does the same check.
    pub async fn check_promotion(&self, bead_id: &str, options: &StartOptions) -> Result<()> {
        let Some(promotion) = &options.promotion else {
            return Ok(());
        };
        let branch = options.chosen_branch(bead_id)?;
        if self.worktree_mode(options.worktree, branch.is_some()) == WorktreeMode::Off {
            return Ok(());
        }
        if let Some(branch) = &branch {
            let config = &self.inner.config.promote;
            config
                .check_session_branch(promotion, branch)
                .map_err(CoreError::Promotion)?;
        }
        let root = &self.inner.options.project_root;
        match worktree::base_head(root, &promotion.base).await {
            // The start decides about a project without git.
            Ok(_) | Err(CoreError::NotGitRepository { .. }) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// The branch of the worktree that a start with `options` on the bead
    /// makes, as far as `bdm` knows it before the start. `None`: the agent works
    /// in the project root.
    pub async fn planned_branch(
        &self,
        bead_id: &str,
        options: &StartOptions,
    ) -> Result<Option<String>> {
        let chosen = options.chosen_branch(bead_id)?;
        let mode = self.worktree_mode(options.worktree, chosen.is_some());
        if mode == WorktreeMode::Off || chosen.is_some() {
            return Ok(chosen);
        }
        let inner = &self.inner;
        let name = {
            let state = inner.state.lock().await;
            let base = session_name_for_bead(bead_id);
            let more = (2u32..).map(|n| format!("{base}-{n}"));
            let mut names = std::iter::once(base.clone()).chain(more);
            names
                .find(|name| self.name_is_free(&state, name, bead_id))
                .unwrap_or(base)
        };
        let (root, dir) = (
            &inner.options.project_root,
            &inner.config.agent.worktree_dir,
        );
        match worktree::start_branch(root, dir, &name, bead_id).await {
            Ok(Some(found)) => Ok(Some(found.branch)),
            // The start gives the error.
            Ok(None) => Ok(Some(worktree::default_branch(bead_id))),
            Err(CoreError::NotGitRepository { .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Checks that a bead agent session of the agent `agent` (`None`: the
    /// setting `agent.default`) can start with the model `model`
    /// ([`StartOptions::model`]), the effort `effort`
    /// ([`StartOptions::effort`]) and the sandbox setting of this runtime:
    /// the agent is known, can get the model and has the effort level, and
    /// with the sandbox on, its definition has a sandbox and the configured
    /// `args` and `permission_mode` do not turn off its permission checks.
    /// The TUI and `bdm start` call it before the claim.
    /// [`Runtime::start_agent_with`] does the same check.
    pub fn check_bead_start(
        &self,
        agent: Option<&str>,
        model: Option<&ModelChoice>,
        effort: Option<&EffortChoice>,
    ) -> Result<()> {
        let inner = &self.inner;
        let id = agent.unwrap_or(&inner.config.agent.default);
        let def = inner.agents.require(id)?;
        let agent_config = inner.config.agent_config(id);
        start_model(def, &agent_config, model)?;
        start_effort(def, &agent_config, effort)?;
        if inner.config.agent.sandbox {
            check_sandbox(def, &agent_config)?;
            self.check_bd_server(def)?;
        }
        Ok(())
    }

    /// Checks the caller of a command and gives the owner of a new session
    /// (ARCHITECTURE 8.20). `caller` is the agent session that runs the `bdm`
    /// process, `None` for the operator. The session list of the last
    /// monitor tick gives its record:
    ///
    /// - No caller, or a name that is not an agent session of this
    ///   workspace: no owner.
    /// - A session with an owner (a helper session):
    ///   [`CoreError::HelperCaller`].
    /// - A project session without an owner: the owner is the caller.
    /// - A bead session or a review session without an owner: no owner.
    ///
    /// [`Runtime::start_agent_with`], [`Runtime::start_project_session_with`]
    /// and [`Runtime::start_review`] call it with [`StartOptions::caller`].
    /// `bdm start` also calls it before the claim of the bead.
    /// [`Runtime::resume_agent`] and the other commands of the list in
    /// [`CoreError::HelperCaller`] call it too.
    pub fn check_caller(&self, caller: Option<&str>) -> Result<Option<String>> {
        match caller.and_then(|name| self.view(name)) {
            Some(view) => owner_of_caller(&view.session),
            None => Ok(None),
        }
    }

    /// [`session_of_this_process`] with the panes of the last monitor tick.
    pub async fn session_of_this_process(&self) -> Result<Option<String>> {
        let panes = self.inner.state.lock().await.panes.clone();
        session_of_this_process(&panes).await
    }

    /// Reserves an agent slot for a start that does not wait (ARCHITECTURE
    /// 8.33). Take it before the claim of the bead, and hold it until the
    /// session runs. A machine without room gives a slot with a warning
    /// ([`StartSlot::warning`]).
    pub async fn take_slot(&self) -> StartSlot {
        let slot = self.decide_slot(0, false).await;
        slot.unwrap_or_else(slots::without_reservation)
    }

    /// Reserves an agent slot for a start of the queue. A machine without
    /// room gives the reason and no slot. `run_starts` is the number of beads
    /// that a delegated run of the project can start now.
    pub async fn try_slot(&self, run_starts: usize) -> std::result::Result<StartSlot, Full> {
        self.decide_slot(run_starts, true).await
    }

    async fn decide_slot(
        &self,
        run_starts: usize,
        hold: bool,
    ) -> std::result::Result<StartSlot, Full> {
        let decided = async {
            let (slots, count, room) = self.count_slots(run_starts).await?;
            blocking(move || {
                let decided = slots::decide(&slots, &room, hold);
                drop(count);
                decided
            })
            .await
        };
        decided.await.unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot count the agents");
            Err(Full::Unknown {
                error: error.to_string(),
            })
        })
    }

    /// The use of the machine now ([`Room`]). `run_starts` is as for
    /// [`Runtime::try_slot`].
    pub async fn room(&self, run_starts: usize) -> Result<Room> {
        let (_, _count, room) = self.count_slots(run_starts).await?;
        Ok(room)
    }

    /// Counts the agents under the count lock, which the result holds. The
    /// pane list comes after the lock: a start that released its reservation
    /// is then in the list.
    async fn count_slots(&self, run_starts: usize) -> Result<(Slots, crate::Flock, Room)> {
        let inner = &self.inner;
        let slots = Slots::new(&inner.paths, &inner.options.workspace);
        let locked = slots.clone();
        let count = blocking(move || locked.lock_count()).await?;
        let panes = inner.tmux.list_panes().await?;
        let (paths, config) = (inner.paths.clone(), inner.config.queue.clone());
        let project = inner.project_key.clone();
        blocking(move || {
            let quiet = chrono::TimeDelta::seconds(i64::from(config.quiet_secs));
            let users = slots::slot_users(&paths, &panes, Utc::now(), quiet);
            let room = slots::room(&slots, &config, project, users, run_starts)?;
            Ok((slots, count, room))
        })
        .await
    }

    /// Checks that the sandbox of `def` can reach the Dolt server of the
    /// workspace in the `bd` server mode.
    fn check_bd_server(&self, def: &crate::AgentDef) -> Result<()> {
        let inner = &self.inner;
        let Some(server) = BdServer::of_workspace(&inner.options.workspace) else {
            return Ok(());
        };
        let section = &inner.config.agent;
        let sockets = socket_paths(section, inner.home.as_deref())?;
        let allowed = server.allowed(&sockets, section.sandbox_local_ports);
        check_bd_server(def, Some(&server), allowed)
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
        let options = StartOptions {
            size,
            allow_more,
            ..StartOptions::default()
        };
        self.start_project_session_with(options).await
    }

    /// Starts a project session like [`Runtime::start_project_session`],
    /// with [`StartOptions`]. A project session never has a worktree, so
    /// `options.worktree` and `options.branch` have no effect.
    ///
    /// `options.project_prompt` gives the first prompt of the agent. Without
    /// it, or with `options.no_prompt`, the agent gets no prompt. A prompt
    /// that [`check_prompt`] refuses gives [`CoreError::InvalidPrompt`]
    /// before the start takes a name.
    ///
    /// A start with an owner ([`Runtime::check_caller`]) is a helper session
    /// of a project session. It does not need `options.allow_more`, because
    /// its owner is a live project session.
    ///
    /// The session is locked (ARCHITECTURE 8.29), except with
    /// `options.unlock`. When the lock does not work, the start gives
    /// [`CoreError::RootLock`].
    pub async fn start_project_session_with(&self, options: StartOptions) -> Result<SessionView> {
        if let Some(text) = &options.project_prompt {
            check_prompt(text)?;
        }
        let base = session_name_for_project(&self.inner.options.project_root);
        let brief = BeadBrief::default();
        let target = Target {
            bead_id: "",
            review: None,
            branch: None,
            earlier: None,
        };
        let started = self
            .start(target, &brief, base, WorktreeMode::Off, &options)
            .await?;
        Ok(started.view)
    }

    /// Starts a review session (ARCHITECTURE 8.17): an agent that reviews
    /// the open pull request `review` in a new detached worktree at its
    /// head commit. `bead_id` is the bead of the pull request, empty when it
    /// has none. The agent writes its findings to a comment on the bead,
    /// else to its terminal.
    ///
    /// Each review gets its own session and worktree, also with a live
    /// session on the bead or on the pull request: `options.allow_more`,
    /// `options.worktree` and `options.branch` have no effect. The sandbox
    /// setting applies as for a bead session.
    pub async fn start_review(
        &self,
        bead_id: &str,
        review: &ReviewBrief,
        options: StartOptions,
    ) -> Result<Started> {
        let root = &self.inner.options.project_root;
        let base = session_name_for_review(root, review.number);
        let brief = BeadBrief::default();
        let target = Target {
            bead_id,
            review: Some(ReviewTarget::PullRequest(review)),
            branch: None,
            earlier: None,
        };
        self.start(target, &brief, base, WorktreeMode::Required, &options)
            .await
    }

    /// The base branch of a pull request or of a review: `given` (for
    /// example `--base` of `bdm pr` and `bdm review --branch`), else the
    /// setting `agent.base_branch`, else the branch of the main worktree
    /// (ARCHITECTURE 8.9). The base in the record of a session comes before
    /// the setting ([`AgentSession::base`]): the caller gives it.
    pub async fn base_branch(&self, given: Option<&str>) -> Result<String> {
        let setting = given.or(self.inner.config.agent.base_branch.as_deref());
        worktree::base_branch(&self.inner.options.project_root, setting).await
    }

    /// Checks the branch `branch` for a branch review and reads its head
    /// commit (ARCHITECTURE 8.17, [`worktree::branch_review`]). `base` is
    /// the base branch of the caller. Without it, the record of the newest
    /// session with the branch gives the base ([`AgentSession::base`]), else
    /// the base branch follows [`Runtime::base_branch`].
    /// `bdm` does not run `git fetch`. Nothing
    /// starts: [`Runtime::start_branch_review`] takes the result.
    pub async fn branch_review(&self, branch: &str, base: Option<&str>) -> Result<BranchReview> {
        let sessions = self.current();
        let setting = self.inner.config.agent.base_branch.as_deref();
        let base = base
            .or_else(|| recorded_base(&sessions, branch))
            .or(setting);
        worktree::branch_review(&self.inner.options.project_root, branch, base).await
    }

    /// Starts a branch review session (ARCHITECTURE 8.17): an agent that
    /// reviews the local branch of `review` without a pull request, in a
    /// new detached worktree at the head commit `review.head_oid`.
    /// [`Runtime::branch_review`] gives `review`. `bead_id` is the bead of
    /// the branch, empty when it has none.
    ///
    /// The session name is `bdm-review-<branch>` with `-` for each `/`,
    /// then `-2`, `-3`. The rules of [`Runtime::start_review`] apply: each
    /// review gets its own session and worktree, the sandbox setting
    /// applies, and the session is not an agent of its bead.
    pub async fn start_branch_review(
        &self,
        bead_id: &str,
        review: &BranchReview,
        options: StartOptions,
    ) -> Result<Started> {
        let base = session_name_for_branch_review(&review.branch);
        let brief = BeadBrief::default();
        let target = Target {
            bead_id,
            review: Some(ReviewTarget::Branch(review)),
            branch: None,
            earlier: None,
        };
        self.start(target, &brief, base, WorktreeMode::Required, &options)
            .await
    }

    /// Starts a validation session (ARCHITECTURE 8.21): an agent that runs
    /// the checks of `brief` in its sandbox, in a new detached worktree at
    /// the commit `brief.head_oid`. `bdm` writes the list of the checks to
    /// the result directory of the session, and runs none of them itself.
    ///
    /// An agent whose launch plan forces no sandbox gives
    /// [`CoreError::ValidationSandbox`], also with `agent.sandbox = false`,
    /// before the start takes a name or a worktree.
    pub async fn start_validation(
        &self,
        brief: &ChecksBrief,
        options: StartOptions,
    ) -> Result<Started> {
        let config = &self.inner.config;
        let agent = options.agent.as_deref().unwrap_or(&config.agent.default);
        let def = self.inner.agents.require(agent)?;
        check_validation(def, &config.agent_config(agent), config.agent.sandbox)?;
        let base = session_name_for_validation(&brief.run);
        let target = Target {
            bead_id: "",
            review: Some(ReviewTarget::Checks(brief)),
            branch: None,
            earlier: None,
        };
        let bead = BeadBrief::default();
        self.start(target, &bead, base, WorktreeMode::Required, &options)
            .await
    }

    /// Starts a reader session (ARCHITECTURE 8.40): an agent that reads the
    /// text of the bead `bead_id` in the prompt of `brief`, in a new detached
    /// worktree at the commit `brief.head_oid`. The sandbox opens only that
    /// worktree and the result directory of the session.
    ///
    /// As for [`Runtime::start_validation`], an agent whose launch plan
    /// forces no sandbox gives an error: [`CoreError::ReadingSandbox`].
    pub async fn start_reading(
        &self,
        bead_id: &str,
        brief: &ReadingBrief,
        options: StartOptions,
    ) -> Result<Started> {
        let config = &self.inner.config;
        let agent = options.agent.as_deref().unwrap_or(&config.agent.default);
        let def = self.inner.agents.require(agent)?;
        check_validation(def, &config.agent_config(agent), config.agent.sandbox)
            .map_err(reading_sandbox)?;
        let target = Target {
            bead_id,
            review: Some(ReviewTarget::Reading(brief)),
            branch: None,
            earlier: None,
        };
        let (bead, base) = (
            BeadBrief::default(),
            session_name_for_reading(bead_id, brief.task),
        );
        self.start(target, &bead, base, WorktreeMode::Required, &options)
            .await
    }

    /// The commit that a reader session gets: the head of the base branch.
    pub async fn reading_commit(&self) -> Result<String> {
        let base = self.base_branch(None).await?;
        let head = worktree::base_head(&self.inner.options.project_root, &base).await?;
        Ok(head.commit)
    }

    /// The head commit and the number of changed tracked files of the
    /// worktree of the session `name` now ([`worktree::tree_state`]).
    pub async fn worktree_head(&self, name: &str) -> Result<(String, u32)> {
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        let tree = view
            .session
            .worktree
            .ok_or_else(|| CoreError::NoWorktree(name.to_owned()))?;
        worktree::tree_state(&self.inner.options.project_root, &tree.path).await
    }

    /// Starts an agent session. An empty bead id without a review gives a
    /// project session. `base` is the first session name to try.
    ///
    /// A review start that fails removes the worktree that it made. It holds
    /// the session name until then, so another start does not find the
    /// directory. The worktree of a bead stays: the next start uses it again.
    async fn start(
        &self,
        target: Target<'_>,
        bead: &BeadBrief,
        base: String,
        mode: WorktreeMode,
        options: &StartOptions,
    ) -> Result<Started> {
        let mut held = Held::default();
        // Until the session runs. A project session without an owner uses no
        // slot.
        let _slot = match &options.slot {
            Some(slot) => Some(slot.clone()),
            None if target.bead_id.is_empty()
                && target.review.is_none()
                && self.check_caller(options.caller.as_deref())?.is_none() =>
            {
                None
            }
            None => {
                let slot = self.take_slot().await;
                if let Some(warning) = slot.warning() {
                    tracing::warn!(warning, "start of an agent");
                }
                Some(slot)
            }
        };
        let started = self
            .start_held(target, bead, base, mode, options, &mut held)
            .await;
        if let Some(path) = held.review_tree {
            self.discard_tree(&path).await;
        }
        started
    }

    /// The steps of [`Runtime::start`]. `held` gets what the start must
    /// release or remove when it fails.
    async fn start_held(
        &self,
        target: Target<'_>,
        bead: &BeadBrief,
        base: String,
        mode: WorktreeMode,
        options: &StartOptions,
        held: &mut Held,
    ) -> Result<Started> {
        let Target {
            bead_id,
            review,
            branch,
            earlier,
        } = target;
        let inner = &self.inner;
        let agent = options
            .agent
            .clone()
            .unwrap_or_else(|| inner.config.agent.default.clone());
        // An unknown agent, a model or an effort that the agent cannot get,
        // or an agent that cannot start in its sandbox, fails before the
        // start takes a name or a worktree.
        let def = inner.agents.require(&agent)?;
        let agent_config = inner.config.agent_config(&agent);
        let model = start_model(def, &agent_config, options.model.as_ref())?;
        let effort = start_effort(def, &agent_config, options.effort.as_ref())?;
        let sandboxed = (!bead_id.is_empty() || review.is_some()) && inner.config.agent.sandbox;
        // A record of another session never gives its name to a review,
        // because its worktree can stay.
        let key = target_key(bead_id, review);
        let allow_more = options.allow_more || review.is_some();
        let reading = match review {
            Some(ReviewTarget::Reading(brief)) => Some(brief),
            _ => None,
        };
        if sandboxed {
            check_sandbox(def, &agent_config)?;
            // A reader session does not use `bd`.
            if reading.is_none() {
                self.check_bd_server(def)?;
            }
        }
        // Outside a worktree, the git directories do not depend on the name.
        let mut git_dirs = None;
        if sandboxed && mode == WorktreeMode::Off {
            git_dirs = worktree::git_dirs(&inner.options.project_root, None).await?;
        }
        // git and the test of the lock run before the state lock, so the
        // monitor does not wait for them.
        let project = bead_id.is_empty() && review.is_none();
        let (root_lock, root_start) = if project {
            let lock = self
                .root_lock(options.unlock, options.caller.as_deref())
                .await?;
            (lock, self.root_start().await)
        } else {
            (None, None)
        };
        let size = options.size;
        let mut state = inner.state.lock().await;
        let dir = self.starts_dir();
        let selection = blocking(move || locks::lock_selection(&dir)).await?;
        // The tick comes after the selection lock: a start of another process
        // that ended before it is visible.
        self.tick(&mut state, false).await?;
        // A helper session as the caller fails before the start takes a name.
        let owner = self.check_caller(options.caller.as_deref())?;
        // The owner of a helper project session is a live project session,
        // so the test for a live project session would always refuse.
        let helper_project = owner.is_some() && bead_id.is_empty() && review.is_none();
        let refuse_live = !allow_more && !helper_project;
        if refuse_live {
            self.refuse_live_bead(bead_id, None).await?;
        }
        if review.is_none() && !bead_id.is_empty() {
            self.check_voyage(bead_id, options.voyage.as_deref())
                .await?;
        }
        let reservation = self.reserve_name(&state, &base, &key).await?;
        drop(selection);
        let name = reservation.name().to_owned();
        held.name = Some(reservation);
        let (mut promotion, warning) = match (review, mode) {
            (Some(_), _) | (None, WorktreeMode::Off) => (None, None),
            (None, _) => options.recorded_promotion(),
        };
        let mut warnings = Vec::from_iter(warning);
        let mut start_commit = None;
        let mut paths = match (review, mode) {
            (Some(_), _) | (None, WorktreeMode::Off) => None,
            // No path is accepted at the start.
            (None, _) => options
                .paths
                .clone()
                .map(|paths| SessionPaths::new(paths.expected)),
        };
        let (workdir, worktree) = if mode == WorktreeMode::Off {
            (inner.options.project_root.clone(), None)
        } else {
            // git can take seconds, so the monitor runs while git works.
            drop(state);
            let prepared = match review {
                Some(ReviewTarget::PullRequest(review)) => self.prepare_review(&name, review).await,
                Some(ReviewTarget::Branch(review)) => {
                    self.prepare_branch_review(&name, review).await
                }
                Some(ReviewTarget::Checks(brief)) => {
                    // The same detached worktree as for a review of the
                    // proposal branch.
                    let proposal = BranchReview {
                        branch: proposal_branch(&brief.run),
                        base: String::new(),
                        head_oid: brief.head_oid.clone(),
                    };
                    self.prepare_branch_review(&name, &proposal).await
                }
                Some(ReviewTarget::Reading(brief)) => self.prepare_reading(&name, brief).await,
                None => {
                    let promotion = promotion.as_mut();
                    self.prepare_worktree(&name, bead_id, branch, earlier, promotion)
                        .await
                }
            };
            if review.is_some()
                && let Ok(prepared) = &prepared
            {
                held.review_tree = Some(prepared.worktree.path.clone());
            }
            // A review and a check run get no copy: their code can come from
            // another person, and a check must see only the commit.
            if review.is_none()
                && let Ok(prepared) = &prepared
                && !prepared.reused
            {
                let (root, tree) = (&inner.options.project_root, &prepared.worktree.path);
                let entries = &inner.config.agent.worktree_copy;
                for warning in worktree_copy::copy(root, tree, entries).await {
                    tracing::warn!(session = %name, %warning, "copy into the worktree");
                    warnings.push(StartWarning::WorktreeCopy(warning));
                }
            }
            if sandboxed && let Ok(prepared) = &prepared {
                let tree = Some(prepared.worktree.path.as_path());
                git_dirs = worktree::git_dirs(&inner.options.project_root, tree).await?;
            }
            if review.is_none()
                && let Ok(prepared) = &prepared
            {
                let old = self.view(&name).map(|view| view.session);
                let kept = old.as_ref().filter(|_| !options.no_earlier_work);
                start_commit = self.start_commit(prepared, bead_id, kept).await?;
                if let Some(earlier) = earlier
                    && !old.is_some_and(|old| same_worktree(&old, prepared, bead_id))
                {
                    start_commit = Some(earlier.start_commit.clone());
                }
            }
            state = inner.state.lock().await;
            let prepared = match prepared {
                Ok(prepared) => Some(prepared),
                Err(CoreError::NotGitRepository { dir }) if mode == WorktreeMode::Preferred => {
                    tracing::warn!(dir = %dir.display(), "not in a git repository: no worktree");
                    warnings = vec![StartWarning::NotGitRepository];
                    promotion = None;
                    paths = None;
                    None
                }
                Err(err) => return Err(err),
            };
            // A tmux session from outside `bdm` can have used the name in the
            // meantime.
            self.tick(&mut state, false).await?;
            if refuse_live {
                self.refuse_live_bead(bead_id, Some(&name)).await?;
            }
            if !self.name_is_free(&state, &name, &key) {
                return Err(TmuxError::DuplicateSession(name).into());
            }
            match prepared {
                Some(prepared) => (prepared.workdir, Some(prepared.worktree)),
                None => (inner.options.project_root.clone(), None),
            }
        };
        self.clear_dead_session(&state, &name).await?;

        let checks = match review {
            Some(ReviewTarget::Checks(brief)) => Some(brief),
            _ => None,
        };
        let access = match (reading, owner.is_some() || checks.is_some()) {
            (Some(_), _) => Access::Reading,
            _ if checks.is_some_and(|brief| brief.voyage) => Access::Checks,
            (None, true) => Access::Result,
            (None, false) => Access::Work,
        };
        let rules = if sandboxed {
            let (tree, git) = (worktree.as_ref(), git_dirs.as_ref());
            Some(
                self.sandbox_rules(def, &name, &workdir, tree, git, access)
                    .await?,
            )
        } else {
            None
        };
        let new_id = Uuid::new_v4().to_string();
        let wrapper = start_wrapper(
            bead_id,
            review,
            options.no_wrapper,
            &inner.config.agent.wrapper,
        );
        let plan = LaunchPlan::build(&LaunchRequest {
            def,
            config: &agent_config,
            paths: &inner.paths,
            bead_id,
            bead,
            session_name: &name,
            agent_session_id: Some(&new_id),
            project_root: &workdir,
            workspace: &inner.options.workspace,
            bdm_exe: &inner.options.bdm_exe,
            tmux_socket: Some(&inner.options.tmux_socket),
            bd: inner.options.bd.as_deref(),
            mode: LaunchMode::Start,
            sandbox: rules.as_ref(),
            root_lock: root_lock.as_ref(),
            review,
            wrapper: &wrapper,
            wrapper_bdm: inner.config.agent.wrapper_bdm.as_deref(),
            no_prompt: options.no_prompt,
            project_prompt: options.project_prompt.as_deref(),
            branch: worktree.as_ref().map(|tree| tree.branch.as_str()),
            model: model.as_deref(),
            effort: effort.as_deref(),
            owner: owner.as_deref(),
            promotion: promotion.as_ref(),
            permitted: self.permitted(paths.as_ref()),
        })?;
        let validation = match checks {
            Some(brief) => Some(Validation {
                run: brief.run.clone(),
                head_oid: brief.head_oid.clone(),
                voyage: brief.voyage,
                sandbox: validation_sandbox(&agent, &plan)?,
            }),
            None => None,
        };
        if reading.is_some() {
            validation_sandbox(&agent, &plan).map_err(reading_sandbox)?;
        }
        let input = match (checks, reading.and_then(|brief| brief.diff.clone())) {
            (Some(brief), _) => LaunchInput::Checks(CheckRequest::new(brief, &workdir)),
            (None, Some(diff)) => LaunchInput::Change(diff),
            (None, None) => LaunchInput::None,
        };
        let plan = self
            .write_launch_files(
                plan,
                def,
                &name,
                LaunchMode::Start,
                access.has_result(),
                input,
            )
            .await?;

        let record = AgentSession {
            name: name.clone(),
            bead_id: bead_id.to_owned(),
            agent: agent.clone(),
            workdir: plan.workdir.clone(),
            agent_session_id: plan.agent_session_id.clone(),
            created_at: Utc::now(),
            resumed_at: None,
            start_prompt: plan.prompt.is_some(),
            ended_at: None,
            exit_code: None,
            review: match review {
                Some(ReviewTarget::PullRequest(review)) => Some(Review {
                    number: review.number,
                    url: review.url.clone(),
                    head_oid: review.head_oid.clone(),
                }),
                _ => None,
            },
            branch_review: match review {
                Some(ReviewTarget::Branch(review)) => Some(review.clone()),
                _ => None,
            },
            validation,
            reading: reading.map(|brief| Reading {
                operation: brief.operation,
                head_oid: brief.head_oid.clone(),
                task: brief.task,
            }),
            worktree,
            wrapper: Some(wrapper),
            sandbox: Some(rules.is_some()),
            model,
            effort,
            custom_name: None,
            owner,
            promotion,
            paths,
            start_commit,
            root_start,
            root_lock: project.then(|| lock_state(root_lock.as_ref())),
            run: options.run.clone(),
        };
        let made = self.new_session(&record, plan, size).await;
        if self.can_have_session(&name, &made).await {
            // The agent can run in the worktree now.
            held.review_tree = None;
        }
        made?;
        let stored = record.clone();
        inner
            .store
            .update_async(move |records| {
                records.retain(|r| r.name != stored.name);
                records.push(stored);
            })
            .await?;
        // The tmux session and the record hold the name now.
        if let Some(reservation) = held.name.take() {
            release_name(reservation).await;
        }
        let project = record.is_project();
        let owner = record.owner.as_deref().unwrap_or_default();
        tracing::info!(session = %name, bead = bead_id, project, owner, "agent started");
        self.tick(&mut state, false).await?;
        let view = self
            .view(&name)
            .ok_or_else(|| CoreError::UnknownSession(name.clone()))?;
        Ok(Started { view, warnings })
    }

    /// The lock of a new run of a project session. `None` with `unlock`,
    /// which only the operator can use.
    async fn root_lock(&self, unlock: bool, caller: Option<&str>) -> Result<Option<RootLock>> {
        let options = &self.inner.options;
        let root = &options.project_root;
        if unlock {
            check_operator(root, caller, "start a project session without the lock").await?;
            return Ok(None);
        }
        let git = worktree::git_dirs(root, None).await?;
        let input = LockInput {
            root: root.clone(),
            workspace: options.workspace.clone(),
            git,
            worktree_dir: self.inner.config.agent.worktree_dir.clone(),
            data_dir: self.inner.paths.data_dir().to_path_buf(),
        };
        let given = options.lock_program.clone();
        let lock = blocking(move || {
            let program = match given {
                Some(program) => program,
                None => LockProgram::find().map_err(|reason| CoreError::RootLock { reason })?,
            };
            RootLock::prepare(program, &input)
        })
        .await?;
        // A `bdm` in a locked session starts a helper session. Seatbelt
        // cannot start inside Seatbelt, so the test would fail there. The
        // session itself starts in the tmux server, outside the lock.
        if root_is_writable(root).await? {
            lock.test().await?;
        }
        Ok(Some(lock))
    }

    /// The start state of a project session: the git state of the project
    /// root now. `None` when git cannot read it, for example outside a git
    /// repository. The session starts also without it.
    async fn root_start(&self) -> Option<RootStart> {
        let (root, points) = (&self.inner.options.project_root, self.root_mount_points());
        match root_changes::read_start(root, &points).await {
            Ok(start) => Some(start),
            Err(err) => {
                tracing::debug!(%err, "no start state of the project root");
                None
            }
        }
    }

    /// Starts an exited session again with the `resume_args` of its agent,
    /// for example `claude --resume <uuid>`. An agent without `resume_args`
    /// gives [`CoreError::ResumeNotSupported`]. When the agent selects its
    /// own session id and the record does not have it, the resume searches
    /// the session list of the agent first. A search without a result gives
    /// [`CoreError::SessionIdNotFound`].
    ///
    /// A project session is locked again, also when the operator unlocked
    /// its last run (ARCHITECTURE 8.29).
    ///
    /// `caller` is the agent session that asks, `None` for the operator. A
    /// helper session gives [`CoreError::HelperCaller`]
    /// ([`Runtime::check_caller`]).
    pub async fn resume_agent(
        &self,
        name: &str,
        size: (u16, u16),
        caller: Option<&str>,
    ) -> Result<SessionView> {
        self.check_caller(caller)?;
        self.resume(name, size, false, None).await
    }

    /// Runs the project session `name` without the lock of the project root
    /// (ARCHITECTURE 8.29). Only the operator can do this: `caller` is the
    /// agent session that asks. A live session stops first, then the same
    /// conversation resumes. A session that cannot resume does not stop.
    pub async fn unlock_session(
        &self,
        name: &str,
        size: (u16, u16),
        caller: Option<&str>,
    ) -> Result<SessionView> {
        let inner = &self.inner;
        let root = &inner.options.project_root;
        check_operator(root, caller, "unlock a project session").await?;
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        let session = &view.session;
        if !session.is_project() {
            return Err(CoreError::NoRootLock(name.to_owned()));
        }
        if view.is_live() {
            let def = inner.agents.require(&session.agent)?;
            if !def.launch.can_resume() {
                return Err(CoreError::ResumeNotSupported {
                    name: name.to_owned(),
                    agent: def.name.clone(),
                });
            }
            if def.launch.resume_needs_session_id() && session.agent_session_id.is_none() {
                let not_found = |reason: String| CoreError::SessionIdNotFound {
                    name: name.to_owned(),
                    agent: def.name.clone(),
                    reason,
                };
                let found = if self.needs_session_id(session) {
                    self.find_session_id(session, None).await
                } else {
                    Ok(None)
                };
                let id = found.map_err(not_found)?.ok_or_else(|| {
                    not_found("the conversation has no session id yet".to_owned())
                })?;
                self.save_session_id(session, &id).await?;
            }
            self.stop_agent(name).await?;
        }
        self.resume(name, size, true, caller).await
    }

    async fn resume(
        &self,
        name: &str,
        size: (u16, u16),
        unlock: bool,
        caller: Option<&str>,
    ) -> Result<SessionView> {
        if !is_valid_session_name(name) {
            return Err(CoreError::InvalidSessionName(name.to_owned()));
        }
        // The git directories of the sandbox come before the state lock, so
        // the monitor does not wait for git.
        let sandbox_git = match self.view(name) {
            Some(view) if self.sandboxed(&view.session) => {
                let tree = view
                    .session
                    .worktree
                    .as_ref()
                    .map(|tree| tree.path.as_path());
                Some(worktree::git_dirs(&self.inner.options.project_root, tree).await?)
            }
            _ => None,
        };
        // The project root can change while the session is exited, so each
        // run has its own start state.
        let (root_lock, root_start) = match self.view(name) {
            Some(view) if view.session.is_project() => (
                self.root_lock(unlock, caller).await?,
                self.root_start().await,
            ),
            _ => (None, None),
        };
        let mut state = self.inner.state.lock().await;
        let key = self
            .view(name)
            .map(|view| name_key(&view.session))
            .unwrap_or_default();
        let hold = self.hold_name(name, locks::Purpose::Run(key)).await?;
        // The tick comes after the name lock: an operation of another
        // process on the session that ended before it is visible.
        self.tick(&mut state, false).await?;
        let view = self.exited_view(name)?;
        if !view.session.bead_id.is_empty()
            && !view.session.is_review()
            && !view.session.is_validation()
        {
            let dir = self.starts_dir();
            let _selection = blocking(move || locks::lock_selection(&dir)).await?;
            self.check_voyage(&view.session.bead_id, None).await?;
        }
        let is_dir = tokio::fs::metadata(&view.session.workdir)
            .await
            .is_ok_and(|meta| meta.is_dir());
        if !is_dir {
            return Err(CoreError::WorkdirMissing {
                name: name.to_owned(),
                path: view.session.workdir,
            });
        }
        let inner = &self.inner;
        let mut record = view.session;
        let def = inner.agents.require(&record.agent)?;
        if def.launch.resume_needs_session_id() && self.needs_session_id(&record) {
            // The search runs without the state lock. The name lock stops
            // other operations on the session in the meantime.
            drop(state);
            let found = self.find_session_id(&record, record.ended_at).await;
            state = inner.state.lock().await;
            self.tick(&mut state, false).await?;
            record = self.exited_view(name)?.session;
            let not_found = |reason: String| CoreError::SessionIdNotFound {
                name: name.to_owned(),
                agent: def.name.clone(),
                reason,
            };
            let id = found.map_err(not_found)?.ok_or_else(|| {
                not_found(format!(
                    "the session list has no new session in {}",
                    record.workdir.display()
                ))
            })?;
            if !self.save_session_id(&record, &id).await? {
                return Err(not_found(format!(
                    "another agent session has the session {id}"
                )));
            }
            record.agent_session_id = Some(id);
        }
        let agent_config = inner.config.agent_config(&record.agent);
        let access = if record.is_reading() {
            Access::Reading
        } else if record
            .validation
            .as_ref()
            .is_some_and(|checks| checks.voyage)
        {
            Access::Checks
        } else if record.owner.is_some() || record.is_validation() {
            Access::Result
        } else {
            Access::Work
        };
        let rules = if self.sandboxed(&record) {
            let git = match sandbox_git {
                Some(git) => git,
                None => {
                    let tree = record.worktree.as_ref().map(|tree| tree.path.as_path());
                    worktree::git_dirs(&inner.options.project_root, tree).await?
                }
            };
            let tree = record.worktree.as_ref();
            let workdir = &record.workdir;
            Some(
                self.sandbox_rules(def, name, workdir, tree, git.as_ref(), access)
                    .await?,
            )
        } else {
            None
        };
        // A record without the wrapper of the start (an adopted session or
        // an old record) uses the current setting. It never falls back to
        // no wrapper, because that runs the agent outside the environment of
        // the operator.
        let wrapper = resume_wrapper(&record, &inner.config.agent.wrapper);
        // The agent finds its old session only in the old working directory.
        // The plan comes before the kill of the dead pane, so a session that
        // cannot resume keeps its last output.
        let pull_request = record.review.as_ref().map(|review| ReviewBrief {
            number: review.number,
            url: review.url.clone(),
            head_oid: review.head_oid.clone(),
            ..ReviewBrief::default()
        });
        let checks = record.validation.as_ref().map(|validation| ChecksBrief {
            run: validation.run.clone(),
            head_oid: validation.head_oid.clone(),
            checks: Vec::new(),
            voyage: validation.voyage,
        });
        let reading = record.reading.as_ref().map(|reading| ReadingBrief {
            operation: reading.operation,
            head_oid: reading.head_oid.clone(),
            task: reading.task,
            prompt: String::new(),
            diff: None,
        });
        let review = match (&pull_request, &record.branch_review, &checks) {
            _ if reading.is_some() => reading.as_ref().map(ReviewTarget::Reading),
            (Some(review), _, _) => Some(ReviewTarget::PullRequest(review)),
            (None, Some(review), _) => Some(ReviewTarget::Branch(review)),
            (None, None, Some(brief)) => Some(ReviewTarget::Checks(brief)),
            (None, None, None) => None,
        };
        let plan = LaunchPlan::build(&LaunchRequest {
            def,
            config: &agent_config,
            paths: &inner.paths,
            bead_id: &record.bead_id,
            bead: &BeadBrief::default(),
            session_name: name,
            agent_session_id: record.agent_session_id.as_deref(),
            project_root: &record.workdir,
            workspace: &inner.options.workspace,
            bdm_exe: &inner.options.bdm_exe,
            tmux_socket: Some(&inner.options.tmux_socket),
            bd: inner.options.bd.as_deref(),
            mode: LaunchMode::Resume,
            sandbox: rules.as_ref(),
            root_lock: root_lock.as_ref(),
            review,
            wrapper: &wrapper,
            wrapper_bdm: inner.config.agent.wrapper_bdm.as_deref(),
            no_prompt: false,
            project_prompt: None,
            branch: record.worktree.as_ref().map(|tree| tree.branch.as_str()),
            model: record.model.as_deref(),
            effort: record.effort.as_deref(),
            owner: record.owner.as_deref(),
            promotion: record.promotion.as_ref(),
            permitted: self.permitted(record.paths.as_ref()),
        })?;
        if record.is_validation() {
            validation_sandbox(&record.agent, &plan)?;
        }
        if record.is_reading() {
            validation_sandbox(&record.agent, &plan).map_err(reading_sandbox)?;
        }
        self.clear_dead_session(&state, name).await?;
        let plan = self
            .write_launch_files(
                plan,
                def,
                name,
                LaunchMode::Resume,
                access.has_result(),
                LaunchInput::None,
            )
            .await?;

        record.resumed_at = Some(Utc::now());
        record.start_prompt = false;
        record.ended_at = None;
        record.exit_code = None;
        record.wrapper = Some(wrapper);
        record.sandbox = Some(rules.is_some());
        record.root_start = root_start;
        record.root_lock = record.is_project().then(|| lock_state(root_lock.as_ref()));
        self.new_session(&record, plan, size).await?;
        let resumed = record.clone();
        inner
            .store
            .update_async(move |records| {
                match records.iter_mut().find(|r| r.name == resumed.name) {
                    Some(stored) => {
                        stored.resumed_at = resumed.resumed_at;
                        stored.start_prompt = resumed.start_prompt;
                        stored.wrapper.clone_from(&resumed.wrapper);
                        stored.sandbox = resumed.sandbox;
                        stored.root_start.clone_from(&resumed.root_start);
                        stored.root_lock = resumed.root_lock;
                        stored.ended_at = None;
                        stored.exit_code = None;
                    }
                    None => records.push(resumed),
                }
            })
            .await?;
        release_name(hold).await;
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
        let stopped = name.to_owned();
        self.inner
            .store
            .update_async(move |records| {
                if let Some(record) = records.iter_mut().find(|r| r.name == stopped) {
                    record.ended_at.get_or_insert(now);
                }
            })
            .await?;
        tracing::info!(session = name, "agent stopped");
        self.tick(&mut state, false).await
    }

    /// Removes the record of an exited session. The git worktree and the
    /// branch of the session stay.
    pub async fn forget_session(&self, name: &str) -> Result<()> {
        // The name becomes part of file paths below.
        if !is_valid_session_name(name) {
            return Err(CoreError::InvalidSessionName(name.to_owned()));
        }
        let mut state = self.inner.state.lock().await;
        let hold = self.hold_name(name, locks::Purpose::Remove).await?;
        self.forget_exited(&mut state, name).await?;
        release_name(hold).await;
        Ok(())
    }

    /// Removes the git worktree of an exited session with
    /// `git worktree remove`, without `--force`, then stops the terminals in
    /// the worktree and removes the record of the session like
    /// [`Runtime::forget_session`]. With `delete_branch`,
    /// `git branch -d` (never `-D`) then deletes the branch of the worktree.
    /// When git refuses, the branch of a merged pull request goes too
    /// ([`crate::merged::MergedHeads::delete_branch`]), so `gh` can run.
    ///
    /// The mount point files that the sandbox of the session left go first
    /// ([`worktree::remove`]).
    ///
    /// git refuses a worktree with changes that are not committed or with
    /// untracked files: the error has the message of git, and the worktree
    /// and the record stay. A live session gives [`CoreError::SessionLive`],
    /// a session without a worktree [`CoreError::NoWorktree`]. A branch that
    /// git does not delete gives [`BranchOutcome::NotDeleted`], not an error.
    pub async fn remove_worktree(
        &self,
        name: &str,
        delete_branch: bool,
    ) -> Result<RemovedWorktree> {
        if !is_valid_session_name(name) {
            return Err(CoreError::InvalidSessionName(name.to_owned()));
        }
        let inner = &self.inner;
        let mut state = inner.state.lock().await;
        let hold = self.hold_name(name, locks::Purpose::Remove).await?;
        self.tick(&mut state, false).await?;
        let session = self.exited_view(name)?.session;
        let base = session.base().map(str::to_owned);
        let points = monitor::mount_points(&inner.agents, &session);
        let tree = session
            .worktree
            .ok_or_else(|| CoreError::NoWorktree(name.to_owned()))?;
        // git can take seconds, so the monitor runs while git works. The name
        // lock stops a resume of the session in the meantime.
        drop(state);
        // The path stops to resolve when git removes the worktree.
        let given = tree.path.clone();
        let real = blocking(move || Ok(canonical_path(&given))).await?;
        let branch = self
            .remove_tree(&tree, &points, base.as_deref(), delete_branch)
            .await?;
        let mut state = inner.state.lock().await;
        let terminals = self
            .stop_terminals_in(&[tree.path.as_path(), real.as_path()])
            .await;
        self.forget_exited(&mut state, name).await?;
        release_name(hold).await;
        tracing::info!(
            session = name,
            ?branch,
            terminals,
            "worktree of the agent session removed"
        );
        Ok(RemovedWorktree {
            worktree: tree,
            branch,
            terminals,
        })
    }

    /// Sends named keys to a live agent or to a terminal, for example
    /// `Enter`, `BTab` or `C-c`.
    pub async fn send_keys(&self, name: &str, keys: &[&str]) -> Result<()> {
        self.live_pane(name)?;
        self.inner.tmux.send_keys(name, keys).await?;
        Ok(())
    }

    /// Writes bytes to the input of a live agent or of a terminal, for
    /// example an SGR mouse wheel event.
    pub async fn send_bytes(&self, name: &str, bytes: &[u8]) -> Result<()> {
        self.live_pane(name)?;
        self.inner.tmux.send_bytes(name, bytes).await?;
        Ok(())
    }

    /// Types text into a live agent or a terminal. No `Enter` follows.
    pub async fn send_literal(&self, name: &str, text: &str) -> Result<()> {
        self.live_pane(name)?;
        self.inner.tmux.send_literal(name, text).await?;
        Ok(())
    }

    /// Pastes text into a live agent or a terminal as one bracketed paste.
    pub async fn paste(&self, name: &str, text: &str) -> Result<()> {
        self.live_pane(name)?;
        self.inner.tmux.paste(name, text).await?;
        Ok(())
    }

    /// Sends a follow-up prompt to the idle agent session `name`: `bdm send`
    /// (ARCHITECTURE 8.8).
    ///
    /// 1. [`check_send_prompt`] checks the text before a tmux call.
    /// 2. One monitor tick ([`Runtime::refresh`]) reads the status of the
    ///    session. Only `Idle` passes. Each other status gives
    ///    [`CoreError::SessionNotIdle`], and the pane gets no key. A name that
    ///    is not an agent session, for example a terminal, gives
    ///    [`CoreError::UnknownSession`].
    /// 3. The send takes the send lock of the session, so two sends, also of
    ///    two processes, run one after the other. After 20 seconds, the wait
    ///    ends with [`CoreError::SendInProgress`].
    /// 4. Under the lock, it reads the status again. The status can stay
    ///    `Idle` for a short time after a send. Thus the status must stay
    ///    `Idle` until 5 seconds ([`IDLE_SETTLE`]) after the last send.
    /// 5. A pane capture must show no dialog ([`shows_dialog`]). The status of
    ///    an agent with hooks does not show a dialog that sends no hook. A
    ///    dialog gives [`CoreError::SessionNotIdle`] with `Waiting`.
    /// 6. The text without the whitespace at its end goes to the pane as one
    ///    paste ([`Runtime::paste`]). After 300 ms, `Enter` follows
    ///    ([`Runtime::send_keys`]). A line break at the end of the paste
    ///    would give an empty last line in the input of the agent.
    ///
    /// The checks and the paste are different steps. The agent can open a
    /// dialog between them, and then the paste and `Enter` go to the
    /// dialog. The caller check of a helper session is a task of the caller
    /// ([`Runtime::check_caller`]).
    pub async fn send_prompt(&self, name: &str, text: &str) -> Result<()> {
        check_send_prompt(text)?;
        let text = text.trim_end();
        self.idle_session(name).await?;
        let path = self.inner.paths.session_send_lock_file(name);
        let lock = blocking(move || locks::lock_send(&path, SEND_LOCK_LIMIT)).await?;
        let mut lock = lock.ok_or_else(|| CoreError::SendInProgress {
            name: name.to_owned(),
            seconds: SEND_LOCK_LIMIT.as_secs(),
        })?;
        let session = loop {
            let session = self.idle_session(name).await?;
            let rest = settle_rest(lock.last_send(), Utc::now());
            if rest.is_zero() {
                break session;
            }
            tokio::time::sleep(rest.min(SEND_SETTLE_POLL)).await;
        };
        if let Some(def) = self.inner.agents.get(&session.agent) {
            let pane = self.capture(name, CaptureRequest::default()).await?;
            if shows_dialog(def, &pane) {
                return Err(CoreError::SessionNotIdle {
                    name: name.to_owned(),
                    status: AgentStatus::Waiting,
                });
            }
        }
        // The time goes to the file before the paste: when the write fails,
        // the pane got no key.
        let _lock = blocking(move || {
            lock.record_send(Utc::now())?;
            Ok(lock)
        })
        .await?;
        self.paste(name, text).await?;
        tokio::time::sleep(SEND_ENTER_DELAY).await;
        self.send_keys(name, &["Enter"]).await
    }

    /// The session `name` after one monitor tick, when its status is `Idle`.
    async fn idle_session(&self, name: &str) -> Result<AgentSession> {
        self.refresh().await?;
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        if view.status != AgentStatus::Idle {
            return Err(CoreError::SessionNotIdle {
                name: name.to_owned(),
                status: view.status,
            });
        }
        Ok(view.session)
    }

    /// Captures the pane of a session or of a terminal.
    pub async fn capture(&self, name: &str, request: CaptureRequest) -> Result<String> {
        let opts = self.capture_opts(name, request)?;
        Ok(self.inner.tmux.capture(name, &opts).await?)
    }

    /// Captures the pane of a session or of a terminal, its cursor and its
    /// screen, with one tmux call.
    pub async fn capture_with_state(
        &self,
        name: &str,
        request: CaptureRequest,
    ) -> Result<(String, PaneState)> {
        let opts = self.capture_opts(name, request)?;
        Ok(self.inner.tmux.capture_with_state(name, &opts).await?)
    }

    /// Follows the screen of a live session or of a terminal through tmux
    /// control mode (ARCHITECTURE 8.7). The first screen comes from a
    /// capture.
    pub async fn mirror_pane(&self, name: &str) -> Result<PaneMirror> {
        self.live_pane(name)?;
        let timeout = beadmux_tmux::Tmux::DEFAULT_TIMEOUT;
        let client = self.inner.tmux.control(name).await?;
        PaneMirror::open(client, timeout).await
    }

    /// Sets the pane size of a session or of a terminal. Does nothing when
    /// a client is attached.
    pub async fn resize(&self, name: &str, width: u16, height: u16) -> Result<()> {
        // An attached client sets the size. A dead pane draws nothing new.
        let fixed = match (self.view(name), self.terminal(name)) {
            (Some(view), _) => view.attached || !view.is_live(),
            (None, Some(terminal)) => terminal.attached,
            (None, None) => return Err(CoreError::UnknownSession(name.to_owned())),
        };
        if fixed {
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

    /// Opens a window outside `bdm` in the directory `dir` in the way of
    /// `mode` (ARCHITECTURE 8.14).
    pub async fn open_window(&self, dir: &Path, mode: &WindowMode) -> Result<()> {
        let checked = dir.to_path_buf();
        if !blocking(move || Ok(checked.is_dir())).await? {
            return Err(CoreError::TerminalDirMissing(dir.to_path_buf()));
        }
        match mode {
            WindowMode::OuterTmux(outer) => {
                Ok(outer.new_window(dir, &terminal::dir_name(dir)).await?)
            }
            WindowMode::Command(command) => terminal::run_command(command, dir).await,
        }
    }

    /// Starts a terminal in the directory `dir` with the pane size `size`
    /// (ARCHITECTURE 8.14): a shell session with the first free name of
    /// [`terminal::shell_session_names`]. When `dir` is the worktree of an
    /// agent session of a bead, the terminal belongs to that bead.
    pub async fn start_terminal(&self, dir: &Path, size: (u16, u16)) -> Result<TerminalView> {
        let trees: Vec<(String, PathBuf)> = self
            .current()
            .iter()
            .filter(|view| !view.session.is_project())
            .filter_map(|view| {
                let tree = view.session.worktree.as_ref()?;
                Some((view.session.bead_id.clone(), tree.path.clone()))
            })
            .collect();
        let given = dir.to_path_buf();
        let (dir, bead) = blocking(move || {
            if !given.is_dir() {
                return Err(CoreError::TerminalDirMissing(given));
            }
            let dir = canonical_path(&given);
            let bead = trees
                .into_iter()
                .find(|(_, path)| canonical_path(path) == dir)
                .map(|(bead, _)| bead);
            Ok((dir, bead))
        })
        .await?;
        let mut user_options = vec![
            (OPTION_TERMINAL.to_owned(), self.inner.terminal_key.clone()),
            (OPTION_WORKDIR.to_owned(), path_text(&dir)?),
        ];
        if let Some(bead) = bead {
            user_options.push((OPTION_BEAD.to_owned(), bead));
        }
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, false).await?;
        let taken: HashSet<String> = state
            .panes
            .iter()
            .map(|pane| pane.session_name.clone())
            .collect();
        let names = terminal::shell_session_names(&dir).filter(|name| !taken.contains(name));
        for name in names.take(TERMINAL_TRIES) {
            let spec = NewShell {
                name: name.clone(),
                cwd: dir.clone(),
                width: size.0.max(1),
                height: size.1.max(1),
                user_options: user_options.clone(),
            };
            match self.inner.tmux.new_shell_session(&spec).await {
                Ok(()) => {}
                // A second process took the name since the tick.
                Err(TmuxError::DuplicateSession(_)) => continue,
                Err(err) => return Err(err.into()),
            }
            tracing::info!(terminal = %name, dir = %dir.display(), "terminal started");
            self.tick(&mut state, false).await?;
            return self.terminal(&name).ok_or(CoreError::UnknownSession(name));
        }
        Err(TmuxError::DuplicateSession(terminal::dir_name(&dir)).into())
    }

    /// Kills the terminal `name` and the programs in it.
    pub async fn stop_terminal(&self, name: &str) -> Result<()> {
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, false).await?;
        if self.terminal(name).is_none() {
            return Err(CoreError::UnknownSession(name.to_owned()));
        }
        self.kill_terminal(name).await?;
        tracing::info!(terminal = name, "terminal stopped");
        self.tick(&mut state, false).await
    }

    /// Gives the agent session `name` the custom name `text`, in its
    /// record. The text loses its control characters and the spaces at the
    /// ends. `None`, or a text without characters, removes the custom name:
    /// the session shows its default label again. A live and an exited
    /// session both have a record, so both accept a custom name.
    pub async fn rename_session(&self, name: &str, text: Option<&str>) -> Result<()> {
        let value = text.and_then(custom_name);
        let mut state = self.inner.state.lock().await;
        let target = name.to_owned();
        let found = self
            .inner
            .store
            .update_async(move |records| {
                let record = records.iter_mut().find(|r| r.name == target);
                record.map(|record| record.custom_name = value).is_some()
            })
            .await?;
        if !found {
            return Err(CoreError::UnknownSession(name.to_owned()));
        }
        tracing::info!(session = name, "agent session renamed");
        self.tick(&mut state, false).await
    }

    /// Gives the session `name` the id of its queued run. A crash between the
    /// start of the session and its record loses the id, and the queue knows it.
    pub async fn adopt_run(&self, name: &str, run: String) -> Result<()> {
        let mut state = self.inner.state.lock().await;
        let target = name.to_owned();
        self.inner
            .store
            .update_async(move |records| {
                let record = records.iter_mut().find(|r| r.name == target);
                if let Some(record) = record.filter(|record| record.run.is_none()) {
                    record.run = Some(run);
                }
            })
            .await?;
        self.tick(&mut state, false).await
    }

    /// Records that the operator accepts the changed paths `accepted` of the
    /// session `name` (ARCHITECTURE 8.26). The caller gives the paths that it
    /// showed to the operator, so a path that changed later is not accepted.
    /// `caller` is the agent session that asks: with one, the call fails,
    /// because no agent session can accept a path.
    pub async fn accept_paths(
        &self,
        name: &str,
        accepted: &[String],
        caller: Option<&str>,
    ) -> Result<()> {
        if let Some(caller) = caller {
            return Err(CoreError::AcceptCaller(caller.to_owned()));
        }
        if let Some(path) = accepted
            .iter()
            .find(|path| path.contains(char::REPLACEMENT_CHARACTER))
        {
            return Err(CoreError::AcceptPath(expected::shown(path)));
        }
        let mut state = self.inner.state.lock().await;
        let (target, accepted) = (name.to_owned(), accepted.to_vec());
        self.inner
            .store
            .update_async(move |records| accept_in(records, &target, accepted))
            .await??;
        tracing::info!(session = name, "the operator accepted changed paths");
        self.tick(&mut state, false).await
    }

    /// Moves the finished work of the session `name` one stage, when all
    /// fixed checks pass ([`promoter::run`], ARCHITECTURE 8.27). `bead` has
    /// the facts of its bead from `bd`. It checks the worktrees first.
    ///
    /// `release` has the holds that the operator releases. `caller` is the
    /// agent session that asks: an agent session can run a promotion, but it
    /// cannot release a hold.
    ///
    /// `beads` gives the text of the beads to the evaluator. Without the
    /// evaluator (the setting `promote.evaluator`), nothing reads it.
    pub async fn promote(
        &self,
        name: &str,
        beads: &dyn BeadsClient,
        bead: BeadFacts,
        release: Option<&Release>,
        caller: Option<&str>,
    ) -> std::result::Result<Report, PullRequestError> {
        promoter::check_release(release, caller)?;
        self.refresh().await?;
        self.refresh_worktrees().await;
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        // The other steps of the course come before a promotion.
        if !view.session.bead_id.is_empty() {
            self.check_voyage(&view.session.bead_id, None).await?;
        }
        let work = Work::new(&view, bead, &self.current())?;
        let inner = &self.inner;
        let place = Place {
            project_root: inner.options.project_root.clone(),
            ledger: inner.paths.promotions_file(&inner.options.workspace),
        };
        let evaluator = Evaluator::new(
            &inner.config.promote.evaluator,
            beads,
            &inner.config.agent.sandbox_env,
            std::env::vars_os(),
        );
        promoter::run(&inner.gh, &place, &work, release, evaluator.as_ref()).await
    }

    /// The paths that a session with the record `paths` can change.
    fn permitted<'a>(&'a self, paths: Option<&'a SessionPaths>) -> Option<Permitted<'a>> {
        paths.map(|paths| Permitted {
            expected: &paths.expected,
            always: &self.inner.config.promote.always_permitted,
        })
    }

    /// Gives the terminal `name` the custom name `text`, in the user
    /// option `@bdm_custom_name` of its tmux session. The rules of
    /// [`Runtime::rename_session`] apply. The name ends with the terminal.
    pub async fn rename_terminal(&self, name: &str, text: Option<&str>) -> Result<()> {
        let value = text.and_then(custom_name).unwrap_or_default();
        let mut state = self.inner.state.lock().await;
        self.tick(&mut state, false).await?;
        if self.terminal(name).is_none() {
            return Err(CoreError::UnknownSession(name.to_owned()));
        }
        self.inner
            .tmux
            .set_option(name, OPTION_CUSTOM_NAME, &value)
            .await?;
        tracing::info!(terminal = name, "terminal renamed");
        self.tick(&mut state, false).await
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
    /// first. The review sessions of the pull request of the bead are not
    /// sessions of the bead.
    pub fn bead_sessions(&self, bead_id: &str) -> Vec<SessionView> {
        let mut sessions: Vec<SessionView> = self
            .current()
            .iter()
            .filter(|view| {
                view.session.bead_id == bead_id
                    && !view.session.is_review()
                    && !view.session.is_validation()
            })
            .cloned()
            .collect();
        sessions
            .sort_by_key(|view| std::cmp::Reverse((view.is_live(), view.session.run_started_at())));
        sessions
    }

    /// The agent definitions of this runtime.
    pub fn agents(&self) -> &AgentRegistry {
        &self.inner.agents
    }

    /// The options of the runtime, with canonical paths.
    pub fn options(&self) -> &RuntimeOptions {
        &self.inner.options
    }

    /// The directories of `bdm`, for example for the result file of a
    /// session ([`Paths::session_result_file`]).
    pub fn paths(&self) -> &Paths {
        &self.inner.paths
    }

    /// The request for a pull of the project root (ARCHITECTURE 8.29).
    pub fn root_pull(&self) -> RootPullFiles {
        let options = self.options();
        RootPullFiles::new(self.paths(), &options.workspace, &options.project_root)
    }

    fn capture_opts(&self, name: &str, request: CaptureRequest) -> Result<CaptureOpts> {
        if self.view(name).is_none() && self.terminal(name).is_none() {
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

    /// The terminal `name` from the last tick.
    fn terminal(&self, name: &str) -> Option<TerminalView> {
        self.inner
            .terminals
            .borrow()
            .iter()
            .find(|terminal| terminal.name == name)
            .cloned()
    }

    /// Checks that `name` is a live agent session or a terminal.
    fn live_pane(&self, name: &str) -> Result<()> {
        if self.terminal(name).is_some() {
            return Ok(());
        }
        self.live_view(name).map(drop)
    }

    /// Kills the terminal `name`. A terminal that ended is not an error.
    async fn kill_terminal(&self, name: &str) -> Result<()> {
        match self.inner.tmux.kill_session(name).await {
            Ok(()) => Ok(()),
            Err(err) if err.is_not_found() => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Kills the terminals that started in one of `dirs` or below it. A
    /// terminal that tmux does not kill gives a warning in the log. Returns
    /// the number of terminals that ended. The caller holds the state lock,
    /// so no terminal starts in the meantime.
    async fn stop_terminals_in(&self, dirs: &[&Path]) -> usize {
        let names: Vec<String> = self
            .inner
            .terminals
            .borrow()
            .iter()
            .filter(|terminal| dirs.iter().any(|dir| terminal.dir.starts_with(dir)))
            .map(|terminal| terminal.name.clone())
            .collect();
        let mut stopped = 0;
        for name in names {
            match self.kill_terminal(&name).await {
                Ok(()) => stopped += 1,
                Err(err) => tracing::warn!(terminal = %name, %err, "cannot stop the terminal"),
            }
        }
        stopped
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

    /// Reserve an issue until the voyage has written its ownership. `known`
    /// has the sessions of the voyage itself: they can live.
    pub(crate) async fn reserve_voyage(
        &self,
        bead: Option<&str>,
        known: &[String],
    ) -> Result<locks::FileLock> {
        let mut state = self.inner.state.lock().await;
        let dir = self.starts_dir();
        let selection = blocking(move || locks::lock_selection(&dir)).await?;
        if let Some(bead) = bead {
            self.tick(&mut state, false).await?;
            let mut live = self.bead_sessions(bead);
            live.retain(SessionView::is_live);
            if live.is_empty() || live.iter().any(|v| !known.contains(&v.session.name)) {
                self.refuse_live_bead(bead, None).await?;
            }
        }
        Ok(selection)
    }

    /// The bead reservations of the guest drivers. A driver itself is not
    /// an agent and does not use a slot.
    pub async fn voyage_owners(&self) -> Result<std::collections::BTreeMap<String, String>> {
        let store =
            crate::course::CourseStore::for_workspace(self.paths(), &self.options().workspace);
        store
            .run(crate::course::CourseStore::owners)
            .await
            .map_err(|error| CoreError::Voyage(error.to_string()))
    }

    /// Check before a claim and again under the selection lock. `own` is the
    /// voyage that asks: it must be the owner.
    pub async fn check_voyage(&self, bead: &str, own: Option<&str>) -> Result<()> {
        let owners = self.voyage_owners().await?;
        let owner = owners.get(bead).map(String::as_str);
        match (owner, own) {
            (owner, own) if owner == own => Ok(()),
            (Some(owner), _) => Err(CoreError::Voyage(format!("{bead} is in use by {owner}"))),
            (None, _) => Err(CoreError::Voyage(format!("the voyage does not own {bead}"))),
        }
    }

    /// Run a short-lived guest driver on this runtime's tmux server.
    pub async fn start_driver(&self, spec: &NewSession) -> Result<()> {
        Ok(self.inner.tmux.new_driver(spec).await?)
    }

    /// Refuses a start when the bead has a live session, or when a start of
    /// any process holds a name for the bead. `own` is the name of the
    /// caller.
    async fn refuse_live_bead(&self, bead_id: &str, own: Option<&str>) -> Result<()> {
        let live = self
            .current()
            .iter()
            .find(|view| {
                view.is_live()
                    && view.session.bead_id == bead_id
                    && !view.session.is_review()
                    && !view.session.is_validation()
            })
            .map(|view| view.session.name.clone());
        let name = match live {
            Some(name) => Some(name),
            None => {
                let dir = self.starts_dir();
                let held = blocking(move || locks::held(&dir)).await?;
                held.into_iter()
                    .find(|(name, bead)| bead == bead_id && Some(name.as_str()) != own)
                    .map(|(name, _)| name)
            }
        };
        match name {
            Some(name) => Err(CoreError::SessionLive {
                name,
                bead_id: bead_id.to_owned(),
            }),
            None => Ok(()),
        }
    }

    /// Takes the name for a new session of the bead: `base`, then
    /// `<base>-2`, `<base>-3`, the first name that is free and that no other
    /// start holds.
    async fn reserve_name(
        &self,
        state: &State,
        base: &str,
        bead_id: &str,
    ) -> Result<locks::NameLock> {
        let names = std::iter::once(base.to_owned()).chain((2u32..).map(|n| format!("{base}-{n}")));
        for name in names {
            if !self.name_is_free(state, &name, bead_id) {
                continue;
            }
            let (dir, bead) = (self.starts_dir(), bead_id.to_owned());
            let reserve = move || locks::try_reserve(&dir, &name, locks::Purpose::Run(bead));
            if let Some(lock) = blocking(reserve).await? {
                return Ok(lock);
            }
        }
        Err(TmuxError::DuplicateSession(base.to_owned()).into())
    }

    /// Takes the name lock of the session `name` for `purpose`. Another
    /// operation on the session gives [`CoreError::SessionBusy`].
    async fn hold_name(&self, name: &str, purpose: locks::Purpose) -> Result<locks::NameLock> {
        let (dir, held) = (self.starts_dir(), name.to_owned());
        let lock = blocking(move || locks::try_reserve(&dir, &held, purpose)).await?;
        lock.ok_or_else(|| CoreError::SessionBusy(name.to_owned()))
    }

    /// The view of the session `name` from the last tick, when the session
    /// exited.
    fn exited_view(&self, name: &str) -> Result<SessionView> {
        let view = self
            .view(name)
            .ok_or_else(|| CoreError::UnknownSession(name.to_owned()))?;
        if view.is_live() {
            return Err(CoreError::SessionLive {
                name: name.to_owned(),
                bead_id: view.session.bead_id,
            });
        }
        Ok(view)
    }

    /// Removes the record and the files of the exited session `name`. The
    /// caller holds the name lock of the session.
    async fn forget_exited(&self, state: &mut State, name: &str) -> Result<()> {
        self.tick(state, false).await?;
        self.exited_view(name)?;
        // A dead pane that stays in tmux would come back as an adopted session.
        self.kill_own_session(state, name).await?;
        let forgotten = name.to_owned();
        self.inner
            .store
            .update_async(move |records| records.retain(|r| r.name != forgotten))
            .await?;
        let (paths, forgotten) = (self.inner.paths.clone(), name.to_owned());
        blocking(move || {
            delete_hook_record(&paths, &forgotten)?;
            let dir = paths.session_dir(&forgotten);
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(io_err("delete", dir)(err)),
            }
        })
        .await?;
        state.trackers.remove(name);
        tracing::info!(session = name, "agent session forgotten");
        self.tick(state, false).await
    }

    /// Removes the worktree `tree`, then on request its branch. The git
    /// mutex and the worktree lock order this git work with the starts, so
    /// a start cannot check out the branch of a merged pull request between
    /// the check and the deletion. `mount_points` are the mount points of the
    /// session, and `base` is the base in its record.
    async fn remove_tree(
        &self,
        tree: &Worktree,
        mount_points: &[PathBuf],
        base: Option<&str>,
        delete_branch: bool,
    ) -> Result<BranchOutcome> {
        let inner = &self.inner;
        let _git = inner.git.lock().await;
        let path = inner.worktree_lock.clone();
        let _lock = blocking(move || locks::lock(&path)).await?;
        let root = &inner.options.project_root;
        worktree::remove(root, &tree.path, mount_points).await?;
        // The detached worktree of a review has no branch.
        if !delete_branch || tree.branch.is_empty() {
            return Ok(BranchOutcome::Kept);
        }
        let refusal = match worktree::delete_branch(root, &tree.branch, tree.chosen).await {
            Ok(()) => return Ok(BranchOutcome::Deleted),
            Err(err) => err,
        };
        // git refuses the branch of a squash merge as not merged. Other
        // refusals, for example of a branch in a rebase, keep the branch.
        if worktree::is_not_merged(&refusal) {
            let config = &inner.config;
            let merged = inner
                .merged
                .delete_branch(
                    &inner.gh,
                    root,
                    base.or(config.agent.base_branch.as_deref()),
                    config.ui.pull_requests,
                    &tree.branch,
                    tree.chosen,
                )
                .await;
            match merged {
                Ok(true) => return Ok(BranchOutcome::Deleted),
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(branch = %tree.branch, %err, "merged pull requests not checked");
                }
            }
        }
        tracing::warn!(branch = %tree.branch, err = %refusal, "branch not deleted");
        Ok(BranchOutcome::NotDeleted(refusal.to_string()))
    }

    /// Removes the worktree that a failed review start made, with the locks
    /// of [`Runtime::remove_tree`].
    async fn discard_tree(&self, path: &Path) {
        let inner = &self.inner;
        let _git = inner.git.lock().await;
        let lock = inner.worktree_lock.clone();
        let _lock = match blocking(move || locks::lock(&lock)).await {
            Ok(lock) => lock,
            Err(err) => {
                let path = path.display();
                tracing::warn!(%path, %err, "worktree of a failed start not removed");
                return;
            }
        };
        worktree::discard(&inner.options.project_root, path).await;
    }

    /// Makes the detached worktree of a review session with the git lock
    /// and the worktree lock, like [`Runtime::prepare_worktree`].
    async fn prepare_review(&self, name: &str, review: &ReviewBrief) -> Result<worktree::Prepared> {
        let inner = &self.inner;
        let _git = inner.git.lock().await;
        let path = inner.worktree_lock.clone();
        let _lock = blocking(move || locks::lock(&path)).await?;
        worktree::prepare_review(
            &inner.options.project_root,
            &inner.config.agent.worktree_dir,
            name,
            review.number,
            &review.head_oid,
        )
        .await
    }

    /// Makes the detached worktree of a branch review session with the git
    /// lock and the worktree lock, like [`Runtime::prepare_worktree`].
    async fn prepare_branch_review(
        &self,
        name: &str,
        review: &BranchReview,
    ) -> Result<worktree::Prepared> {
        let inner = &self.inner;
        let _git = inner.git.lock().await;
        let path = inner.worktree_lock.clone();
        let _lock = blocking(move || locks::lock(&path)).await?;
        worktree::prepare_branch_review(
            &inner.options.project_root,
            &inner.config.agent.worktree_dir,
            name,
            review,
        )
        .await
    }

    /// Makes the detached worktree of a reader session, with the locks of
    /// [`Runtime::prepare_branch_review`].
    async fn prepare_reading(
        &self,
        name: &str,
        brief: &ReadingBrief,
    ) -> Result<worktree::Prepared> {
        let inner = &self.inner;
        let _git = inner.git.lock().await;
        let path = inner.worktree_lock.clone();
        let _lock = blocking(move || locks::lock(&path)).await?;
        worktree::prepare_reading(
            &inner.options.project_root,
            &inner.config.agent.worktree_dir,
            name,
            &brief.head_oid,
            &inner.options.workspace,
        )
        .await
    }

    /// Makes the worktree of a new session. The worktree lock of the project
    /// stays only during the git work, not while the agent starts. A new
    /// branch starts at the base branch of `promotion`, and `promotion` gets
    /// the git revision of that branch. With `earlier`, the function uses that
    /// worktree and makes none ([`worktree::reuse`]).
    async fn prepare_worktree(
        &self,
        name: &str,
        bead_id: &str,
        branch: Option<&str>,
        earlier: Option<&EarlierWork>,
        promotion: Option<&mut SessionPromotion>,
    ) -> Result<worktree::Prepared> {
        let inner = &self.inner;
        let _git = inner.git.lock().await;
        let path = inner.worktree_lock.clone();
        let _lock = blocking(move || locks::lock(&path)).await?;
        let start = match promotion {
            Some(promotion) => {
                let root = &inner.options.project_root;
                let base = worktree::base_head(root, &promotion.base).await?;
                promotion.base = base.revision;
                Some(base.commit)
            }
            None => None,
        };
        if let Some(earlier) = earlier {
            let root = &inner.options.project_root;
            return worktree::reuse(root, &earlier.worktree, &earlier.head).await;
        }
        worktree::prepare(
            &inner.options.project_root,
            &inner.config.agent.worktree_dir,
            name,
            bead_id,
            branch,
            start.as_deref(),
        )
        .await
    }

    /// The start commit for the record of a new session: the head of its
    /// branch, else the start of the record `old` ([`same_worktree`]).
    async fn start_commit(
        &self,
        prepared: &worktree::Prepared,
        bead_id: &str,
        old: Option<&AgentSession>,
    ) -> Result<Option<String>> {
        if let Some(old) = old.filter(|old| same_worktree(old, prepared, bead_id)) {
            return Ok(old.start_commit.clone());
        }
        let root = &self.inner.options.project_root;
        worktree::local_head(root, &prepared.worktree.branch).await
    }

    /// True when the session starts in a sandbox: a bead session or a review
    /// session with the setting `agent.sandbox`.
    fn sandboxed(&self, session: &AgentSession) -> bool {
        !session.is_project() && self.inner.config.agent.sandbox
    }

    /// The sandbox rules of the session `name` in `workdir`.
    /// A worktree session gets the directories of the branch refs and the
    /// reflogs that the sandbox opens ([`make_branch_dirs`]). A helper
    /// session (a session with an owner) can also write its result
    /// directory ([`Paths::session_result_dir`]). Each session can also
    /// read `bdm`, the slot files for `bdm heavy` ([`crate::heavy`]) and the
    /// last usage limits for `bdm capacity` ([`crate::capacity`]).
    async fn sandbox_rules(
        &self,
        def: &crate::AgentDef,
        name: &str,
        workdir: &Path,
        tree: Option<&Worktree>,
        git: Option<&worktree::GitDirs>,
        access: Access,
    ) -> Result<SandboxRules> {
        let inner = &self.inner;
        let branch = tree
            .filter(|tree| tree.chosen)
            .map(|tree| tree.branch.as_str());
        let result_dir = access
            .has_result()
            .then(|| inner.paths.session_result_dir(name));
        if let (Some(_), Some(git)) = (tree, git) {
            let (common, branch) = (git.common.clone(), branch.map(str::to_owned));
            blocking(move || make_branch_dirs(&common, branch.as_deref())).await?;
        }
        let agent_domains = def
            .sandbox
            .as_ref()
            .map(|sandbox| sandbox.domains.as_slice())
            .unwrap_or_default();
        let mut rules = SandboxRules::for_session(&SandboxInput {
            home: inner.home.as_deref(),
            project_root: &inner.options.project_root,
            workdir,
            workspace: &inner.options.workspace,
            dolt_root: &inner.paths.session_dolt_dir(name),
            result_dir: result_dir.as_deref(),
            pool_dir: &inner.paths.pool_dir(),
            capacity_dir: &inner.paths.capacity_dir(),
            worktree: tree.map(|tree| tree.path.as_path()),
            branch,
            git,
            section: &inner.config.agent,
            agent_domains,
            bd_server: BdServer::of_workspace(&inner.options.workspace).as_ref(),
        })?;
        if let (Access::Reading, Some(dir)) = (access, &result_dir) {
            let common = git.map(|git| git.common.as_path());
            rules.restrict_to_reading(&inner.options.workspace, common, dir)?;
        }
        if access == Access::Checks {
            let mut roots = vec![inner.options.project_root.as_path()];
            roots.extend(git.map(|git| git.toplevel.as_path()));
            let common = git.map(|git| git.common.as_path());
            rules.restrict_to_checks(&inner.options.workspace, &roots, common)?;
        }
        let command = inner.config.agent_config(&def.id).command;
        let command = command.unwrap_or_else(|| def.command.clone());
        let bd_path = inner.config.beads.bd_path.clone();
        let (sandbox, home) = (def.sandbox.clone(), inner.home.clone());
        let host_bdm = inner.options.bdm_exe.clone();
        let wrapper_bdm = inner.config.agent.wrapper_bdm.clone();
        let (paths, heavy) = (inner.paths.clone(), inner.config.heavy.clone());
        blocking(move || {
            // bubblewrap cannot bind a path that does not exist.
            crate::heavy::prepare(&paths, &heavy)?;
            // The rules of Codex on Linux deny only the entries that exist now.
            // Thus the directory that must stay closed is also made here.
            for dir in [paths.capacity_dir(), paths.capacity_work_dir()] {
                create_private_dir(&dir)?;
            }
            let search = std::env::var_os("PATH");
            if let Some(home) = home.as_deref() {
                let mut paths = program_read_paths(&path_text(&host_bdm)?, None, home);
                paths.extend(wrapper_bdm);
                rules.allow_program(&paths)?;
            }
            rules.add_host_rules(
                sandbox.as_ref(),
                &bd_path,
                &command,
                search.as_deref(),
                home.as_deref(),
                std::env::consts::OS,
            )?;
            // Only the Linux sandbox of Codex needs these entries.
            if cfg!(target_os = "linux")
                && sandbox
                    .as_ref()
                    .is_some_and(|sandbox| sandbox.uses(WRITE_FILE_ENTRIES_PLACEHOLDER))
            {
                rules.add_write_file_entries();
            }
            Ok(rules)
        })
        .await
    }

    /// The directory of the name lock files of the workspace.
    fn starts_dir(&self) -> PathBuf {
        self.inner.starts_dir.clone()
    }

    /// Writes the hook settings of a launch plan and deletes the old hook
    /// record of the session, on a blocking thread. A sandboxed session also
    /// gets its Dolt root: bubblewrap cannot bind a path that does not exist.
    /// The result directory follows [`prepare_result_dir`], and `input` goes
    /// into it. A Claude Code session also gets the
    /// recorder of the usage limits ([`status_line`]).
    async fn write_launch_files(
        &self,
        mut plan: LaunchPlan,
        def: &AgentDef,
        name: &str,
        mode: LaunchMode,
        helper: bool,
        input: LaunchInput,
    ) -> Result<LaunchPlan> {
        let inner = self.inner.clone();
        let (paths, name) = (inner.paths.clone(), name.to_owned());
        // Another definition can use another account.
        let records_limits = def.id == Provider::Claude.id()
            && def
                .capacity
                .as_ref()
                .is_some_and(|capacity| capacity.source == Source::ClaudeStatusLine);
        blocking(move || {
            if records_limits {
                let host = status_line::Host {
                    bdm_exe: &inner.options.bdm_exe,
                    project_root: &inner.options.project_root,
                    home: inner.home.as_deref(),
                    claude_dir: std::env::var_os(CLAUDE_DIR_ENV),
                };
                if !status_line::add_recorder(&mut plan, &host) {
                    tracing::debug!(session = %name, "no recorder of the usage limits");
                }
            }
            plan.write_files()?;
            if plan.exec.is_some() {
                let dir = paths.session_dolt_dir(&name);
                std::fs::create_dir_all(&dir).map_err(io_err("create", dir.clone()))?;
            }
            let result_dir = paths.session_result_dir(&name);
            prepare_result_dir(&result_dir, mode, helper)?;
            match input {
                LaunchInput::None => {}
                LaunchInput::Checks(request) => request.write(&result_dir)?,
                LaunchInput::Change(diff) => {
                    let path = result_dir.join(CHANGE_FILE_NAME);
                    std::fs::write(&path, diff).map_err(io_err("write", path))?;
                }
            }
            delete_hook_record(&paths, &name)?;
            Ok(plan)
        })
        .await
    }

    /// A name is free when no tmux session of another workspace and no live
    /// tmux session has it, and no record of a different bead has it. The
    /// name lock files are not part of this test.
    ///
    /// Two more rules protect helper sessions (ARCHITECTURE 8.20). A project
    /// session (an empty `bead_id`) does not take the name of a helper
    /// session, because the start would remove its result file. No session
    /// takes a name that a record has as its owner, also after the removal of
    /// the owner, because it would become the owner.
    fn name_is_free(&self, state: &State, name: &str, bead_id: &str) -> bool {
        let tmux_taken = state.panes.iter().any(|pane| {
            pane.session_name == name
                && (pane.project.as_deref() != Some(&self.inner.project_key) || !pane.pane_dead)
        });
        let record_taken = self.current().iter().any(|view| {
            let session = &view.session;
            let same_name = session.name == name
                && (session.bead_id != bead_id
                    || view.is_live()
                    || (bead_id.is_empty() && session.is_helper()));
            same_name || session.owner.as_deref() == Some(name)
        });
        !tmux_taken && !record_taken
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
            return Err(TmuxError::DuplicateSession(name.to_owned()).into());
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
        if let Some(id) = &record.agent_session_id {
            user_options.push((OPTION_AGENT_SESSION.to_owned(), id.clone()));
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
            argv: plan.pane_argv,
            user_options,
        };
        self.inner.tmux.new_session(&spec).await?;
        Ok(())
    }

    /// Tells whether tmux can have the session `name` of a start after the
    /// result `made` of [`Runtime::new_session`]. A tmux call that fails, for
    /// example at its time limit, can make the session before.
    async fn can_have_session(&self, name: &str, made: &Result<()>) -> bool {
        match made {
            Ok(()) => true,
            // The session of this name is not of this start.
            Err(CoreError::Tmux(TmuxError::DuplicateSession(_))) => false,
            Err(_) => !matches!(self.inner.tmux.has_session(name).await, Ok(false)),
        }
    }
}

/// What a start holds until its session runs.
#[derive(Default)]
struct Held {
    /// The session name.
    name: Option<locks::NameLock>,
    /// The worktree that a review start made.
    review_tree: Option<PathBuf>,
}

/// What `bdm` puts into the result directory of a new session.
enum LaunchInput {
    None,
    /// The list for `bdm run-checks`.
    Checks(CheckRequest),
    /// The diff for the reviewer of a course.
    Change(String),
}

/// What the sandbox of a session opens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    /// The paths for the work on a bead.
    Work,
    /// Also the result directory.
    Result,
    /// Only the result directory and the worktree.
    Reading,
    /// The checks of a voyage.
    Checks,
}

impl Access {
    fn has_result(self) -> bool {
        self != Self::Work
    }
}

/// The error of a reader session for an error of [`check_validation`] or of
/// [`validation_sandbox`].
fn reading_sandbox(error: CoreError) -> CoreError {
    match error {
        CoreError::ValidationSandbox { agent, reason } => {
            CoreError::ReadingSandbox { agent, reason }
        }
        other => other,
    }
}

/// The sandbox of the plan of a validation session. A plan without one stops
/// the start ([`LaunchPlan::enforced_sandbox`]).
fn validation_sandbox(agent: &str, plan: &LaunchPlan) -> Result<String> {
    let sandbox = plan.enforced_sandbox();
    sandbox
        .map(str::to_owned)
        .map_err(|reason| CoreError::ValidationSandbox {
            agent: agent.to_owned(),
            reason,
        })
}

/// The paths that [`Runtime::open_with_tmux`] reads from the file system.
struct OpenFiles {
    workspace: PathBuf,
    project_root: PathBuf,
    store: SessionStore,
    starts_dir: PathBuf,
    worktree_lock: PathBuf,
}

/// Removes the name lock file and releases the name. A file that stays
/// holds no name, so an error is only a warning.
async fn release_name(lock: locks::NameLock) {
    let name = lock.name().to_owned();
    if let Err(err) = blocking(move || lock.release()).await {
        tracing::warn!(session = %name, %err, "cannot remove the name lock file");
    }
}

/// How long the status must still stay `Idle` before a send at `now`. A last
/// send in the future comes from a clock change and does not count.
fn settle_rest(last_send: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
    last_send
        .and_then(|at| (now - at).to_std().ok())
        .map_or(Duration::ZERO, |age| IDLE_SETTLE.saturating_sub(age))
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::NonUtf8Path(path.to_path_buf()))
}

/// The state in the record of a run with the lock `lock`.
fn lock_state(lock: Option<&RootLock>) -> LockState {
    match lock {
        Some(_) => LockState::Locked,
        None => LockState::Unlocked,
    }
}

/// The agent session that runs this process, from the ancestors of the process
/// and from `panes`, the panes of all workspaces: an agent can name a different
/// project with `-C`. It does not read `BDM_SESSION`, which an agent can remove
/// or change. `None`: no ancestor is the program in the pane of an agent
/// session. A terminal of `bdm` is not an agent session. A search that fails is
/// an error.
pub async fn session_of_this_process(panes: &[PaneInfo]) -> Result<Option<String>> {
    // Only the session of an agent has the project option.
    let agents: Vec<(u32, &str)> = panes
        .iter()
        .filter(|pane| pane.project.is_some() && !pane.pane_dead)
        .filter_map(|pane| Some((pane.pane_pid?, pane.session_name.as_str())))
        .collect();
    let found = ancestor_in(agents.iter().map(|(pid, _)| *pid).collect()).await?;
    let session = agents.iter().find(|(pid, _)| Some(*pid) == found);
    Ok(session.map(|(_, name)| (*name).to_owned()))
}

/// The owner of a session that the agent session `caller` starts
/// ([`Runtime::check_caller`]).
fn owner_of_caller(caller: &AgentSession) -> Result<Option<String>> {
    if let Some(owner) = &caller.owner {
        return Err(CoreError::HelperCaller {
            caller: caller.name.clone(),
            owner: owner.clone(),
        });
    }
    Ok(caller.is_project().then(|| caller.name.clone()))
}

/// Prepares the result directory `dir` of a session before its agent starts
/// (ARCHITECTURE 8.20). A start removes the old directory, so the result
/// file of an older session with the same name does not stay. A resume
/// keeps the result file. An entry that is not a directory goes away: the
/// sandbox of the agent would follow a symbolic link there. A helper session
/// (`helper`) then gets the directory, because bubblewrap cannot bind a path
/// that does not exist.
fn prepare_result_dir(dir: &Path, mode: LaunchMode, helper: bool) -> Result<()> {
    let is_dir = match std::fs::symlink_metadata(dir) {
        Ok(meta) => Some(meta.is_dir()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(io_err("read", dir.to_path_buf())(err)),
    };
    let removed = match is_dir {
        Some(true) if mode == LaunchMode::Start => std::fs::remove_dir_all(dir),
        Some(false) => std::fs::remove_file(dir),
        _ => Ok(()),
    };
    removed.map_err(io_err("delete", dir.to_path_buf()))?;
    if helper {
        std::fs::create_dir_all(dir).map_err(io_err("create", dir.to_path_buf()))?;
    }
    Ok(())
}

/// The wrapper of a start: the setting `agent.wrapper`. A project session
/// and a start with `--no-wrapper` have no wrapper. A review session also
/// without a bead gets the wrapper (ARCHITECTURE 8.17, 8.18).
fn start_wrapper(
    bead_id: &str,
    review: Option<ReviewTarget<'_>>,
    no_wrapper: bool,
    current: &[String],
) -> Vec<String> {
    if (bead_id.is_empty() && review.is_none()) || no_wrapper {
        Vec::new()
    } else {
        current.to_vec()
    }
}

/// The wrapper of a resume: the wrapper of the start in the record. A
/// project session has no wrapper. A record without this information gets
/// the current setting `agent.wrapper`, never "no wrapper".
fn resume_wrapper(record: &AgentSession, current: &[String]) -> Vec<String> {
    if record.is_project() {
        return Vec::new();
    }
    match &record.wrapper {
        Some(wrapper) => wrapper.clone(),
        None => current.to_vec(),
    }
}

/// True when a new session goes on in the worktree of the record `old`, which
/// it replaces: the work after the start of `old` is also work of the bead.
fn same_worktree(old: &AgentSession, prepared: &worktree::Prepared, bead_id: &str) -> bool {
    let tree = old.worktree.as_ref();
    prepared.reused
        && old.bead_id == bead_id
        && tree.is_some_and(|tree| tree.branch == prepared.worktree.branch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn record(bead_id: &str, wrapper: Option<Vec<String>>) -> AgentSession {
        AgentSession {
            name: "bdm-x_1".to_owned(),
            bead_id: bead_id.to_owned(),
            agent: "claude".to_owned(),
            workdir: PathBuf::from("/repo"),
            agent_session_id: None,
            created_at: Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap(),
            resumed_at: None,
            start_prompt: false,
            ended_at: None,
            exit_code: None,
            review: None,
            branch_review: None,
            validation: None,
            reading: None,
            worktree: None,
            wrapper,
            sandbox: None,
            model: None,
            effort: None,
            custom_name: None,
            owner: None,
            promotion: None,
            paths: None,
            start_commit: None,
            root_start: None,
            root_lock: None,
            run: None,
        }
    }

    #[test]
    fn only_a_start_in_the_same_worktree_keeps_the_old_start_commit() {
        let tree = |branch: &str| Worktree {
            path: PathBuf::from("/repo/.bdm/worktrees/bdm-x_1"),
            branch: branch.to_owned(),
            chosen: false,
        };
        let prepared = |reused| worktree::Prepared {
            worktree: tree("bead/x.1"),
            workdir: PathBuf::from("/repo"),
            reused,
        };
        let mut old = record("x.1", None);
        assert!(!same_worktree(&old, &prepared(true), "x.1"));
        old.worktree = Some(tree("bead/x.1"));
        assert!(same_worktree(&old, &prepared(true), "x.1"));
        assert!(!same_worktree(&old, &prepared(true), "x.2"));
        // A new worktree can have a branch that somebody made again.
        assert!(!same_worktree(&old, &prepared(false), "x.1"));
        old.worktree = Some(tree("bead/other"));
        assert!(!same_worktree(&old, &prepared(true), "x.1"));
    }

    fn promotion(to: &str) -> SessionPromotion {
        SessionPromotion {
            base: "develop".to_owned(),
            to: to.to_owned(),
            route: vec![crate::promote::RouteStep {
                branch: "develop".to_owned(),
                via: crate::promote::Via::Merge,
            }],
        }
    }

    #[test]
    fn only_a_confirmation_of_the_operator_records_a_stage() {
        let options = |confirmed: bool, caller: Option<&str>| StartOptions {
            promotion: Some(promotion("development")),
            stage_confirmed: confirmed,
            caller: caller.map(str::to_owned),
            ..StartOptions::default()
        };
        let confirmed = options(true, None).recorded_promotion();
        assert_eq!(confirmed, (Some(promotion("development")), None));
        // Without a confirmation, and for a start that an agent session asks
        // for, only the base stays.
        for held in [
            options(false, None),
            options(true, Some("bdm-root-x")),
            options(false, Some("bdm-root-x")),
        ] {
            let (found, warning) = held.recorded_promotion();
            assert_eq!(found, Some(promotion("development").without_stage()));
            let expected = StartWarning::StageNotConfirmed("development".to_owned());
            assert_eq!(warning, Some(expected));
        }
        let none = StartOptions {
            promotion: Some(promotion("none").without_stage()),
            ..StartOptions::default()
        };
        assert_eq!(none.recorded_promotion().1, None);
        assert_eq!(StartOptions::default().recorded_promotion(), (None, None));
    }

    #[test]
    fn the_path_state_needs_a_comparison_and_an_acceptance() {
        let mut session = record("x.1", None);
        session.name = "bdm-x_1".to_owned();
        let state = |session: &AgentSession, checked: Option<WorktreeState>| {
            SessionView {
                last_activity: session.created_at,
                session: session.clone(),
                status: AgentStatus::Unknown,
                attached: false,
                worktree_state: checked,
                root_changes: None,
                pane_title: None,
            }
            .path_state()
        };
        let outside = |paths: Option<&[&str]>| {
            let paths = paths.map(|paths| paths.iter().map(|p| (*p).to_owned()).collect());
            Some(WorktreeState::Known(crate::WorktreeCounts {
                outside: paths.map(Arc::new),
                ..crate::WorktreeCounts::default()
            }))
        };
        let accept = |session: &mut AgentSession, path: &str| {
            let records = std::slice::from_mut(session);
            accept_in(records, "bdm-x_1", vec![path.to_owned()])
        };
        assert_eq!(state(&session, outside(None)), PathState::NotSet);
        let err = accept(&mut session, "a").unwrap_err();
        assert!(matches!(err, CoreError::NoExpectedPaths(_)), "{err}");

        session.paths = Some(SessionPaths::new(vec!["src".to_owned()]));
        for unknown in [None, Some(WorktreeState::Unknown), outside(None)] {
            assert_eq!(state(&session, unknown), PathState::Unknown);
        }
        assert_eq!(state(&session, outside(Some(&[]))), PathState::Inside);
        let both = || outside(Some(&["a", "b"]));
        accept(&mut session, "a").unwrap();
        let open = PathState::Outside(vec!["b".to_owned()]);
        assert_eq!(state(&session, both()), open);
        // The record keeps the acceptance and the difference to "not set".
        let text = serde_json::to_string(&session).unwrap();
        let mut session: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(state(&session, both()), open);
        accept(&mut session, "b").unwrap();
        assert_eq!(state(&session, both()), PathState::Inside);
        let err = accept_in(&mut [session], "other", Vec::new()).unwrap_err();
        assert!(matches!(err, CoreError::UnknownSession(_)), "{err}");
    }

    #[test]
    fn the_newest_session_with_the_branch_gives_the_base() {
        let view = |branch: &str, hour: u32, base: Option<&str>| {
            let mut session = record("x.1", None);
            session.created_at = Utc.with_ymd_and_hms(2026, 12, 4, hour, 0, 0).unwrap();
            session.worktree = Some(Worktree {
                path: PathBuf::from("/repo/tree"),
                branch: branch.to_owned(),
                chosen: false,
            });
            session.promotion = base.map(|base| SessionPromotion {
                base: base.to_owned(),
                ..promotion("none").without_stage()
            });
            SessionView {
                last_activity: session.created_at,
                session,
                status: AgentStatus::Unknown,
                attached: false,
                worktree_state: None,
                root_changes: None,
                pane_title: None,
            }
        };
        let sessions = [
            view("bead/x.1", 12, Some("feature/b")),
            view("bead/x.1", 10, Some("feature/a")),
            view("bead/x.2", 13, None),
        ];
        assert_eq!(recorded_base(&sessions, "bead/x.1"), Some("feature/b"));
        assert_eq!(recorded_base(&sessions, "bead/x.2"), None);
        assert_eq!(recorded_base(&sessions, "main"), None);
    }

    #[test]
    fn the_branch_dirs_are_made_and_a_link_on_the_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let common = dir.path().join(".git");
        std::fs::create_dir(&common).unwrap();
        make_branch_dirs(&common, Some("team/bug/abc-123")).unwrap();
        for path in [
            "refs/heads/bead",
            "logs/refs/heads/bead",
            "refs/heads/team/bug",
            "logs/refs/heads/team/bug",
        ] {
            assert!(common.join(path).is_dir(), "{path}");
        }
        // A second call finds the directories.
        make_branch_dirs(&common, Some("team/bug/abc-123")).unwrap();

        // An agent can write `refs/heads/bead` and put a link there.
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = common.join("refs/heads/bead/evil");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let err = make_branch_dirs(&common, Some("bead/evil/x")).unwrap_err();
        assert!(
            matches!(&err, CoreError::RefDirLink(path) if *path == link),
            "{err:?}"
        );
        // A link above the branch directory is refused too.
        std::fs::remove_dir_all(common.join("logs")).unwrap();
        std::os::unix::fs::symlink(&outside, common.join("logs")).unwrap();
        let err = make_branch_dirs(&common, None).unwrap_err();
        assert!(matches!(err, CoreError::RefDirLink(_)), "{err:?}");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn a_chosen_branch_replaces_the_default_branch_and_session_name() {
        let on = |branch: Option<&str>| {
            StartOptions {
                branch: branch.map(str::to_owned),
                ..StartOptions::default()
            }
            .chosen_branch("x.1")
        };
        assert_eq!(on(None).unwrap(), None);
        assert_eq!(on(Some("  ")).unwrap(), None);
        // The default branch is not a chosen branch.
        assert_eq!(on(Some("bead/x.1")).unwrap(), None);
        assert_eq!(
            on(Some("bead/x.1-2")).unwrap().as_deref(),
            Some("bead/x.1-2")
        );
        assert_eq!(
            on(Some(" bug/abc-123 ")).unwrap().as_deref(),
            Some("bug/abc-123")
        );
        for bad in [
            "main",
            "bug/",
            "bug/../main",
            "bug/a.lock",
            "bug/a b",
            "a/b/c",
        ] {
            assert!(
                matches!(on(Some(bad)), Err(CoreError::InvalidBranch { .. })),
                "{bad}"
            );
        }
        assert_eq!(session_name_for_branch("bug/abc-123"), "bdm-bug-abc-123");
        assert_eq!(session_name_for_branch("team/v1.2/x"), "bdm-team-v1_2-x");
    }

    #[test]
    fn only_a_project_session_without_an_owner_gives_its_name_as_the_owner() {
        let mut project = record("", None);
        project.name = "bdm-root-repo".to_owned();
        assert_eq!(
            owner_of_caller(&project).unwrap().as_deref(),
            Some("bdm-root-repo")
        );
        // A bead session and a review session give no owner.
        assert_eq!(owner_of_caller(&record("x.1", None)).unwrap(), None);
        let mut review = record("", None);
        review.review = Some(Review {
            number: 7,
            url: "https://example.com/pull/7".to_owned(),
            head_oid: "abc123".to_owned(),
        });
        assert_eq!(owner_of_caller(&review).unwrap(), None);
        let mut branch_review = record("", None);
        branch_review.branch_review = Some(BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        });
        assert_eq!(owner_of_caller(&branch_review).unwrap(), None);
        // Each session with an owner is a helper session and cannot start
        // sessions.
        for mut helper in [project, record("x.1", None), review, branch_review] {
            helper.name = "bdm-helper".to_owned();
            helper.owner = Some("bdm-root-repo".to_owned());
            let err = owner_of_caller(&helper).unwrap_err();
            assert!(
                matches!(&err, CoreError::HelperCaller { caller, owner }
                    if caller == "bdm-helper" && owner == "bdm-root-repo"),
                "{err:?}"
            );
            assert_eq!(
                err.to_string(),
                "the agent session bdm-helper is a helper session of bdm-root-repo. \
                 A helper session cannot run these bdm commands: start, review, send, stop, resume, \
                 remove, pull-root, set (with a change)"
            );
        }
    }

    #[test]
    fn a_send_waits_until_the_last_send_settled() {
        let now = Utc::now();
        let rest = |age: i64| settle_rest(Some(now - chrono::TimeDelta::seconds(age)), now);
        assert_eq!(settle_rest(None, now), Duration::ZERO);
        assert_eq!(rest(0), IDLE_SETTLE);
        assert_eq!(rest(2), IDLE_SETTLE - Duration::from_secs(2));
        assert_eq!(rest(5), Duration::ZERO);
        assert_eq!(rest(60), Duration::ZERO);
        assert_eq!(rest(-60), Duration::ZERO);
    }

    #[test]
    fn a_review_never_shares_the_name_key_of_a_bead() {
        let mut session = record("x-1", None);
        assert_eq!(name_key(&session), "x-1");
        session.review = Some(Review {
            number: 7,
            url: "https://example.com/pull/7".to_owned(),
            head_oid: "abc123".to_owned(),
        });
        assert_eq!(name_key(&session), "#7");
        session.review = None;
        let branch = BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        };
        session.branch_review = Some(branch.clone());
        assert_eq!(name_key(&session), "#bead/x-1");
        let target = Some(ReviewTarget::Branch(&branch));
        assert_eq!(target_key("x-1", target), name_key(&session));
        assert_eq!(target_key("x-1", None), "x-1");
    }

    #[test]
    fn a_resume_never_drops_the_wrapper_silently() {
        let current = ["limactl", "shell", "vm", "--"].map(str::to_owned);
        let old = vec!["env".to_owned(), "A=1".to_owned()];
        // The record keeps the wrapper of the start.
        let kept = record("x.1", Some(old.clone()));
        assert_eq!(resume_wrapper(&kept, &current), old);
        // A start without a wrapper (or with --no-wrapper) stays without one.
        let none = record("x.1", Some(Vec::new()));
        assert!(resume_wrapper(&none, &current).is_empty());
        // An unknown wrapper (an adopted session) uses the current setting.
        let unknown = record("x.1", None);
        assert_eq!(resume_wrapper(&unknown, &current), current.to_vec());
        assert!(resume_wrapper(&unknown, &[]).is_empty());
        // A project session never has a wrapper.
        let project = record("", None);
        assert!(resume_wrapper(&project, &current).is_empty());
    }

    #[test]
    fn a_review_without_a_bead_starts_in_the_wrapper() {
        let current = ["limactl", "shell", "vm", "--"].map(str::to_owned);
        let review = ReviewBrief {
            number: 7,
            url: "https://example.com/pull/7".to_owned(),
            head_oid: "abc123".to_owned(),
            ..ReviewBrief::default()
        };
        let pull_request = Some(ReviewTarget::PullRequest(&review));
        let wrapper = start_wrapper("", pull_request, false, &current);
        assert_eq!(wrapper, current.to_vec());
        // The record keeps the wrapper, and a resume uses it.
        let mut stored = record("", Some(wrapper));
        stored.review = Some(Review {
            number: review.number,
            url: review.url.clone(),
            head_oid: review.head_oid.clone(),
        });
        assert_eq!(resume_wrapper(&stored, &[]), current.to_vec());
        // A review with a bead and a bead session get the wrapper.
        assert_eq!(
            start_wrapper("x.1", pull_request, false, &current),
            current.to_vec()
        );
        // A branch review also without a bead gets the wrapper.
        let branch = BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        };
        let branch_review = Some(ReviewTarget::Branch(&branch));
        assert_eq!(
            start_wrapper("", branch_review, false, &current),
            current.to_vec()
        );
        stored.review = None;
        stored.branch_review = Some(branch.clone());
        assert_eq!(resume_wrapper(&stored, &[]), current.to_vec());
        assert!(start_wrapper("", branch_review, true, &current).is_empty());
        assert_eq!(
            start_wrapper("x.1", None, false, &current),
            current.to_vec()
        );
        // `--no-wrapper` and a project session start without the wrapper.
        assert!(start_wrapper("", pull_request, true, &current).is_empty());
        assert!(start_wrapper("x.1", None, true, &current).is_empty());
        assert!(start_wrapper("", None, false, &current).is_empty());
    }

    #[test]
    fn a_start_removes_the_old_result_and_a_resume_keeps_it() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("sessions/bdm-x_1/result");
        let file = dir.join("result.md");
        // A helper session gets an empty directory.
        prepare_result_dir(&dir, LaunchMode::Start, true).unwrap();
        assert!(dir.is_dir());
        std::fs::write(&file, "old result\n").unwrap();
        prepare_result_dir(&dir, LaunchMode::Resume, true).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old result\n");
        prepare_result_dir(&dir, LaunchMode::Start, true).unwrap();
        assert!(dir.is_dir() && !file.exists());
        // A start without an owner removes the old result and makes no
        // directory.
        std::fs::write(&file, "old result\n").unwrap();
        prepare_result_dir(&dir, LaunchMode::Start, false).unwrap();
        assert!(!dir.exists());
        prepare_result_dir(&dir, LaunchMode::Resume, false).unwrap();
        assert!(!dir.exists());

        // A symbolic link in place of the directory goes, and its target
        // stays.
        let outside = base.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("result.md"), "secret\n").unwrap();
        for mode in [LaunchMode::Start, LaunchMode::Resume] {
            std::os::unix::fs::symlink(&outside, &dir).unwrap();
            prepare_result_dir(&dir, mode, true).unwrap();
            let meta = std::fs::symlink_metadata(&dir).unwrap();
            assert!(meta.is_dir() && !file.exists(), "{mode:?}");
            assert!(outside.join("result.md").is_file(), "{mode:?}");
            std::fs::remove_dir(&dir).unwrap();
        }
        // A file in place of the directory goes too.
        std::fs::write(&dir, "file").unwrap();
        prepare_result_dir(&dir, LaunchMode::Resume, true).unwrap();
        assert!(dir.is_dir());
    }
}
