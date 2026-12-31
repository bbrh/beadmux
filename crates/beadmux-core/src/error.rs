//! The error type of `beadmux-core`.

use std::path::PathBuf;

use crate::AgentStatus;
use crate::agent::prompt::PromptProblem;
use crate::worktree::BranchRule;

/// An error from `beadmux-core`.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A file operation failed.
    #[error("cannot {op} {}: {source}", path.display())]
    Io {
        /// The operation, for example "read" or "rename".
        op: &'static str,
        /// The file or directory.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// A TOML file has a syntax error or a value of the wrong type.
    #[error("invalid TOML in {}: {message}", path.display())]
    Toml {
        /// The file.
        path: PathBuf,
        /// The parser message.
        message: String,
    },
    /// A configuration value is out of its range.
    #[error("invalid `{key}` in {}: {reason}", path.display())]
    InvalidConfig {
        /// The file.
        path: PathBuf,
        /// The dotted key, for example `ui.tree_width`.
        key: String,
        /// What is wrong.
        reason: String,
    },
    /// The agent of a wrapped session can write the `bdm` of the wrapper
    /// (setting `agent.wrapper_bdm`). The hook commands run that file
    /// outside the sandbox, so `bdm` refuses the start.
    #[error(
        "the agent can write {} (in {}): set agent.wrapper_bdm to a path that the agent cannot write",
        path.display(),
        dir.display()
    )]
    WrapperBdmWritable {
        /// The path of `bdm` inside the wrapper.
        path: PathBuf,
        /// The directory that the agent can write.
        dir: PathBuf,
    },
    /// A JSON file has a syntax error or a value of the wrong type.
    #[error("invalid JSON in {}: {source}", path.display())]
    Json {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: serde_json::Error,
    },
    /// The home directory is not known, so the default directories are not known.
    #[error("cannot find the home directory: set BDM_CONFIG_DIR and BDM_DATA_DIR")]
    NoHomeDir,
    /// An agent definition is not valid.
    #[error("invalid agent definition {id:?}: {reason}")]
    InvalidAgentDef {
        /// The agent id, or the file name when the id is not known.
        id: String,
        /// What is wrong.
        reason: String,
    },
    /// No agent definition has this id.
    #[error("unknown agent {0:?}")]
    UnknownAgent(String),
    /// A session name has characters that are not permitted.
    #[error("invalid session name {0:?}")]
    InvalidSessionName(String),
    /// A path is not valid UTF-8, so it cannot go into an argument or into JSON.
    #[error("path is not valid UTF-8: {}", .0.display())]
    NonUtf8Path(PathBuf),
    /// The session store has a version that this program does not know.
    #[error("{} has version {found}, but this bdm knows only version {supported}", path.display())]
    UnsupportedStoreVersion {
        /// The store file.
        path: PathBuf,
        /// The version in the file.
        found: u32,
        /// The version that this program writes.
        supported: u32,
    },
    /// A tmux call failed.
    #[error(transparent)]
    Tmux(#[from] beadmux_tmux::TmuxError),
    /// The operation needs an exited session, but the session runs.
    #[error("{} has a running agent session ({name})", owner(bead_id))]
    SessionLive {
        /// The session name.
        name: String,
        /// The bead id of the session. Empty for a project session.
        bead_id: String,
    },
    /// A voyage owns a bead or its record cannot be read.
    #[error("course: {0}")]
    Voyage(String),
    /// No agent session of this workspace has this name.
    #[error("no agent session {0}")]
    UnknownSession(String),
    /// The operation needs a running session, but the session exited.
    #[error("the agent session {0} does not run")]
    SessionNotLive(String),
    /// The control mode copy of a pane stopped or did not start.
    #[error("cannot follow the pane of {name} in tmux control mode: {reason}")]
    Mirror {
        /// The session name.
        name: String,
        /// The reason from tmux, or the step that failed.
        reason: String,
    },
    /// The agent needs an agent session id, but the record has none.
    #[error("the agent session {0} has no agent session id, so it cannot start or resume")]
    NoAgentSessionId(String),
    /// The agent selects its own session id, and `bdm` did not find it in
    /// the session list of the agent (`session_list_args`).
    #[error("cannot find the {agent} session of {name}, so {name} cannot resume: {reason}")]
    SessionIdNotFound {
        /// The session name.
        name: String,
        /// The display name of the agent.
        agent: String,
        /// Why the search failed.
        reason: String,
    },
    /// The agent definition has no `resume_args`, so the agent cannot
    /// resume.
    #[error("{agent} cannot resume a session in bdm, so {name} cannot resume. Start a new agent")]
    ResumeNotSupported {
        /// The session name.
        name: String,
        /// The display name of the agent.
        agent: String,
    },
    /// A bead id matches more than one live session, so the caller must
    /// give a session name.
    #[error(
        "{} has more than one agent session ({}). Give a session name",
        owner(bead_id),
        names.join(", ")
    )]
    AmbiguousSession {
        /// The bead id. Empty for the project sessions.
        bead_id: String,
        /// The names of the sessions that match.
        names: Vec<String>,
    },
    /// The working directory of a session does not exist, for example
    /// because the user removed its git worktree.
    #[error(
        "the directory {} of the agent session {name} does not exist. \
         The agent can resume only in its old directory",
        path.display()
    )]
    WorkdirMissing {
        /// The session name.
        name: String,
        /// The missing directory.
        path: PathBuf,
    },
    /// The project is not in a git repository, so `bdm` cannot make a
    /// worktree. Only an explicit worktree request gives this error: with
    /// the setting `agent.worktree`, the agent runs in the project root.
    #[error(
        "{} is not in a git repository, so bdm cannot make a worktree. \
         Start the agent without --worktree",
        dir.display()
    )]
    NotGitRepository {
        /// The project root.
        dir: PathBuf,
    },
    /// The directory of a new terminal does not exist.
    #[error("the directory {} does not exist", .0.display())]
    TerminalDirMissing(PathBuf),
    /// The program of the setting `ui.terminal_command` did not start, or
    /// it exited with an error.
    #[error("the terminal command {program:?} {reason}")]
    TerminalCommand {
        /// The program: the first element of the setting.
        program: String,
        /// What went wrong, for example `exited with status 1`.
        reason: String,
    },
    /// A git command failed.
    #[error("git {}: {message}", args.join(" "))]
    Git {
        /// The git arguments.
        args: Vec<String>,
        /// The error output of git, or the cause.
        message: String,
    },
    /// The head commit of a pull request is not in the repository after
    /// `git fetch`, so the review cannot start.
    #[error(
        "the commit {oid} of the pull request #{number} is not in the repository after git fetch. \
         The pull request can have a new head: load the list again with R"
    )]
    ReviewHead {
        /// The number of the pull request.
        number: u64,
        /// The head commit from the list of the pull requests.
        oid: String,
    },
    /// The branch of a branch review is not a local branch and not a branch
    /// of `origin` that git knows. `bdm` does not run `git fetch`.
    #[error(
        "the branch {0} does not exist: the repository has no refs/heads/{0} and no \
         refs/remotes/origin/{0}. bdm does not run git fetch"
    )]
    UnknownBranch(String),
    /// The branch of a branch review is the base branch, so the review has
    /// no change to read.
    #[error("the branch {branch} is the base branch {base}, so a review has no change to read")]
    BranchIsBase {
        /// The reviewed branch.
        branch: String,
        /// The base branch.
        base: String,
    },
    /// The base branch of a branch review or of a new session is not a valid
    /// branch name ([`crate::worktree::is_valid_review_branch_name`]), so
    /// `bdm` does not give it to git or to the agent.
    #[error("invalid base branch {0:?}: {rule}", rule = BranchRule::Review)]
    InvalidBaseBranch(String),
    /// The base branch of a new session (ARCHITECTURE 8.25) is not a local
    /// branch and not a branch of `origin` that git knows.
    #[error(
        "the base branch {0} of the promotion does not exist: the repository has no \
         refs/heads/{0} and no refs/remotes/origin/{0}. bdm does not make the branch and does not \
         run git fetch. Make the branch, or change the feature branch of the bead or \
         promote.stages"
    )]
    MissingBaseBranch(String),
    /// The promotion of a bead does not permit the start (ARCHITECTURE
    /// 8.25).
    #[error("{0}")]
    Promotion(String),
    /// The head commit of a branch review is not a commit of the
    /// repository, so the worktree cannot have it.
    #[error("the head commit {oid:?} of the branch {branch} is not in the repository")]
    BranchHead {
        /// The reviewed branch.
        branch: String,
        /// The head commit of the start.
        oid: String,
    },
    /// The worktree directory of a new session exists, but `bdm` cannot use
    /// it.
    #[error("cannot use the worktree directory {}: {reason}", path.display())]
    WorktreeConflict {
        /// The worktree directory.
        path: PathBuf,
        /// Why `bdm` cannot use it.
        reason: String,
    },
    /// A symbolic link on the way to the worktree directory of a relative
    /// `agent.worktree_dir` points outside the git top level, into a `.git`
    /// directory, or to nothing. The repository can commit such a link, and
    /// `git worktree add` follows it, so `bdm` does not make the worktree.
    #[error(
        "the worktree directory goes through the symbolic link {}: {reason}. \
         Remove the link, or set agent.worktree_dir to an absolute path in the global file",
        link.display()
    )]
    WorktreeDirLink {
        /// The symbolic link.
        link: PathBuf,
        /// Where the link points, or why `bdm` cannot follow it.
        reason: String,
    },
    /// The git state of a session worktree is not known (ARCHITECTURE 8.9).
    #[error("cannot read the git state of {}: {reason}", path.display())]
    WorktreeState {
        /// The worktree directory, or the project root when the base
        /// branch is not known.
        path: PathBuf,
        /// Why the state is not known.
        reason: String,
    },
    /// A desktop notification is not possible.
    #[error("cannot show a desktop notification: {0}")]
    Notify(String),
    /// A start on a bead got an empty bead id. A project session has its own
    /// start function.
    #[error("an agent session on a bead needs a bead id")]
    EmptyBeadId,
    /// The session has no git worktree, so there is no worktree to remove.
    #[error("the agent session {0} has no git worktree")]
    NoWorktree(String),
    /// Another operation, also of another `bdm` process, changes the session
    /// now: a start, a resume, a forget or a worktree removal.
    #[error("another bdm operation changes the agent session {0} now. Try again after it")]
    SessionBusy(String),
    /// A branch name is not valid. The branch that the operator chose for a
    /// start follows [`crate::worktree::is_valid_branch_name`]. The branch
    /// of a branch review follows
    /// [`crate::worktree::is_valid_review_branch_name`].
    #[error("invalid branch name {name:?}: {rule}")]
    InvalidBranch {
        /// The name as the operator gave it.
        name: String,
        /// The name rule that the name does not follow.
        rule: BranchRule,
    },
    /// Another worktree has the branch that the operator chose for a start
    /// checked out. git checks out a branch in one worktree only.
    #[error("the branch {branch} is checked out in {}, so a new worktree cannot have it", path.display())]
    BranchCheckedOut { branch: String, path: PathBuf },
    /// A directory of the branch refs that the sandbox opens is a symbolic
    /// link or not a directory. An agent can make such a link, and the
    /// sandbox would open its target.
    #[error(
        "the git directory {} is a symbolic link or not a directory, so the sandbox does not open it",
        .0.display()
    )]
    RefDirLink(PathBuf),
    /// `bdm` deletes only its own branches: the branches under `bead/` and
    /// the branches that the operator chose at the start.
    #[error("the branch {0} is not a branch of bdm, so bdm does not delete it")]
    ForeignBranch(String),
    /// A task for blocking file work stopped before its end, for example
    /// because the tokio runtime stops.
    #[error("a background file task stopped: {0}")]
    Task(String),
    /// The model of a start, or the setting `agents.<id>.model`, is not a
    /// model that the agent can get.
    #[error("{given} is not valid: {reason}")]
    InvalidModel {
        /// Where the model comes from, with the value, for example
        /// `agents.claude.model = ""`.
        given: String,
        /// What is wrong.
        reason: String,
    },
    /// The effort of a start, or the setting `agents.<id>.effort`, is not
    /// one of the `efforts` of the agent definition.
    #[error(
        "{given} is not valid: the {agent} agent has {}",
        effort_levels(levels)
    )]
    InvalidEffort {
        /// Where the effort comes from, with the value, for example
        /// `agents.claude.effort = "huge"`.
        given: String,
        /// The display name of the agent.
        agent: String,
        /// The effort levels of the agent. Empty: the agent has none.
        levels: Vec<String>,
    },
    /// The sandbox is on, but the agent definition has no `[sandbox]`
    /// table, so `bdm` cannot start the agent in a sandbox.
    #[error(
        "the {agent} agent has no sandbox, and bdm does not start a bead agent without a sandbox. \
         Start it with --no-sandbox, or set agent.sandbox = false in the global configuration file"
    )]
    NoSandbox {
        /// The display name of the agent.
        agent: String,
    },
    /// The checks of a deliver run start only in an enforced sandbox.
    #[error(
        "the checks cannot run with the agent {agent}: {reason}. bdm runs the checks of a \
         deliver run only in a sandbox that the agent cannot leave"
    )]
    ValidationSandbox {
        /// The id of the agent definition.
        agent: String,
        /// Why the sandbox is not sufficient.
        reason: String,
    },
    /// A reader session starts only in an enforced sandbox.
    #[error(
        "the agent {agent} cannot read the bead: {reason}. The action Read bead runs only in a \
         sandbox that the agent cannot leave"
    )]
    ReadingSandbox {
        /// The id of the agent definition.
        agent: String,
        /// Why the sandbox is not sufficient.
        reason: String,
    },
    /// The sandbox is on, and a setting turns off or widens the sandbox of
    /// the agent, or turns off the permission checks that the sandbox needs.
    #[error(
        "{key} = {value:?} turns off or widens the sandbox of the agent. \
         Remove the setting, or start with --no-sandbox"
    )]
    SandboxRefused {
        /// The setting, for example `agents.claude.permission_mode`.
        key: String,
        /// The refused value.
        value: String,
    },
    /// The sandbox is on, and the sandbox of the agent cannot reach the Dolt
    /// server of the workspace in the `bd` server mode.
    #[error("the workspace uses the bd server mode with {server}, and {reason}. {hint}")]
    SandboxBdServer {
        /// The Dolt server, for example `the port 127.0.0.1:3307`.
        server: String,
        /// Why the sandbox blocks the connection.
        reason: String,
        /// What the operator can do.
        hint: String,
    },
    /// The sandbox is on, and the agent can change a hooks directory of git,
    /// or a step on the way to it ([`GitDirs::hook_steps`]), that `bdm`
    /// cannot deny: the path is a write path of the sandbox, or a deny for
    /// it would block a write path. The git of the host runs these hooks
    /// outside the sandbox.
    ///
    /// [`GitDirs::hook_steps`]: crate::worktree::GitDirs::hook_steps
    #[error("the agent sandbox can change {}, {}", path.display(), hooks_message(*step))]
    SandboxHooks {
        /// The hooks directory, or the step on the way to it.
        path: PathBuf,
        /// `path` is a step on the way to the hooks directory, not the
        /// hooks directory.
        step: bool,
    },
    /// `bdm` cannot list a directory for the deny list of a sandboxed
    /// session. The start fails, so no directory stays readable by error.
    #[error("cannot list {} for the sandbox deny list: {source}", path.display())]
    SandboxList {
        /// The directory.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The plan file of `bdm agent-exec` is not valid.
    #[error("invalid agent plan {}: {reason}", path.display())]
    InvalidExecPlan {
        /// The plan file.
        path: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// A prompt of the caller is empty, too large, not UTF-8 text, or has a
    /// character that `bdm` refuses. It is the first prompt of a project
    /// session ([`crate::agent::prompt::check_prompt`]) or a follow-up
    /// prompt of `bdm send` ([`crate::agent::prompt::check_send_prompt`]).
    #[error("the prompt {0}")]
    InvalidPrompt(PromptProblem),
    /// `bdm send` gives a prompt only to an agent session with the status
    /// `Idle` ([`crate::runtime::Runtime::send_prompt`]). The pane got no
    /// key.
    #[error("{}", not_idle(name, *status))]
    SessionNotIdle {
        /// The session name.
        name: String,
        /// The status of the session at the check.
        status: AgentStatus,
    },
    /// Another send to the session held its lock for the whole time limit
    /// ([`crate::runtime::Runtime::send_prompt`]). The pane got no key from
    /// this send.
    #[error(
        "another bdm send to the agent session {name} is in progress. bdm waited {seconds} \
         seconds for it and sent no prompt. Wait with `bdm wait {name}`, then try again"
    )]
    SendInProgress {
        /// The session name.
        name: String,
        /// The time limit of the wait.
        seconds: u64,
    },
    /// The caller of a command is a helper session: a session with an owner
    /// (ARCHITECTURE 8.20). The command does nothing. The text names each
    /// command that runs `Runtime::check_caller`.
    #[error(
        "the agent session {caller} is a helper session of {owner}. \
         A helper session cannot run these bdm commands: start, review, send, stop, resume, \
         remove, pull-root, set (with a change)"
    )]
    HelperCaller {
        /// The session name of the caller.
        caller: String,
        /// The owner of the caller.
        owner: String,
    },
    /// The head of a session branch is not the commit that the worktree
    /// reports.
    #[error("the head of the branch {0} is not the head of its worktree")]
    BranchMoved(String),
    /// An agent session asked to accept changed paths (ARCHITECTURE 8.26).
    /// Only the operator can accept them.
    #[error(
        "the agent session {0} cannot accept a change outside the expected paths: \
         only the operator can accept it"
    )]
    AcceptCaller(String),
    /// An agent session asked to release the holds of a promotion
    /// (ARCHITECTURE 8.27). Only the operator can release them.
    #[error(
        "the agent session {0} cannot release the hold of a promotion: only the operator can \
         release it"
    )]
    ReleaseCaller(String),
    /// The session has no branch of a bead, so it has no work to promote.
    #[error("the agent session {0} has no session branch of a bead, so bdm cannot promote it")]
    NoPromotion(String),
    /// The record of the session has no expected paths.
    #[error("the agent session {0} has no expected paths")]
    NoExpectedPaths(String),
    /// The name of a changed path is not UTF-8, so it does not tell one file
    /// from another.
    #[error("bdm cannot accept {0}: the name is not UTF-8. Rename the file")]
    AcceptPath(String),
    /// The outer sandbox of a locked project session does not work
    /// (ARCHITECTURE 8.29). `bdm` never starts the session without it by
    /// itself.
    #[error(
        "cannot lock the files of the project for this session: {reason}. Repair the cause, or \
         start without the lock: bdm start --project --unlock, bdm resume <session> --unlock, or \
         \"Files: unlocked\" in the start window of the TUI"
    )]
    RootLock {
        /// What does not work.
        reason: String,
    },
    /// Only the operator can do this (ARCHITECTURE 8.29).
    #[error("only the operator can {action}: {reason}. Ask the operator to do it in bdm")]
    OperatorOnly {
        /// The operation, for example "unlock a project session".
        action: &'static str,
        /// Why the caller is not the operator.
        reason: String,
    },
    /// The project root cannot be pulled, or nobody can approve the request
    /// (ARCHITECTURE 8.29).
    #[error("cannot pull the project root: {0}")]
    RootPull(String),
    /// The unlock applies only to a project session (ARCHITECTURE 8.29).
    #[error("the agent session {0} is not a project session, so it has no lock")]
    NoRootLock(String),
}

/// The owner of the sessions of `bead_id` in a message: `bead <id>`, or
/// `the project root` for the empty bead id of a project session.
fn owner(bead_id: &str) -> String {
    if bead_id.is_empty() {
        "the project root".to_owned()
    } else {
        format!("bead {bead_id}")
    }
}

/// The message of [`CoreError::SessionNotIdle`]: the session, its status
/// and what the caller can do.
fn not_idle(name: &str, status: AgentStatus) -> String {
    let only_idle = "bdm sends a prompt only to an idle agent session";
    match status {
        AgentStatus::Waiting => format!(
            "the agent session {name} has the status waiting: it shows a dialog. \
             Only the operator answers a dialog, so bdm sends no prompt"
        ),
        AgentStatus::Exited { code: Some(code) } => {
            format!(
                "the agent session {name} has the status exited (exit code {code}). {only_idle}"
            )
        }
        AgentStatus::Exited { code: None } => {
            format!("the agent session {name} has the status exited. {only_idle}")
        }
        AgentStatus::Starting | AgentStatus::Running | AgentStatus::Idle | AgentStatus::Unknown => {
            format!(
                "the agent session {name} has the status {}. {only_idle}. \
                 Wait with `bdm wait {name}` first",
                status.label().to_lowercase()
            )
        }
    }
}

/// The effort levels of an agent in the message of
/// [`CoreError::InvalidEffort`].
fn effort_levels(levels: &[String]) -> String {
    if levels.is_empty() {
        "no effort levels".to_owned()
    } else {
        format!("the effort levels {}", levels.join(", "))
    }
}

/// The message of [`CoreError::SandboxHooks`] after the path. For a step,
/// the message tells the operator to set an absolute `core.hooksPath`. A
/// relative path with `..` goes through the top directory of a worktree.
fn hooks_message(step: bool) -> &'static str {
    if step {
        "an entry on the way to the git hooks directory. The path is a write path, or a deny \
         rule for it would block a write path. A relative core.hooksPath with .. can go through \
         the working directory. Set core.hooksPath to an absolute path outside the write paths \
         of the session, change agent.sandbox_write, or start with --no-sandbox"
    } else {
        "the git hooks directory. The path is a write path, or a deny rule for it would block a \
         write path. Set core.hooksPath to a separate directory, for example .githooks, change \
         agent.sandbox_write, or start with --no-sandbox"
    }
}

/// A result with [`CoreError`] as the default error.
pub type Result<T, E = CoreError> = std::result::Result<T, E>;

/// Returns a function that converts an I/O error into [`CoreError::Io`].
pub(crate) fn io_err(
    op: &'static str,
    path: impl Into<PathBuf>,
) -> impl FnOnce(std::io::Error) -> CoreError {
    let path = path.into();
    move |source| CoreError::Io { op, path, source }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn not_idle(status: AgentStatus) -> String {
        CoreError::SessionNotIdle {
            name: "bdm-root-demo-2".to_owned(),
            status,
        }
        .to_string()
    }

    #[test]
    fn a_session_that_is_not_idle_names_the_session_and_the_status() {
        assert_eq!(
            not_idle(AgentStatus::Waiting),
            "the agent session bdm-root-demo-2 has the status waiting: it shows a dialog. \
             Only the operator answers a dialog, so bdm sends no prompt"
        );
        assert_eq!(
            not_idle(AgentStatus::Exited { code: Some(3) }),
            "the agent session bdm-root-demo-2 has the status exited (exit code 3). \
             bdm sends a prompt only to an idle agent session"
        );
        assert_eq!(
            not_idle(AgentStatus::Exited { code: None }),
            "the agent session bdm-root-demo-2 has the status exited. \
             bdm sends a prompt only to an idle agent session"
        );
        for (status, text) in [
            (AgentStatus::Starting, "starting"),
            (AgentStatus::Running, "running"),
            (AgentStatus::Unknown, "unknown"),
        ] {
            assert_eq!(
                not_idle(status),
                format!(
                    "the agent session bdm-root-demo-2 has the status {text}. bdm sends a \
                     prompt only to an idle agent session. Wait with `bdm wait \
                     bdm-root-demo-2` first"
                )
            );
        }
    }
}
