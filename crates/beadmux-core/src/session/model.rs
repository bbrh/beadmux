//! Agent session records and agent status.

use std::fmt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::expected::SessionPaths;
use crate::promote::SessionPromotion;

use crate::agent::root_lock::LockState;
use crate::root_changes::RootStart;

/// The prefix of all tmux session names that `bdm` makes.
pub const SESSION_PREFIX: &str = "bdm-";

/// The longest part of the project directory name in the name of a project
/// session.
const PROJECT_NAME_MAX: usize = 40;

/// One run of an agent on one bead, inside one tmux session. The session
/// store keeps these records.
///
/// A project session is an agent session without a bead. It runs in the
/// project root, and its bead id is empty.
///
/// A review session reviews an open pull request in a detached worktree
/// (ARCHITECTURE 8.17). Its bead id is the bead of the pull request, or
/// empty when the pull request has no bead. A branch review session is a
/// review session of a local branch without a pull request (`bdm review
/// --branch`). Its bead id is the bead of the branch, or empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    /// The tmux session name, for example `bdm-bdtest-hkd_2`.
    pub name: String,
    /// The bead id, for example `bdtest-hkd.2`. Empty for a project session,
    /// and for a review session of a pull request or a branch without a
    /// bead.
    pub bead_id: String,
    /// The agent definition id, for example `claude`.
    pub agent: String,
    /// The directory where the agent runs.
    pub workdir: PathBuf,
    /// The agent session id: the UUID that `bdm` gave to the agent
    /// (`claude --session-id`), or the id that the agent selected and `bdm`
    /// found after the start (`ses_...` of OpenCode). It is `None` when the
    /// agent selects its own id and `bdm` did not find it, and for a session
    /// that `bdm` found in tmux without a record and without this id.
    pub agent_session_id: Option<String>,
    /// The time of the first start.
    pub created_at: DateTime<Utc>,
    /// The time of the last resume, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_at: Option<DateTime<Utc>>,
    /// The current run got a start prompt. The status can then be `Starting`
    /// until the agent submits it (ARCHITECTURE 8.6). `false` for a start
    /// without a prompt, a resume, an adopted session and an old record.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub start_prompt: bool,
    /// The time when `bdm` saw that the agent exited.
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
    /// The exit code of the agent, when tmux gave one.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// The pull request that a review session reviews. `None` for other
    /// sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
    /// The branch that a branch review session reviews (`bdm review
    /// --branch`, ARCHITECTURE 8.17). `None` for other sessions, also for a
    /// review session of a pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_review: Option<BranchReview>,
    /// The proposal that a validation session checks (ARCHITECTURE 8.21).
    /// `None` for other sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<Validation>,
    /// The operation of a reader session (ARCHITECTURE 8.40). `None` for other
    /// sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<Reading>,
    /// The git worktree of the session, when the session has its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// The wrapper command of the start (setting `agent.wrapper`). A resume
    /// uses this wrapper, not the current setting. `Some` with an empty list:
    /// the session started without a wrapper. `None`: `bdm` does not know the
    /// wrapper, for example for an adopted session or an old record. A resume
    /// then uses the current setting `agent.wrapper`, so it does not run the
    /// agent outside the environment of the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper: Option<Vec<String>>,
    /// The sandbox of the start or of the last resume (ARCHITECTURE 8.13).
    /// `Some(true)`: the agent runs in the sandbox of its definition.
    /// `Some(false)`: the agent runs without a sandbox, for example a project
    /// session or a start with `--no-sandbox`. `None`: `bdm` does not know,
    /// for example for an adopted session or an old record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
    /// The model of the start. A resume gives the same model to the agent,
    /// not the current setting `agents.<id>.model`. `None`: the start gave
    /// no model, or `bdm` does not know it, for example for an adopted
    /// session or an old record. A resume then gives no model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort level of the start. A resume gives the same level to the
    /// agent, not the current setting `agents.<id>.effort`. `None`: the
    /// start gave no level, or `bdm` does not know it, for example for an
    /// adopted session or an old record. A resume then gives no level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The name that the operator gave the session (`E` in the TUI). It
    /// replaces the default label: the pane title, else the agent and the
    /// start time. `None`: the default label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    /// The owner of a helper session: the name of the project session that
    /// started this session with `bdm` (ARCHITECTURE 8.20). `None`: the
    /// session is not a helper session, for example a start of the operator,
    /// an adopted session or an old record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The base branch, the stage and the route that the start recorded
    /// (ARCHITECTURE 8.25). The metadata of the bead does not change them
    /// later. `None`: the session has no worktree, or neither a stage nor a
    /// feature branch applied at the start, or `bdm` does not know them, for
    /// example for an adopted session or an old record. Then the work goes
    /// to no stage, and the setting `agent.base_branch` gives the base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion: Option<SessionPromotion>,
    /// The expected paths of the bead at the start, and the paths outside
    /// them that the operator accepted (ARCHITECTURE 8.26). The metadata of
    /// the bead does not change them later. `None`: no expected paths were
    /// set, the session has no worktree, or `bdm` does not know them, for
    /// example for an adopted session or an old record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<SessionPaths>,
    /// The head of the session branch at the start, before the agent ran
    /// (ARCHITECTURE 8.27). The commits before it are not the work of this
    /// session. A new start in the same worktree keeps the value of the
    /// record that it replaces. `None`: the session has no session branch, or
    /// `bdm` does not know the commit, for example for an old record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_commit: Option<String>,
    /// The git state of the project root at the start of the current run of
    /// a project session (ARCHITECTURE 8.12). `None`: another session, a
    /// project root that git cannot read, an adopted session or an old
    /// record. The session then gets no mark for changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_start: Option<RootStart>,
    /// The lock of the project root for the current run of a project session
    /// (ARCHITECTURE 8.29). `None`: another session, an adopted session or a
    /// run of an older `bdm`. Nothing limits such a project session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_lock: Option<LockState>,
    /// The id of the queued run that this session executes (ARCHITECTURE 8.30).
    /// It exists before the session. `None`: the start did not come from the
    /// queue, or an older `bdm` made the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// The pull request of a review session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    /// The number of the pull request.
    pub number: u64,
    /// The URL of the pull request.
    pub url: String,
    /// The head commit that the worktree of the review has checked out.
    pub head_oid: String,
}

/// The branch of a branch review session: a local branch without a pull
/// request (ARCHITECTURE 8.17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchReview {
    /// The reviewed branch, for example `bead/x-1`.
    pub branch: String,
    /// The base branch of the review, for example `main`.
    pub base: String,
    /// The head commit of the branch at the start. The worktree of the
    /// review has it checked out.
    pub head_oid: String,
}

/// The commit of a validation session: a session that runs the checks of
/// the proposal of a deliver run in its sandbox (ARCHITECTURE 8.21).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validation {
    /// The id of the deliver run, or of an attempt of a voyage.
    pub run: String,
    /// The full commit id that the worktree of the session got.
    pub head_oid: String,
    /// True for the checks of a voyage (ARCHITECTURE 8.43).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub voyage: bool,
    /// The sandbox of the launch plan of the session
    /// ([`crate::LaunchPlan::enforced_sandbox`]).
    pub sandbox: String,
}

/// The operation of a reader session: a session that reads one bead for the
/// navpoint Read bead of a course (ARCHITECTURE 8.40).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    /// The id of the operation in the record of the voyage.
    pub operation: Uuid,
    /// The full commit id that the worktree of the session got.
    pub head_oid: String,
    /// What the session reads.
    #[serde(default, skip_serializing_if = "ReadingTask::is_bead")]
    pub task: ReadingTask,
}

/// What a reader session reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadingTask {
    /// The requirements of a bead, for Read bead (ARCHITECTURE 8.40).
    #[default]
    Bead,
    /// A change and its bead, for Verify completeness (ARCHITECTURE 8.43).
    Completeness,
}

impl ReadingTask {
    fn is_bead(&self) -> bool {
        *self == Self::Bead
    }

    /// The name for the operator.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bead => "read",
            Self::Completeness => "completeness",
        }
    }
}

/// A git worktree that `bdm` made for one agent session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    /// The directory of the worktree.
    pub path: PathBuf,
    /// The branch that the worktree has checked out, for example `bead/bdtest-hkd.2`.
    /// Empty for the detached worktree of a review session.
    pub branch: String,
    /// The operator chose the branch at the start, for example
    /// `bug/abc-123`. Then the sandbox lets the agent write this branch
    /// also outside `bead/`, and `D` can delete it. A session that `bdm`
    /// adopts without its record gets `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chosen: bool,
}

impl AgentSession {
    /// Returns true for a project session: an agent session without a bead
    /// that is not a review session and not a validation session.
    pub fn is_project(&self) -> bool {
        self.bead_id.is_empty() && !self.is_review() && !self.is_validation()
    }

    /// Returns true for a validation session: it runs the checks of a
    /// deliver run. It is not a worker, a reviewer or a coordinator.
    pub fn is_validation(&self) -> bool {
        self.validation.is_some()
    }

    /// Returns true for a review session: the review of a pull request or
    /// of a branch. A reader session is one too: it reads in a detached
    /// worktree, and it is not an agent that works on its bead.
    pub fn is_review(&self) -> bool {
        self.review.is_some() || self.branch_review.is_some() || self.is_reading()
    }

    /// Returns true for a reader session of a course.
    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Returns true for a branch review session (`bdm review --branch`).
    pub fn is_branch_review(&self) -> bool {
        self.branch_review.is_some()
    }

    /// Returns true for a helper session: a session with an owner.
    pub fn is_helper(&self) -> bool {
        self.owner.is_some()
    }

    /// The base branch in the record, as a git revision. `None`: the setting
    /// `agent.base_branch` applies.
    pub fn base(&self) -> Option<&str> {
        self.promotion.as_ref().map(|p| p.base.as_str())
    }

    /// The start time of the current run: the last resume, else the first start.
    /// Hook records older than this time belong to an old run.
    pub fn run_started_at(&self) -> DateTime<Utc> {
        self.resumed_at.unwrap_or(self.created_at)
    }
}

/// The state of the tmux session of an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TmuxState {
    /// The session exists and its pane runs.
    Alive,
    /// The session exists, but the pane process exited (`pane_dead` is 1).
    Dead {
        /// The exit status from `pane_dead_status`.
        code: Option<i32>,
    },
    /// The session is not in the tmux list.
    Missing,
}

/// The observed state of an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// The agent started recently and gave no other signal.
    Starting,
    /// The agent works on a turn.
    Running,
    /// The agent waits for input from the operator, for example a permission.
    Waiting,
    /// The agent finished its turn and waits for a new prompt.
    Idle,
    /// The agent process exited.
    Exited {
        /// The exit code, when known.
        code: Option<i32>,
    },
    /// No signal gives the status.
    Unknown,
}

impl AgentStatus {
    /// The urgency of the status. A higher value is more urgent. The tree uses
    /// it to show the most urgent status of a subtree:
    /// `Waiting` > `Running` > `Starting` > `Idle` > `Unknown` > `Exited`.
    pub fn urgency(self) -> u8 {
        match self {
            Self::Waiting => 5,
            Self::Running => 4,
            Self::Starting => 3,
            Self::Idle => 2,
            Self::Unknown => 1,
            Self::Exited { .. } => 0,
        }
    }

    /// Returns the most urgent status, or `None` for an empty input.
    pub fn most_urgent(statuses: impl IntoIterator<Item = Self>) -> Option<Self> {
        statuses.into_iter().max_by_key(|s| s.urgency())
    }

    /// The marker of the status. A square or the diamond is an agent status,
    /// and a circle is a bead status.
    pub fn glyph(self) -> char {
        match self {
            Self::Running => '■',
            Self::Waiting => '◆',
            Self::Idle => '□',
            Self::Starting => '◧',
            Self::Exited { .. } => '✕',
            Self::Unknown => '?',
        }
    }

    /// The display label of the status, for example `Running`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Idle => "Idle",
            Self::Exited { .. } => "Exited",
            Self::Unknown => "Unknown",
        }
    }

    /// Returns true when the agent process can still run.
    pub fn is_live(self) -> bool {
        !matches!(self, Self::Exited { .. })
    }
}

impl fmt::Display for AgentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exited { code: Some(code) } => write!(f, "Exited ({code})"),
            other => f.write_str(other.label()),
        }
    }
}

/// Returns the tmux session name for a bead: `bdm-` and the bead id. Each
/// character other than an ASCII letter, a digit, `-` or `_` becomes `_`, so
/// `bdtest-hkd.2` gives `bdm-bdtest-hkd_2`. The tmux crate owns the rule.
pub fn session_name_for_bead(bead_id: &str) -> String {
    beadmux_tmux::session_name_for(bead_id)
}

/// Returns the tmux session name for a project session in `project_root`:
/// `bdm-root-` and the directory name, for example `bdm-root-myapp`. The
/// directory name makes the names of two projects on one tmux server
/// different. The rules of [`session_name_for_bead`] apply.
pub fn session_name_for_project(project_root: &Path) -> String {
    let dir = project_dir_name(project_root);
    if dir.is_empty() {
        beadmux_tmux::session_name_for("root")
    } else {
        beadmux_tmux::session_name_for(&format!("root-{dir}"))
    }
}

/// Returns the tmux session name for a review of the pull request `number`
/// in `project_root`: `bdm-pr<number>-` and the directory name, for example
/// `bdm-pr7-myapp`. The rules of [`session_name_for_bead`] apply.
pub fn session_name_for_review(project_root: &Path, number: u64) -> String {
    let dir = project_dir_name(project_root);
    if dir.is_empty() {
        beadmux_tmux::session_name_for(&format!("pr{number}"))
    } else {
        beadmux_tmux::session_name_for(&format!("pr{number}-{dir}"))
    }
}

/// Returns the tmux session name for a review of the branch `branch`:
/// `bdm-review-` and the branch with `-` for each `/`, for example
/// `bdm-review-bead-x-1` for `bead/x-1`. The rules of
/// [`session_name_for_bead`] apply. A branch that
/// [`crate::worktree::is_valid_review_branch_name`] accepts has
/// [`crate::worktree::BRANCH_MAX`] bytes or fewer, so its session name is a
/// valid session name ([`is_valid_session_name`]).
pub fn session_name_for_branch_review(branch: &str) -> String {
    beadmux_tmux::session_name_for(&format!("review-{}", branch.replace('/', "-")))
}

/// Returns the tmux session name for the checks of the deliver run `run`:
/// `bdm-checks-` and the run id. The rules of [`session_name_for_bead`]
/// apply.
pub fn session_name_for_validation(run: &str) -> String {
    beadmux_tmux::session_name_for(&format!("checks-{run}"))
}

/// Returns the tmux session name of a reader session of the bead `bead_id`:
/// `bdm-read-` and the bead id. The rules of [`session_name_for_bead`] apply.
/// A reviewer of a course gets `bdm-verify-`.
pub fn session_name_for_reading(bead_id: &str, task: ReadingTask) -> String {
    let prefix = match task {
        ReadingTask::Bead => "read",
        ReadingTask::Completeness => "verify",
    };
    beadmux_tmux::session_name_for(&format!("{prefix}-{bead_id}"))
}

/// The start of the directory name of the project root, for a session name
/// and the terminal title of the TUI. The name can contain any character.
pub fn project_dir_name(project_root: &Path) -> String {
    project_root
        .file_name()
        .map(|name| {
            name.to_string_lossy()
                .chars()
                .take(PROJECT_NAME_MAX)
                .collect()
        })
        .unwrap_or_default()
}

/// Returns true when `name` is safe as a tmux session name and as a file
/// name: 1 to 200 ASCII letters, digits, `-` or `_`, and the first character
/// is not `-`.
pub fn is_valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Returns true when `id` is safe as an agent session id in an argument of
/// the agent: 1 to 200 ASCII letters, digits, `-`, `_` or `.`, and the first
/// character is not `-`, so the agent cannot read it as a flag.
pub fn is_valid_agent_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_tells_no_wrapper_from_an_unknown_wrapper() {
        let old = r#"{"name":"bdm-x_1","bead_id":"x.1","agent":"claude","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.wrapper, None);
        session.wrapper = Some(Vec::new());
        let text = serde_json::to_string(&session).unwrap();
        assert!(text.contains(r#""wrapper":[]"#), "{text}");
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back.wrapper, Some(Vec::new()));
    }

    #[test]
    fn the_record_tells_no_sandbox_from_an_unknown_sandbox() {
        let old = r#"{"name":"bdm-x_1","bead_id":"x.1","agent":"claude","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.sandbox, None);
        assert!(!serde_json::to_string(&session).unwrap().contains("sandbox"));
        for value in [false, true] {
            session.sandbox = Some(value);
            let text = serde_json::to_string(&session).unwrap();
            assert!(text.contains(&format!(r#""sandbox":{value}"#)), "{text}");
            let back: AgentSession = serde_json::from_str(&text).unwrap();
            assert_eq!(back.sandbox, Some(value));
        }
    }

    #[test]
    fn the_record_keeps_the_model_and_an_old_record_has_none() {
        let old = r#"{"name":"bdm-x_1","bead_id":"x.1","agent":"claude","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.model, None);
        assert!(!serde_json::to_string(&session).unwrap().contains("model"));
        session.model = Some("model-a".to_owned());
        let text = serde_json::to_string(&session).unwrap();
        assert!(text.contains(r#""model":"model-a""#), "{text}");
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn the_record_keeps_the_effort_and_an_old_record_has_none() {
        let old = r#"{"name":"bdm-x_1","bead_id":"x.1","agent":"claude","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.effort, None);
        assert!(!serde_json::to_string(&session).unwrap().contains("effort"));
        session.effort = Some("high".to_owned());
        let text = serde_json::to_string(&session).unwrap();
        assert!(text.contains(r#""effort":"high""#), "{text}");
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn the_record_keeps_the_promotion_and_an_old_record_has_none() {
        use crate::promote::{RouteStep, Via};
        let old = r#"{"name":"bdm-x_1","bead_id":"x.1","agent":"claude","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!((session.promotion.as_ref(), session.base()), (None, None));
        assert_eq!(session.start_commit, None);
        assert!(
            !serde_json::to_string(&session)
                .unwrap()
                .contains("promotion")
        );
        session.promotion = Some(SessionPromotion {
            base: "develop".to_owned(),
            to: "development".to_owned(),
            route: vec![RouteStep {
                branch: "develop".to_owned(),
                via: Via::Merge,
            }],
        });
        session.start_commit = Some("a".repeat(40));
        let text = serde_json::to_string(&session).unwrap();
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back, session);
        assert_eq!(back.base(), Some("develop"));
    }

    #[test]
    fn the_record_keeps_a_custom_name() {
        let old = r#"{"name":"bdm-x_1","bead_id":"x.1","agent":"claude","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.custom_name, None);
        assert!(
            !serde_json::to_string(&session)
                .unwrap()
                .contains("custom_name")
        );
        session.custom_name = Some("Web server".to_owned());
        let text = serde_json::to_string(&session).unwrap();
        assert!(text.contains(r#""custom_name":"Web server""#), "{text}");
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn the_record_keeps_the_lock_and_an_old_record_has_no_limit() {
        let old = r#"{"name":"bdm-root-app","bead_id":"","agent":"codex","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(LockState::label(session.root_lock), "no limit");
        assert!(!serde_json::to_string(&session).unwrap().contains("lock"));
        session.root_lock = Some(LockState::Locked);
        let text = serde_json::to_string(&session).unwrap();
        assert!(text.contains(r#""root_lock":"locked""#), "{text}");
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn the_record_keeps_the_owner_and_an_old_record_has_none() {
        let old = r#"{"name":"bdm-root-app-2","bead_id":"","agent":"codex","workdir":"/repo","created_at":"2026-12-04T10:00:00Z"}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.owner, None);
        assert!(!session.is_helper());
        assert!(!serde_json::to_string(&session).unwrap().contains("owner"));
        session.owner = Some("bdm-root-app".to_owned());
        assert!(session.is_helper());
        let text = serde_json::to_string(&session).unwrap();
        assert!(text.contains(r#""owner":"bdm-root-app""#), "{text}");
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn urgency_order() {
        let ordered = [
            AgentStatus::Waiting,
            AgentStatus::Running,
            AgentStatus::Starting,
            AgentStatus::Idle,
            AgentStatus::Unknown,
            AgentStatus::Exited { code: Some(0) },
        ];
        for pair in ordered.windows(2) {
            assert!(pair[0].urgency() > pair[1].urgency(), "{pair:?}");
        }
        assert_eq!(
            AgentStatus::most_urgent([
                AgentStatus::Idle,
                AgentStatus::Waiting,
                AgentStatus::Running
            ]),
            Some(AgentStatus::Waiting)
        );
        assert_eq!(AgentStatus::most_urgent([]), None);
    }

    #[test]
    fn glyphs_and_labels() {
        assert_eq!(AgentStatus::Running.glyph(), '■');
        assert_eq!(AgentStatus::Waiting.glyph(), '◆');
        assert_eq!(AgentStatus::Idle.glyph(), '□');
        assert_eq!(AgentStatus::Starting.glyph(), '◧');
        assert_eq!(AgentStatus::Exited { code: None }.glyph(), '✕');
        assert_eq!(AgentStatus::Unknown.glyph(), '?');
        assert_eq!(AgentStatus::Waiting.label(), "Waiting");
        assert_eq!(
            AgentStatus::Exited { code: Some(2) }.to_string(),
            "Exited (2)"
        );
        assert_eq!(AgentStatus::Exited { code: None }.to_string(), "Exited");
        assert!(!AgentStatus::Exited { code: None }.is_live());
        assert!(AgentStatus::Unknown.is_live());
    }

    #[test]
    fn session_names() {
        assert_eq!(session_name_for_bead("bdtest-hkd.2"), "bdm-bdtest-hkd_2");
        assert_eq!(session_name_for_bead("a:b/../c"), "bdm-a_b____c");
        assert!(is_valid_session_name("bdm-bdtest-hkd_2"));
        assert!(!is_valid_session_name(""));
        assert!(!is_valid_session_name("-x"));
        assert!(!is_valid_session_name("../x"));
        assert!(!is_valid_session_name("a.b"));
        assert!(is_valid_session_name(&session_name_for_bead("x y.z")));
        for id in ["bdtest-hkd.2", "a:b", "x #{y}", "é.1"] {
            let name = session_name_for_bead(id);
            assert_eq!(name, beadmux_tmux::session_name_for(id));
            assert!(name.starts_with(SESSION_PREFIX));
            assert!(beadmux_tmux::is_valid_session_name(&name));
        }
    }

    #[test]
    fn agent_session_ids() {
        for id in [
            "5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10",
            "ses_dbcbbc96cffe909Gt17990mrAk",
        ] {
            assert!(is_valid_agent_session_id(id), "{id}");
        }
        for id in ["", "-s", "a b", "a/b", "x\n", "é", &"x".repeat(201)] {
            assert!(!is_valid_agent_session_id(id), "{id:?}");
        }
    }

    #[test]
    fn project_session_names() {
        assert_eq!(
            session_name_for_project(Path::new("/home/a/myapp")),
            "bdm-root-myapp"
        );
        assert_eq!(
            session_name_for_project(Path::new("/home/a/my.app v2")),
            "bdm-root-my_app_v2"
        );
        assert_eq!(session_name_for_project(Path::new("/")), "bdm-root");
        let long = format!("/x/{}", "é".repeat(100));
        let name = session_name_for_project(Path::new(&long));
        assert_eq!(name.len(), "bdm-root-".len() + PROJECT_NAME_MAX);
        assert!(is_valid_session_name(&name));
    }

    #[test]
    fn review_session_names() {
        assert_eq!(
            session_name_for_review(Path::new("/home/a/my.app"), 7),
            "bdm-pr7-my_app"
        );
        assert_eq!(session_name_for_review(Path::new("/"), 12), "bdm-pr12");
        assert_eq!(
            session_name_for_branch_review("bead/x-1"),
            "bdm-review-bead-x-1"
        );
        assert_eq!(
            session_name_for_branch_review("bug/v1.2_a"),
            "bdm-review-bug-v1_2_a"
        );
    }

    #[test]
    fn each_review_branch_gives_a_valid_session_name() {
        use crate::worktree::{BRANCH_MAX, is_valid_review_branch_name};
        assert_eq!(
            session_name_for_branch_review("feature/a/b"),
            "bdm-review-feature-a-b"
        );
        assert_eq!(session_name_for_branch_review("main"), "bdm-review-main");
        let longest = "a".repeat(BRANCH_MAX);
        let wide = format!("{}/x", "é".repeat((BRANCH_MAX - 2) / 2));
        for branch in [
            "feature/a/b",
            "main",
            "a/-x",
            "fix@home+1",
            "ветка/x.1",
            longest.as_str(),
            wide.as_str(),
        ] {
            assert!(is_valid_review_branch_name(branch), "{branch}");
            let name = session_name_for_branch_review(branch);
            assert!(is_valid_session_name(&name), "{name}");
            assert!(beadmux_tmux::is_valid_session_name(&name), "{name}");
        }
        // Two branches can give the same session name. The start then takes
        // the name with `-2`, as for a bead session.
        assert_eq!(
            session_name_for_branch_review("a/b"),
            session_name_for_branch_review("a-b")
        );
    }

    #[test]
    fn a_branch_review_is_a_review_and_an_old_record_loads_without_it() {
        let old = r#"{"name":"bdm-pr7-app","bead_id":"","agent":"claude","workdir":"/w","created_at":"2026-12-04T10:00:00Z","review":{"number":7,"url":"https://example.test/pull/7","head_oid":"abc"}}"#;
        let mut session: AgentSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.branch_review, None);
        assert!(session.is_review() && !session.is_branch_review());
        assert!(
            !serde_json::to_string(&session)
                .unwrap()
                .contains("branch_review")
        );

        session.name = "bdm-review-bead-x-1".to_owned();
        session.review = None;
        assert!(session.is_project());
        session.branch_review = Some(BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        });
        assert!(session.is_review() && session.is_branch_review());
        assert!(!session.is_project());
        // A branch review with a bead is not a bead session either.
        session.bead_id = "x-1".to_owned();
        assert!(session.is_review() && !session.is_project());
        let text = serde_json::to_string(&session).unwrap();
        assert!(
            text.contains(&format!(
                r#""branch_review":{{"branch":"bead/x-1","base":"main","head_oid":"{}"}}"#,
                "a".repeat(40)
            )),
            "{text}"
        );
        let back: AgentSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn a_project_session_has_an_empty_bead_id() {
        let json = r#"{
            "name": "bdm-root-app", "bead_id": "", "agent": "claude",
            "workdir": "/repo", "agent_session_id": null,
            "created_at": "2026-12-04T10:00:00Z"
        }"#;
        let mut session: AgentSession = serde_json::from_str(json).unwrap();
        assert!(session.is_project());
        assert!(!session.is_review());
        session.bead_id = "x.1".to_owned();
        assert!(!session.is_project());
        // A review of a pull request without a bead is not a project
        // session.
        session.bead_id.clear();
        session.review = Some(Review {
            number: 7,
            url: "https://example.test/pull/7".to_owned(),
            head_oid: "a".repeat(40),
        });
        assert!(!session.is_project());
        assert!(session.is_review());
        let back: AgentSession =
            serde_json::from_value(serde_json::to_value(&session).unwrap()).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn record_json_roundtrip_and_tolerance() {
        let json = r#"{
            "name": "bdm-x_1", "bead_id": "x.1", "agent": "claude",
            "workdir": "/repo", "agent_session_id": "5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10",
            "created_at": "2026-12-04T10:00:00Z", "future_field": 1
        }"#;
        let session: AgentSession = serde_json::from_str(json).unwrap();
        assert_eq!(
            session.agent_session_id.as_deref(),
            Some("5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10")
        );
        assert_eq!(session.ended_at, None);
        assert_eq!(session.run_started_at(), session.created_at);
        let back: AgentSession =
            serde_json::from_value(serde_json::to_value(&session).unwrap()).unwrap();
        assert_eq!(back, session);
    }

    #[test]
    fn a_record_with_the_removed_vm_field_loads() {
        // Records of the stopped Layer 2 can have a `vm` field.
        let json = r#"{
            "name": "bdm-x_1", "bead_id": "x.1", "agent": "claude",
            "workdir": "/repo", "agent_session_id": null,
            "created_at": "2026-12-04T10:00:00Z",
            "vm": {"name": "bdm", "worktree": "/w", "branch": "bead/x_1"}
        }"#;
        let session: AgentSession = serde_json::from_str(json).unwrap();
        assert_eq!(session.name, "bdm-x_1");
        assert!(!serde_json::to_string(&session).unwrap().contains("\"vm\""));
    }

    #[test]
    fn a_validation_session_is_not_a_review_and_not_a_project_session() {
        let json = r#"{
            "name": "bdm-checks-run-0000000b", "bead_id": "", "agent": "claude",
            "workdir": "/tree", "agent_session_id": null,
            "created_at": "2026-12-04T10:00:00Z"
        }"#;
        let mut session: AgentSession = serde_json::from_str(json).unwrap();
        assert!(!session.is_validation());
        assert!(
            !serde_json::to_string(&session)
                .unwrap()
                .contains("validation")
        );
        session.validation = Some(Validation {
            run: "run-0000000b".to_owned(),
            head_oid: "c".repeat(40),
            sandbox: "bubblewrap".to_owned(),
            voyage: false,
        });
        assert!(session.is_validation());
        assert!(!session.is_project() && !session.is_review());
        assert_eq!(session_name_for_validation("run-0000000b"), session.name);
        let text = serde_json::to_string(&session).unwrap();
        assert_eq!(
            serde_json::from_str::<AgentSession>(&text).unwrap(),
            session
        );
    }
}
