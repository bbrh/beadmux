//! The core of `bdm`: configuration, paths, agent definitions, launch plans,
//! hook records, status detection, the session store, the TUI state, the
//! activity digest, the last events journal record, the git data of the
//! project summary, the changes of the project root during a project
//! session, the request for a pull of the project root, the terminals in the
//! project root and the worktrees, the pull requests of the session
//! branches, the list of the open pull requests, the heads of the merged
//! pull requests, the delegated runs, the course model, the one read-only
//! model of all runs, the one request for new work, the stopping point of
//! a run, the queue of the beads to start next,
//! the agent slots of the machine, the named profiles, the slot for heavy commands, the free
//! memory, the resources of the machine, the usage limits of the agent
//! providers, the deployment model, the Vercel source of the deployments and
//! the local usage counts of the features.
//!
//! This crate has no terminal UI dependency.

pub mod activity;
pub mod agent;
pub mod capacity;
pub mod config;
pub mod config_lock;
pub mod course;
pub mod decisions;
pub mod delegate;
pub mod deployments;
pub mod diff;
pub mod engine;
pub mod error;
pub mod expected;
pub mod finish;
mod flock;
mod fsutil;
mod github;
pub mod heavy;
mod hidden;
pub mod history;
pub mod journal_mark;
pub mod memory;
pub mod merged;
pub mod notify;
pub mod paths;
pub mod pr_list;
pub mod project_git;
pub mod promote;
pub mod promoter;
pub mod pull_request;
pub mod queue;
pub mod resources;
pub mod root_changes;
pub mod root_pull;
pub mod routing;
pub mod runs;
pub mod runtime;
pub mod session;
pub mod slots;
pub mod start;
pub mod terminal;
pub mod tmux_conf;
pub mod ui_state;
pub mod usage;
pub mod vercel;
pub mod worktree;
pub mod worktree_copy;

pub use agent::def::{AgentDef, AgentDefWarning, AgentRegistry, HookDef, PaneRule};
pub use agent::hook::{
    HookArgs, HookInput, HookOutcome, HookRecord, HookStatus, SkipReason, hook_answer, run_hook,
};
pub use agent::launch::{EffortChoice, LaunchMode, LaunchPlan, LaunchRequest, ModelChoice};
pub use agent::models::{ModelEntry, ModelFormat};
pub use agent::prompt::{
    BeadBrief, BeadContent, ChecksBrief, ReadingBrief, ReviewBrief, ReviewTarget,
};
pub use agent::root_lock::{LockProgram, LockState};
pub use agent::status::{
    Observation, PaneSample, PaneStatus, StatusTracker, detect_pane_status, strip_ansi,
};
pub use config::{
    AgentConfig, BeadsBackend, CheckConfig, Config, ConfigOverrides, ConfigWarning,
    ConfigWarningKind, DelegateConfig, HeavyConfig, QueueConfig, UsageConfig,
};
pub use error::{CoreError, Result};
pub use flock::Flock;
#[cfg(feature = "fake")]
pub use hidden::{NORMAL, SAMPLES};
pub use hidden::{mask_hidden, reveal_hidden, show_hidden, strip_hidden};
pub use journal_mark::JournalMarkFile;
pub use paths::Paths;
pub use project_git::ProjectGit;
pub use root_changes::{RootChanges, RootHead, RootStart};
pub use session::model::{
    AgentSession, AgentStatus, BranchReview, Reading, ReadingTask, Review, TmuxState, Validation,
    Worktree, is_valid_session_name, project_dir_name, session_name_for_bead,
    session_name_for_branch_review, session_name_for_project, session_name_for_reading,
    session_name_for_review, session_name_for_validation,
};
pub use session::reconcile::{LiveRow, ReconcileKind, Reconciled, ReconciledSession, reconcile};
pub use session::store::SessionStore;
pub use ui_state::{UiState, UiStateFile};
pub use worktree::{BaseBranch, RootState, WorktreeCounts, WorktreeState};
