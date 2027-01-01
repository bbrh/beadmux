//! The command line.
//!
//! `bdm hook` is a fast path: it runs before the argument parser, without a
//! tokio runtime, a configuration file, `bd` or tmux. `bdm agent-exec` also
//! runs without a tokio runtime, and replaces the process with the agent.
//! `bdm status-line` is a fast path too, and replaces the process with the
//! status line command of the user.
//! `bdm heavy`, `bdm resources`, `bdm usage` and `bdm run-checks` also run
//! without `bd`, tmux and a log.
//! All other commands run in a tokio runtime and log to
//! `<data>/logs/bdm.log`, never to the terminal.

/// Writes a line to stderr. The text can have a part from `bd`, from a
/// bead or from an agent, so it goes through [`safe_text`].
macro_rules! report {
    ($($arg:tt)*) => {
        eprintln!("{}", $crate::cli::safe_text(&format!($($arg)*)))
    };
}

pub(crate) mod agent;
mod agent_exec;
mod beads;
mod capacity;
mod count;
pub(crate) mod course;
mod decisions;
mod delegate;
mod doctor;
mod heavy;
mod history;
mod history_share;
mod hook;
mod intake;
mod logging;
mod ls;
mod paths;
mod pr;
mod promote;
mod prs;
mod pull_root;
pub(crate) mod queue;
mod recommend;
mod resources;
pub(crate) mod result;
mod review;
mod run_checks;
pub mod runs;
mod send;
mod set;
pub(crate) mod slots;
mod status_line;
mod usage;
mod verify;
mod wait;
mod workflow;

#[cfg(test)]
mod same_request_tests;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;
use beadmux_core::agent::launch::{BD_ENV, SOCKET_ENV};
use beadmux_core::capacity::status_line::{COMMAND_OPTION, STATUS_LINE_COMMAND};
use beadmux_core::routing::Task;
use beadmux_core::start::WorkflowRequest;
use beadmux_core::usage::Recorder;
use beadmux_core::{EffortChoice, ModelChoice, show_hidden, strip_ansi};
use clap::{ArgGroup, Parser, Subcommand};

use crate::context::{AppContext, LoadOptions};
pub(crate) use agent::{NO_CALLER, caller as session_caller, find_caller};
use agent::{PaneSize, StartArgs, StartTarget};
use count::Count;
use decisions::DecisionsCommand;
use recommend::{RecommendArgs, TaskComplexity};
use review::{ReviewArgs, ReviewSubject};
use workflow::{StartOutput, StartWork, WorkflowCommand};

/// A terminal UI for beads that runs coding agents on beads in tmux.
#[derive(Debug, Parser)]
#[command(name = "bdm", version, override_help = include_str!("help.txt"))]
struct Cli {
    /// The directory where the workspace discovery starts.
    #[arg(short = 'C', long = "dir", value_name = "PATH", global = true)]
    dir: Option<PathBuf>,
    /// The tmux socket name. Overrides `BDM_SOCKET` and `tmux.socket`.
    #[arg(long, value_name = "NAME", global = true)]
    socket: Option<String>,
    /// The `bd` program. Overrides `BDM_BD` and `beads.bd_path`.
    #[arg(long, value_name = "PATH", global = true)]
    bd: Option<String>,
    /// Start and resume bead agents without a sandbox. Overrides
    /// `agent.sandbox`.
    #[arg(long, global = true)]
    no_sandbox: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start work on a bead, without the TUI: one agent, or with --workflow or
    /// --step the steps of a workflow. --preview shows the plan only.
    #[command(group = ArgGroup::new("of_agent")
        .args([
            "next", "project", "worktree", "no_worktree", "another", "size", "no_wrapper",
            "model", "effort", "profile", "branch", "no_prompt",
        ])
        .multiple(true)
        .conflicts_with("workflow_or_step"))]
    Start {
        /// The bead id. Leave it out with `--next`, `--project` or `--linear`.
        #[arg(required_unless_present_any = ["next", "project", "linear"])]
        bead: Option<String>,
        /// Start an agent on the next ready bead (`bd ready`) that is not an
        /// epic, has no assignee and has no live agent session.
        #[arg(long, conflicts_with_all = ["bead", "another"])]
        next: bool,
        /// Start a project session: an agent in the project root, without a
        /// bead. It gets no prompt, except with --prompt-file. It never has
        /// a worktree, and it keeps the permission checks of the agent.
        #[arg(
            long,
            conflicts_with_all = ["bead", "next", "worktree", "no_worktree"]
        )]
        project: bool,
        /// The first prompt of a project session, from a UTF-8 text file. `-`
        /// reads stdin. The agent gets the text without a change. The limit
        /// is 8192 bytes.
        // clap does not ask for an argument that conflicts with a given
        // argument, so `requires` alone accepts a bead and --next.
        #[arg(
            long,
            value_name = "FILE",
            requires = "project",
            conflicts_with_all = ["bead", "next"]
        )]
        prompt_file: Option<PathBuf>,
        /// Start a project session without the lock of the project files:
        /// the agent can change all files in the project root. Only the
        /// operator can do this, so an agent session gets an error.
        #[arg(long, requires = "project", conflicts_with_all = ["bead", "next"])]
        unlock: bool,
        /// Run the agent in a new git worktree. Overrides `agent.worktree`.
        /// Outside git, the start fails.
        #[arg(long, overrides_with = "no_worktree")]
        worktree: bool,
        /// Run the agent in the project root. Overrides `agent.worktree`.
        #[arg(long, overrides_with = "worktree")]
        no_worktree: bool,
        /// Start one more agent also when the bead, or the project root, has
        /// a live agent session.
        #[arg(long)]
        another: bool,
        /// The pane size, COLUMNSxROWS. The default is the terminal size.
        #[arg(long, value_name = "COLSxROWS")]
        size: Option<PaneSize>,
        /// The agent: the id of an agent definition, for example claude,
        /// codex or opencode. Overrides `agent.default`.
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
        /// Start a bead agent without the wrapper command of the setting
        /// `agent.wrapper`.
        #[arg(long, conflicts_with = "project")]
        no_wrapper: bool,
        /// The model of the agent, with a name that the agent CLI accepts.
        /// Overrides `agents.<id>.model`.
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,
        /// The effort level of the agent, for example high. It must be a
        /// level of the agent definition. Overrides `agents.<id>.effort`.
        #[arg(long, value_name = "LEVEL")]
        effort: Option<String>,
        /// The profile (`routing.profiles.<name>` of the global
        /// configuration file) that gives the agent, the model and the
        /// effort together. It replaces the settings of the agent, so it
        /// does not go with --agent, --model or --effort.
        #[arg(
            long,
            value_name = "NAME",
            conflicts_with_all = ["agent", "model", "effort"]
        )]
        profile: Option<String>,
        /// The branch of the new worktree, for example bug/abc-123: a
        /// prefix, one `/` and a name. The session and the worktree
        /// directory get the name bdm-bug-abc-123. A space becomes `-`. The
        /// default is bead/<id>. The agent gets a worktree also with
        /// `agent.worktree = false`.
        #[arg(
            long,
            value_name = "BRANCH",
            value_parser = agent::parse_branch,
            conflicts_with_all = ["no_worktree", "project"]
        )]
        branch: Option<String>,
        /// Start a bead agent without its first prompt. You type the first
        /// prompt after `bdm attach`. bdm still claims the bead.
        #[arg(long, conflicts_with = "project")]
        no_prompt: bool,
        /// Write the new session as one JSON object, with the fields of
        /// `bdm ls --json`, instead of text. A workflow gives its run, and
        /// --preview gives the plan.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        work: Box<StartWork>,
    },
    /// Start a review agent on an open pull request, or with --branch on a
    /// branch without a pull request, without the TUI.
    ///
    /// bdm reads the pull request with `gh pr view`. The agent reviews the
    /// head commit in a new worktree without a branch, as `w` in the TUI. A
    /// closed or merged pull request, and a number without a pull request,
    /// give the exit status 1. A live review agent on the pull request does
    /// not stop the start.
    ///
    /// With --branch, bdm reads the head commit of the local branch, else of
    /// origin/<branch>, without `git fetch` and without `gh`. A branch that
    /// does not exist, and the base branch, give the exit status 1.
    Review {
        /// The number of the pull request.
        #[arg(
            value_parser = clap::value_parser!(u64).range(1..),
            required_unless_present = "branch",
            conflicts_with = "branch"
        )]
        number: Option<u64>,
        /// Review this branch without a pull request, for example
        /// bead/x-1: a local branch, else a branch of origin. Each name that
        /// git accepts as a branch name is valid, for example main or
        /// feature/a/b. The session gets the name bdm-review-bead-x-1.
        #[arg(long, value_name = "BRANCH", allow_hyphen_values = true)]
        branch: Option<String>,
        /// The base branch of the review, only with --branch. The default
        /// is the base branch that the session of the branch recorded, else
        /// agent.base_branch, else the branch of the main worktree.
        // clap does not enforce `requires` when the number is given,
        // because `--branch` conflicts with the number.
        #[arg(
            long,
            value_name = "BRANCH",
            requires = "branch",
            conflicts_with = "number"
        )]
        base: Option<String>,
        /// The agent: the id of an agent definition, for example claude,
        /// codex or opencode. Overrides `agent.default`.
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
        /// The model of the agent, with a name that the agent CLI accepts.
        /// Overrides `agents.<id>.model`.
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,
        /// The effort level of the agent, for example high. It must be a
        /// level of the agent definition. Overrides `agents.<id>.effort`.
        #[arg(long, value_name = "LEVEL")]
        effort: Option<String>,
        /// The pane size, COLUMNSxROWS. The default is the terminal size.
        #[arg(long, value_name = "COLSxROWS")]
        size: Option<PaneSize>,
        /// Write the new session as one JSON object, with the fields of
        /// `bdm ls --json`, instead of text.
        #[arg(long)]
        json: bool,
    },
    /// List the agent sessions of the workspace.
    Ls {
        /// Write JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Attach the terminal to the agent session of a bead.
    Attach {
        /// A session name, or a bead id with one live agent session.
        target: String,
    },
    /// Wait until the agent of a session ends its turn, shows a dialog or
    /// exits.
    ///
    /// The status Idle ends the wait after the status Running, or after 5
    /// seconds of Idle at each check. The exit status is 0 at the end of the
    /// wait, 2 at the time limit and 1 for an error.
    Wait {
        /// A session name, or a bead id with one live agent session.
        target: String,
        /// The time limit in seconds.
        #[arg(long, value_name = "SECONDS", default_value_t = wait::DEFAULT_TIMEOUT_SECS)]
        timeout: u64,
        /// Write the outcome as one JSON object instead of a line of text.
        #[arg(long)]
        json: bool,
    },
    /// Print the result file of a helper session.
    ///
    /// The agent of a helper session writes its result to
    /// <data>/sessions/<session>/result/result.md. The text is untrusted:
    /// bdm prints it without escape sequences and without control
    /// characters other than the line break and the tab. A missing file, a
    /// symbolic link, a file that is not a regular file and a file of more
    /// than 1048576 bytes give the exit status 1.
    Result {
        /// A session name, or a bead id with one live agent session.
        target: String,
    },
    /// Send a follow-up prompt to an idle agent session.
    ///
    /// The text comes from a file, or from stdin with `-`. bdm reads the
    /// status of the session first: only the status Idle passes. Each other
    /// status gives the exit status 1, and the session gets no key. bdm
    /// pastes the text into the pane, then presses Enter. The text must not
    /// be empty, must not have more than 1048576 bytes, and must not have a
    /// control character other than a line break or a tab. A helper session
    /// cannot run this command.
    Send {
        /// A session name, or a bead id with one live agent session.
        target: String,
        /// The prompt, from a UTF-8 text file. `-` reads stdin.
        #[arg(long, value_name = "FILE")]
        file: PathBuf,
        /// After the send, wait as `bdm wait` does: until the agent ends its
        /// turn, shows a dialog or exits. The exit status is then 2 at the
        /// time limit.
        #[arg(long)]
        wait: bool,
        /// The time limit of --wait in seconds.
        #[arg(
            long,
            value_name = "SECONDS",
            default_value_t = wait::DEFAULT_TIMEOUT_SECS,
            requires = "wait"
        )]
        timeout: u64,
        /// Write the outcome of --wait as one JSON object, as `bdm wait
        /// --json` does.
        #[arg(long, requires = "wait")]
        json: bool,
    },
    /// Stop the agent of a bead. The record stays, so a resume is possible.
    Stop {
        /// A session name, or a bead id with one live agent session.
        target: String,
        /// The mark of the start that you saw (`bdm run status`). A newer
        /// start of the session gives an error, and nothing changes.
        #[arg(long, value_name = "MARK")]
        attempt: Option<String>,
    },
    /// Start an exited agent session again, with its conversation. A project
    /// session is locked again: the agent cannot change the project files.
    Resume {
        /// A session name, or a bead id with one exited agent session.
        target: String,
        /// Resume a project session without the lock of the project files,
        /// for this run. A session that runs stops first. Only the operator
        /// can do this, so an agent session gets an error.
        #[arg(long)]
        unlock: bool,
        /// The pane size, COLUMNSxROWS. The default is the terminal size.
        #[arg(long, value_name = "COLSxROWS")]
        size: Option<PaneSize>,
        /// The mark of the start that you saw (`bdm run status`). A newer
        /// start of the session gives an error, and nothing changes.
        #[arg(long, value_name = "MARK")]
        attempt: Option<String>,
    },
    /// Remove the git worktree and the record of an exited agent session,
    /// after a confirmation. git keeps a worktree with changes or untracked
    /// files. The branch stays, unless you give --delete-branch. For a
    /// session without a worktree, for example a project session, bdm
    /// removes only the record.
    #[command(visible_alias = "rm")]
    Remove {
        /// A session name, or a bead id with one exited agent session.
        target: String,
        /// Also delete the branch with `git branch -d`, or as the branch of
        /// a merged pull request (gh). A branch that is not merged stays;
        /// then the exit status is 1.
        #[arg(long)]
        delete_branch: bool,
        /// Remove without a confirmation. Without a terminal, bdm asks for
        /// this option.
        #[arg(short, long)]
        yes: bool,
        /// The mark of the start that you saw (`bdm run status`). A newer
        /// start of the session gives an error, and nothing changes.
        #[arg(long, value_name = "MARK")]
        attempt: Option<String>,
    },
    /// Push the branch of an agent session to origin and open a pull
    /// request with gh. An open pull request of the branch gets the push,
    /// and bdm makes no second one. The URL goes to stdout, and the bead
    /// gets the comment "PR: <url>".
    Pr {
        /// A session name, or a bead id with one agent session with a
        /// worktree.
        target: String,
        /// The base branch of the pull request. The default is the base
        /// branch that the session recorded, else agent.base_branch, else
        /// the branch of the main worktree.
        #[arg(long, value_name = "BRANCH")]
        base: Option<String>,
    },
    /// Show or change how far the finished work of a bead goes without a
    /// question to the operator, and the folders that its work changes.
    /// Without an option, bdm shows the values, also the values from an
    /// ancestor. bdm keeps the values in the
    /// metadata of the bead. A helper session cannot change them.
    Set {
        /// The bead id.
        bead: String,
        /// Where the work can finish: none (local work), review or the name
        /// of a stage of promote.stages. inherit removes the value of the bead.
        #[arg(long, visible_alias = "finish-at", value_name = "STAGE")]
        promote: Option<String>,
        /// The branch that gets the work first, before the stages.
        #[arg(long, value_name = "BRANCH")]
        feature_branch: Option<String>,
        /// Remove the feature branch of the bead. A value of an ancestor
        /// then applies.
        #[arg(long, conflicts_with = "feature_branch")]
        no_feature_branch: bool,
        /// A folder that the work of the bead changes, relative to the top
        /// directory of the repository. Use the option again for each
        /// folder: the new list replaces the old list. A path that the last
        /// commit does not have gives a warning.
        #[arg(long = "path", value_name = "FOLDER")]
        paths: Vec<String>,
        /// Remove the expected folders of the bead. A value of an ancestor
        /// then applies.
        #[arg(long, conflicts_with = "paths")]
        no_paths: bool,
    },
    /// Show the expected paths of an agent session, and the changed files
    /// outside them. Such a change holds the promotion of the work until the
    /// operator accepts it.
    Paths {
        /// A session name, or a bead id with one agent session with a
        /// worktree.
        target: String,
        /// Accept the shown changes, after a question on the terminal. A
        /// later change of another file outside the paths needs a new
        /// acceptance. An agent session cannot accept a change.
        #[arg(long)]
        accept: bool,
    },
    /// Take the finished work of an agent session one step to "Finish at".
    ///
    /// The work goes only to a stage that you confirmed at the start of the
    /// agent. A stage with `via = "merge"` gets a merge into the local
    /// branch, and a stage with `via = "pr"` gets a pull request. bdm never
    /// merges a pull request. It pushes only the source branch. On a terminal,
    /// bdm asks you before it releases a hold. An agent session cannot release
    /// a hold. The output tells what you do next. The exit status is 0 when
    /// the work moved or is at its last stage, 2 when it waits, 3 when it is
    /// held and 1 for an error.
    Promote {
        /// A session name, or a bead id with one agent session with a
        /// worktree.
        target: String,
        /// Write the result as one JSON object, and ask nothing.
        #[arg(long)]
        json: bool,
    },
    /// List the open pull requests of the repository with their beads and
    /// agent sessions. bdm runs gh pr list at each run and lists at most 50
    /// pull requests, the newest change first.
    Prs {
        /// Write JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// List the pull requests of all authors. Without it, bdm lists the
        /// pull requests of the gh user, unless ui.pull_requests is all.
        #[arg(long)]
        all: bool,
    },
    /// Ask the operator for `git pull --ff-only` in the project root.
    ///
    /// The agent of a locked project session cannot run the command itself.
    /// The TUI shows the request (F), and the operator approves or refuses
    /// it. bdm then runs only this command, one time. The exit status is 0
    /// after the pull, 2 at the time limit, and 1 for an error, a refusal
    /// or when no TUI runs.
    PullRoot {
        /// The time limit for the answer in seconds.
        #[arg(
            long,
            value_name = "SECONDS",
            default_value_t = wait::DEFAULT_TIMEOUT_SECS,
            value_parser = clap::value_parser!(u64).range(1..=86400)
        )]
        timeout: u64,
    },
    /// The decision inbox: the questions that need the judgment of the
    /// operator. Without a subcommand, bdm lists the records.
    Decisions {
        #[command(subcommand)]
        command: Option<DecisionsCommand>,
    },
    /// Read the conversation history of the project: the past prompts and
    /// the visible replies of Claude Code and Codex. Off by default
    /// (history.enabled). An agent session cannot run these commands.
    History {
        #[command(subcommand)]
        command: history::HistoryCommand,
    },
    /// Check bd, tmux, gh and the agent CLI, and show the paths of bdm.
    Doctor,
    /// The older commands for workflows. They stay for scripts. Use `bdm start
    /// --workflow`, `bdm workflow` and `bdm run`.
    Course {
        /// Write JSON instead of text.
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        command: course::CourseCommand,
    },
    /// Show the workflows and the steps that `bdm start` and `bdm queue add` can
    /// run. It changes nothing.
    Workflow {
        #[command(subcommand)]
        command: WorkflowCommand,
    },
    /// Show all work of the project in one list: the agents, the queue, the
    /// workflows and the delegated runs. Also act on one run.
    Run {
        #[command(subcommand)]
        command: runs::RunCommand,
    },
    /// Delegate a plan or beads to a project agent: an opt-in run with a
    /// coordinator session. The manual commands do not change.
    Delegate {
        #[command(subcommand)]
        command: delegate::DelegateCommand,
    },
    /// The queue of the beads to start next. The operator and the project
    /// sessions share it. While the bdm TUI is open, it starts the next
    /// approved bead when the machine has a free agent slot (bdm slots).
    Queue {
        #[command(subcommand)]
        command: queue::QueueCommand,
    },
    /// Show if the machine has room for one more agent: the used slots, the
    /// recommended number, the free memory and the load.
    ///
    /// The number is a guide ([queue] in the global configuration). The advice
    /// is to start the agent now, or to add its bead to the queue.
    Slots {
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Show the usage limits of Claude Code and Codex: the used and the
    /// remaining part, the reset time and the age of each value. Also shows
    /// the number of agents that work now.
    ///
    /// The limits are for the full account of each login. The command asks
    /// Codex for new values when the last ones are older than 1 minute. This
    /// takes some seconds and sends no prompt. Claude Code gives its values
    /// while its sessions work. The command only reads: it starts no agent and
    /// changes no setting.
    Capacity {
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Show only the stored values, and do not ask Codex. A sandboxed
        /// agent always gets the stored values.
        #[arg(long)]
        cached: bool,
    },
    /// Recommend a profile for a task from your lists ([routing] in the global
    /// configuration) and the usage limits, or tell why each one must wait.
    ///
    /// The command only reads: it starts no agent, claims no bead and changes no
    /// setting. You give the type and the complexity, and bdm asks no model. A
    /// hold is an answer too, so the exit status is 0.
    Recommend {
        /// The type of the task: a name of routing.preferred, for example
        /// implementation.
        #[arg(long = "type", value_name = "TYPE")]
        kind: String,
        /// How much judgment the task needs.
        #[arg(long)]
        complexity: TaskComplexity,
        /// The profile that you selected. bdm shows what speaks against it, and
        /// never replaces it.
        #[arg(long, value_name = "NAME")]
        profile: Option<String>,
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Use only the stored limits, and do not ask Codex.
        #[arg(long)]
        cached: bool,
    },
    /// Run a heavy command, for example a build or a test, in the one slot
    /// that all projects of this machine share.
    ///
    /// The command waits for the slot and for free memory, at most
    /// heavy.max_wait_secs (default 90 seconds). Then bdm stops with the exit
    /// status 75 and does not run it. Else the exit status is that of the
    /// command. Only the global configuration sets the limits ([heavy]).
    Heavy {
        /// The program and its arguments. No shell reads them.
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<OsString>,
    },
    /// Show the memory, the swap, the CPU and the disk of this machine now,
    /// and the past OOM kills.
    ///
    /// The command only reads. It needs no beads workspace and starts
    /// nothing. Each value has its scope. A value that the system does not
    /// give is unavailable, never zero.
    Resources {
        /// Write JSON instead of tables. The sizes are in bytes.
        #[arg(long)]
        json: bool,
    },
    /// Show the number of beads of each status: ready, in progress, blocked,
    /// open, deferred and closed.
    ///
    /// The rules are those of the bead markers in the tree of bdm. The command
    /// only reads. It needs a beads workspace, but no tmux and no agent.
    Beads {
        /// Write JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Show which features you use, from the local counts on this machine.
    ///
    /// The report has the least used features first. It needs no beads
    /// workspace, changes no count and sends nothing. The collection is off
    /// by default (usage.enabled in the global configuration).
    Usage(usage::UsageArgs),
    /// Write a hook record. The agent runs this command.
    #[command(hide = true)]
    Hook {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// Record the usage limits in the status line input of Claude Code, then
    /// run the status line command of the user. Claude Code runs this command.
    #[command(hide = true)]
    StatusLine {
        /// The status line command of the user, for `sh -c`.
        #[arg(long, value_name = "COMMAND", allow_hyphen_values = true)]
        command: Option<OsString>,
    },
    /// Start a sandboxed agent from its plan file, with a reduced
    /// environment. The tmux pane of the agent runs this command.
    #[command(hide = true)]
    AgentExec {
        /// The plan file that bdm wrote for the session.
        #[arg(long, value_name = "FILE")]
        plan: PathBuf,
    },
    /// Run the checks of a deliver run in the sandbox of a validation
    /// session, and write the results file of the session.
    #[command(hide = true)]
    RunChecks,
}

impl Command {
    /// True for a command that must write nothing, also no log and no session
    /// record.
    fn only_reads(&self) -> bool {
        match self {
            Self::Start { work, .. } => work.preview,
            Self::Run { command } => command.only_reads(),
            Self::Workflow { .. } => true,
            Self::Decisions { command } => matches!(
                command,
                None | Some(DecisionsCommand::List { .. } | DecisionsCommand::Show { .. })
            ),
            Self::Delegate { command } => command.only_previews(),
            _ => false,
        }
    }
}

/// Parses the command line and runs the command, or the TUI when there is
/// no command.
pub fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == "hook") {
        return hook::run(&args[2..]);
    }
    if args.get(1).is_some_and(|arg| arg == STATUS_LINE_COMMAND) {
        let given = args.get(2).is_some_and(|arg| arg == COMMAND_OPTION);
        return status_line::run(args.get(3).filter(|_| given).map(OsString::as_os_str));
    }
    let cli = Cli::parse_from(args);
    let count = Count::new(cli.command.as_ref());
    match &cli.command {
        Some(Command::Hook { args }) => return hook::run(args),
        Some(Command::StatusLine { command }) => return status_line::run(command.as_deref()),
        Some(Command::AgentExec { plan }) => return agent_exec::run(plan),
        Some(Command::RunChecks) => return run_checks::run(),
        Some(Command::Heavy { command }) => {
            let code = heavy::run(command, cli.dir.as_deref(), count.recorder());
            return count.end(Ok(code));
        }
        Some(Command::Resources { json }) => {
            return count.end(Ok(resources::run(*json, cli.dir.as_deref())));
        }
        Some(Command::Usage(args)) => return count.end(usage::run(args)),
        _ => {}
    }
    let logs = match &cli.command {
        // Its reads write nothing, and its other commands have their records.
        Some(Command::Course { .. }) => false,
        Some(command) => !command.only_reads(),
        None => true,
    };
    let _log_guard = if logs { logging::init() } else { None };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => return fail(&anyhow::Error::new(err).context("cannot start tokio")),
    };
    let result = runtime.block_on(run(cli, count.recorder().clone()));
    count.end(result)
}

/// Untrusted text for the terminal: without escape sequences and without
/// control characters other than the line break and the tab. The operator
/// sees each hidden character as an escape ([`show_hidden`]).
fn safe_text(text: &str) -> String {
    show_hidden(&strip_ansi(text))
}

fn fail(err: &anyhow::Error) -> ExitCode {
    tracing::error!("{err:#}");
    report!("bdm: {err:#}");
    ExitCode::FAILURE
}

/// The value of the environment variable `name`. `None` for an empty value and
/// for a value that is not UTF-8.
fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

async fn run(cli: Cli, usage: Recorder) -> anyhow::Result<ExitCode> {
    let options = LoadOptions {
        dir: match cli.dir {
            Some(dir) => dir,
            None => std::env::current_dir()?,
        },
        socket: cli.socket.or_else(|| variable(SOCKET_ENV)),
        bd: cli.bd.or_else(|| variable(BD_ENV)),
        agent: None,
        profile: None,
        no_sandbox: cli.no_sandbox,
        only_reads: false,
        usage,
    };
    let Some(command) = cli.command else {
        let ctx = AppContext::load(&options).await?;
        crate::tui::run(ctx).await?;
        return Ok(ExitCode::SUCCESS);
    };
    execute(options, command).await
}

/// The command of `argv`, the arguments of an action.
fn parse(argv: &[String]) -> anyhow::Result<Command> {
    let cli = Cli::try_parse_from(argv).context("bdm cannot run the command of this action")?;
    cli.command.context("this action has no command")
}

/// Runs another command in this process, with the workspace and the programs of
/// `options`. The command does all its checks, as from a shell, and counts its
/// own use.
async fn run_as(options: &LoadOptions, command: Command) -> anyhow::Result<ExitCode> {
    let count = Count::new(Some(&command));
    let options = LoadOptions {
        usage: count.recorder().clone(),
        ..options.clone()
    };
    let result = Box::pin(execute(options, command)).await;
    Ok(count.end(result))
}

async fn execute(options: LoadOptions, command: Command) -> anyhow::Result<ExitCode> {
    let options = LoadOptions {
        only_reads: command.only_reads(),
        ..options
    };
    match command {
        Command::Doctor => doctor::run(&options).await,
        command @ Command::Start { .. } => match start_order(command)? {
            StartOrder::Workflow { request, output } => {
                workflow::run_start(&options, *request, output).await
            }
            StartOrder::Agent(args) => {
                // The tool check and the runtime then use this agent.
                let options = LoadOptions {
                    agent: args.agent.clone(),
                    profile: args.profile.clone(),
                    ..options
                };
                let ctx = AppContext::load(&options).await?;
                agent::start(&ctx, &args).await
            }
        },
        Command::Review {
            number,
            branch,
            base,
            agent,
            model,
            effort,
            size,
            json,
        } => {
            let subject = match (number, branch) {
                (Some(number), _) => ReviewSubject::PullRequest(number),
                (None, Some(branch)) => ReviewSubject::Branch { branch, base },
                // clap needs the number or `--branch`.
                (None, None) => anyhow::bail!("bdm review needs a number or --branch"),
            };
            // As for `bdm start`: the tool check and the runtime use this
            // agent.
            let options = LoadOptions {
                agent: agent.clone(),
                ..options
            };
            let ctx = AppContext::load(&options).await?;
            let args = ReviewArgs {
                subject,
                size,
                agent,
                model: model.map(ModelChoice::Model),
                effort: effort.map(EffortChoice::Level),
                json,
            };
            review::run(&ctx, &args).await
        }
        Command::Ls { json } => {
            let ctx = AppContext::load(&options).await?;
            ls::run(&ctx, json).await
        }
        Command::Attach { target } => {
            let ctx = AppContext::load(&options).await?;
            agent::attach(&ctx, &target).await
        }
        Command::Wait {
            target,
            timeout,
            json,
        } => {
            let ctx = AppContext::load(&options).await?;
            wait::run(&ctx, &target, Duration::from_secs(timeout), json).await
        }
        Command::Result { target } => {
            let ctx = AppContext::load(&options).await?;
            result::run(&ctx, &target).await
        }
        Command::Send {
            target,
            file,
            wait,
            timeout,
            json,
        } => {
            // Before the runtime: a text that bdm cannot use runs no tmux.
            let text = send::read_text(&file).await?;
            let ctx = AppContext::load(&options).await?;
            let wait = wait.then(|| Duration::from_secs(timeout));
            send::run(&ctx, &target, &text, wait, json).await
        }
        Command::Stop { target, attempt } => {
            let ctx = AppContext::load(&options).await?;
            agent::stop(&ctx, &target, attempt.as_deref()).await
        }
        Command::Resume {
            target,
            unlock,
            size,
            attempt,
        } => {
            let ctx = AppContext::load(&options).await?;
            agent::resume(&ctx, &target, attempt.as_deref(), unlock, size).await
        }
        Command::Remove {
            target,
            delete_branch,
            yes,
            attempt,
        } => {
            let ctx = AppContext::load(&options).await?;
            agent::remove(&ctx, &target, attempt.as_deref(), delete_branch, yes).await
        }
        Command::Pr { target, base } => {
            let ctx = AppContext::load(&options).await?;
            pr::run(&ctx, &target, base).await
        }
        Command::Set {
            bead,
            promote,
            feature_branch,
            no_feature_branch,
            paths,
            no_paths,
        } => {
            let ctx = AppContext::load(&options).await?;
            let changes = set::Changes {
                promote,
                feature_branch,
                no_feature_branch,
                paths,
                no_paths,
            };
            set::run(&ctx, &bead, &changes).await
        }
        Command::Paths { target, accept } => {
            let ctx = AppContext::load(&options).await?;
            paths::run(&ctx, &target, accept).await
        }
        Command::Promote { target, json } => {
            let ctx = AppContext::load(&options).await?;
            promote::run(&ctx, &target, json).await
        }
        Command::Prs { json, all } => {
            let ctx = AppContext::load(&options).await?;
            prs::run(&ctx, json, all).await
        }
        Command::PullRoot { timeout } => {
            let ctx = AppContext::load(&options).await?;
            pull_root::run(&ctx, Duration::from_secs(timeout)).await
        }
        Command::Decisions { command } => {
            let ctx = AppContext::load(&options).await?;
            decisions::run(&ctx, command.unwrap_or_default()).await
        }
        Command::History { command } => history::run(&options, command).await,
        Command::Course { command, json } => course::run(&options, command, json).await,
        Command::Workflow { command } => workflow::run(&options, command).await,
        Command::Run { command } => runs::run(&options, command).await,
        Command::Delegate { command } => {
            let ctx = AppContext::load(&options).await?;
            delegate::run(&ctx, command).await
        }
        Command::Queue { command } => {
            let ctx = AppContext::load(&options).await?;
            queue::run(&ctx, command).await
        }
        Command::Slots { json } => {
            let ctx = AppContext::load(&options).await?;
            slots::run(&ctx, json).await
        }
        Command::Capacity { json, cached } => capacity::run(&options, json, cached).await,
        Command::Recommend {
            kind,
            complexity,
            profile,
            json,
            cached,
        } => {
            let args = RecommendArgs {
                task: Task {
                    kind,
                    complexity: complexity.into(),
                },
                profile,
                json,
                cached,
            };
            recommend::run(&options, args).await
        }
        Command::Hook { args } => Ok(hook::run(&args)),
        Command::StatusLine { command } => Ok(status_line::run(command.as_deref())),
        Command::AgentExec { plan } => Ok(agent_exec::run(&plan)),
        Command::RunChecks => Ok(run_checks::run()),
        Command::Heavy { command } => Ok(heavy::run(&command, None, &options.usage)),
        Command::Resources { json } => Ok(resources::run(json, Some(&options.dir))),
        Command::Beads { json } => beads::run(&options, json).await,
        Command::Usage(args) => usage::run(&args),
    }
}

/// What `bdm start` starts.
enum StartOrder {
    Agent(Box<StartArgs>),
    Workflow {
        request: Box<WorkflowRequest>,
        output: StartOutput,
    },
}

fn start_order(command: Command) -> anyhow::Result<StartOrder> {
    let Command::Start {
        bead,
        next,
        project,
        worktree,
        no_worktree,
        another,
        size,
        agent,
        no_wrapper,
        model,
        effort,
        profile,
        branch,
        no_prompt,
        prompt_file,
        unlock,
        json,
        work,
    } = command
    else {
        anyhow::bail!("this command is no start");
    };
    let output = StartOutput {
        preview: work.preview,
        yes: work.yes,
        json,
    };
    if let Some(request) = work.request(bead.clone())? {
        let request = Box::new(request);
        return Ok(StartOrder::Workflow { request, output });
    }
    Ok(StartOrder::Agent(Box::new(StartArgs {
        target: start_target(bead, next, project)?,
        worktree: worktree_choice(worktree, no_worktree),
        another,
        size,
        agent,
        no_wrapper,
        model: model.map(ModelChoice::Model),
        effort: effort.map(EffortChoice::Level),
        profile,
        branch,
        no_prompt,
        prompt_file,
        unlock,
        json,
        preview: output.preview,
    })))
}

/// The target of `bdm start`. clap makes sure that there is one.
fn start_target(bead: Option<String>, next: bool, project: bool) -> anyhow::Result<StartTarget> {
    match (bead, next, project) {
        (_, _, true) => Ok(StartTarget::Project),
        (_, true, _) => Ok(StartTarget::Next),
        (Some(bead), _, _) => Ok(StartTarget::Bead(bead)),
        (None, false, false) => anyhow::bail!("give a bead id, --next or --project"),
    }
}

/// `--worktree` gives `Some(true)`, `--no-worktree` gives `Some(false)`, no
/// flag gives `None` (the setting `agent.worktree` decides). The last flag
/// wins.
fn worktree_choice(worktree: bool, no_worktree: bool) -> Option<bool> {
    match (worktree, no_worktree) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::path::Path;

    /// Checks that the command `text` of a message exists with each option
    /// that the text gives. A value such as `<bead>` stands for a real one,
    /// and the text can leave a required argument out.
    pub fn assert_command(text: &str) {
        let words = text.split_whitespace().map(|word| match word {
            "<number>" => "1",
            "<level>" => "low",
            word if word.starts_with('<') => "x",
            word => word,
        });
        if let Err(error) = Cli::try_parse_from(words) {
            let kind = error.kind();
            let missing = clap::error::ErrorKind::MissingRequiredArgument;
            assert_eq!(kind, missing, "{text}: {error}");
        }
    }

    #[test]
    fn the_command_line_definition_is_valid() {
        Cli::command().debug_assert();
    }

    /// The help leads with the five words, and it leaves no command out.
    #[test]
    fn the_top_help_names_each_command_and_each_command_exists() {
        let mut cli = Cli::command();
        let help = cli.render_help().to_string();
        assert_eq!(help.trim(), include_str!("help.txt").trim());
        let words: Vec<&str> = ["bead", "agent", "workflow", "run", "step"]
            .iter()
            .map(|word| {
                let line = help
                    .lines()
                    .find(|line| line.starts_with(&format!("  {word} ")));
                line.unwrap_or_else(|| panic!("no line for {word}"))
            })
            .collect();
        let at = |text: &str| help.find(text).expect("a line");
        assert!(words.is_sorted_by_key(|line| at(line)), "{words:?}");
        assert!(at(words[4]) < at("  start <bead>"));
        let names = |text: &str| {
            let words = text.split(|c: char| !c.is_alphanumeric() && c != '-');
            words.map(str::to_owned).collect::<Vec<_>>()
        };
        let in_help = names(&help);
        let visible = cli.get_subcommands().filter(|sub| !sub.is_hide_set());
        for sub in visible {
            let name = sub.get_name();
            assert!(in_help.iter().any(|word| word == name), "{name}");
        }
        // Each name of the advanced part is a command.
        let advanced = help.split("Advanced commands:").nth(1).expect("the part");
        let advanced = advanced.split("\n\n").next().expect("the lines");
        for line in advanced.lines().filter(|line| line.len() > 17) {
            let list = line[17..].split(" (").next().unwrap_or_default();
            for name in list.split(", ") {
                assert!(cli.find_subcommand(name).is_some(), "{name}");
            }
        }
        for text in [
            "bdm workflow show <name>",
            "bdm run take-over <run>",
            "bdm start <bead> --step <name>",
        ] {
            assert_command(text);
        }
        for action in [
            "answer",
            "approve",
            "pause",
            "resume",
            "retry",
            "recover",
            "take-over",
            "remove",
        ] {
            assert!(in_help.iter().any(|word| word == action), "{action}");
            assert_command(&format!("bdm run {action} <run>"));
        }
    }

    #[test]
    fn global_args_go_before_and_after_the_command() {
        let cli = Cli::parse_from(["bdm", "-C", "/w", "ls", "--json", "--socket", "s"]);
        assert_eq!(cli.dir, Some(PathBuf::from("/w")));
        assert_eq!(cli.socket.as_deref(), Some("s"));
        assert!(matches!(cli.command, Some(Command::Ls { json: true })));
    }

    #[test]
    fn start_takes_a_size() {
        let cli = Cli::parse_from(["bdm", "start", "x-1.2", "--size", "120x40"]);
        match cli.command {
            Some(Command::Start {
                bead,
                size,
                next,
                project,
                another,
                worktree,
                no_worktree,
                agent,
                no_wrapper,
                model,
                effort,
                profile,
                branch,
                no_prompt,
                prompt_file,
                unlock,
                json,
                work,
            }) => {
                assert!(!work.preview && !work.yes);
                assert_eq!(bead.as_deref(), Some("x-1.2"));
                assert_eq!(profile, None);
                assert_eq!(agent, None);
                assert_eq!(model, None);
                assert_eq!(effort, None);
                assert_eq!(branch, None);
                assert_eq!(prompt_file, None);
                assert!(!no_wrapper && !no_prompt && !json && !unlock);
                assert!(!project);
                assert_eq!(
                    size,
                    Some(PaneSize {
                        cols: 120,
                        rows: 40
                    })
                );
                assert!(!next && !another);
                assert_eq!(worktree_choice(worktree, no_worktree), None);
            }
            other => panic!("{other:?}"),
        }
        assert!(Cli::try_parse_from(["bdm", "start", "x", "--size", "0x3"]).is_err());
        let cli = Cli::parse_from(["bdm", "start", "x", "--no-wrapper"]);
        assert!(matches!(
            cli.command,
            Some(Command::Start {
                no_wrapper: true,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["bdm", "start", "--project", "--no-wrapper"]).is_err());
    }

    #[test]
    fn start_takes_a_model_for_each_target() {
        for target in [&["x"][..], &["--next"], &["--project"]] {
            let args = ["bdm", "start", "--model", "a/one", "--agent", "opencode"];
            let cli = Cli::parse_from(args.iter().chain(target));
            assert!(
                matches!(
                    &cli.command,
                    Some(Command::Start { model: Some(model), .. }) if model == "a/one"
                ),
                "{cli:?}"
            );
        }
    }

    #[test]
    fn start_takes_an_effort_for_each_target() {
        for target in [&["x"][..], &["--next"], &["--project"]] {
            let args = ["bdm", "start", "--effort", "high", "--agent", "codex"];
            let cli = Cli::parse_from(args.iter().chain(target));
            assert!(
                matches!(
                    &cli.command,
                    Some(Command::Start { effort: Some(effort), .. }) if effort == "high"
                ),
                "{cli:?}"
            );
        }
    }

    #[test]
    fn a_profile_does_not_go_with_an_agent_a_model_or_an_effort() {
        for target in [&["x"][..], &["--next"], &["--project"]] {
            let args = [&["bdm", "start", "--profile", "quick"], target].concat();
            assert!(
                matches!(
                    Cli::parse_from(&args).command,
                    Some(Command::Start { profile: Some(name), agent: None, .. }) if name == "quick"
                ),
                "{args:?}"
            );
            for flag in ["--agent", "--model", "--effort"] {
                let args = [&args[..], &[flag, "a"]].concat();
                let error = Cli::try_parse_from(&args).expect_err("a conflict");
                assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
            }
        }
    }

    /// Parses a `bdm start` command line into (bead, next, worktree, another).
    fn start(args: &[&str]) -> Result<(Option<String>, bool, Option<bool>, bool), clap::Error> {
        let cli = Cli::try_parse_from(args)?;
        match cli.command {
            Some(Command::Start {
                bead,
                next,
                worktree,
                no_worktree,
                another,
                ..
            }) => Ok((bead, next, worktree_choice(worktree, no_worktree), another)),
            other => panic!("{other:?}"),
        }
    }

    /// Parses a `bdm start` command line into its target and `--another`.
    fn target(args: &[&str]) -> Result<(StartTarget, bool), clap::Error> {
        let cli = Cli::try_parse_from(args)?;
        match cli.command {
            Some(Command::Start {
                bead,
                next,
                project,
                another,
                ..
            }) => Ok((start_target(bead, next, project).unwrap(), another)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn start_project_takes_no_bead_and_no_worktree() {
        assert_eq!(
            target(&["bdm", "start", "--project"]).unwrap(),
            (StartTarget::Project, false)
        );
        assert_eq!(
            target(&["bdm", "start", "--project", "--another"]).unwrap(),
            (StartTarget::Project, true)
        );
        assert_eq!(
            target(&["bdm", "start", "x"]).unwrap(),
            (StartTarget::Bead("x".to_owned()), false)
        );
        assert_eq!(
            target(&["bdm", "start", "--next"]).unwrap(),
            (StartTarget::Next, false)
        );
        for bad in [
            &["bdm", "start", "x", "--project"][..],
            &["bdm", "start", "--project", "--next"],
            &["bdm", "start", "--project", "--worktree"],
            &["bdm", "start", "--project", "--no-worktree"],
        ] {
            assert!(Cli::try_parse_from(bad).is_err(), "{bad:?}");
        }
        assert!(start_target(None, false, false).is_err());
    }

    #[test]
    fn only_a_project_start_and_a_resume_take_unlock() {
        let cli = Cli::parse_from(["bdm", "start", "--project", "--unlock"]);
        let unlocked = matches!(cli.command, Some(Command::Start { unlock: true, .. }));
        assert!(unlocked);
        let cli = Cli::parse_from(["bdm", "resume", "bdm-root-x", "--unlock"]);
        let unlocked = matches!(cli.command, Some(Command::Resume { unlock: true, .. }));
        assert!(unlocked);
        for bad in [&["x", "--unlock"][..], &["--next", "--unlock"]] {
            let args = ["bdm", "start"].iter().chain(bad);
            assert!(Cli::try_parse_from(args).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pull_root_takes_only_a_time_limit() {
        let cli = Cli::parse_from(["bdm", "pull-root"]);
        let default = matches!(cli.command, Some(Command::PullRoot { timeout: 1800 }));
        assert!(default);
        for bad in [&["main"][..], &["--timeout", "0"], &["--", "--rebase"]] {
            let args = ["bdm", "pull-root"].iter().chain(bad);
            assert!(Cli::try_parse_from(args).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn start_takes_worktree_flags_and_another() {
        let x = Some("x".to_owned());
        assert_eq!(
            start(&["bdm", "start", "x", "--worktree"]).unwrap(),
            (x.clone(), false, Some(true), false)
        );
        assert_eq!(
            start(&["bdm", "start", "x", "--no-worktree", "--another"]).unwrap(),
            (x.clone(), false, Some(false), true)
        );
        // The last flag wins.
        assert_eq!(
            start(&["bdm", "start", "x", "--worktree", "--no-worktree"]).unwrap(),
            (x.clone(), false, Some(false), false)
        );
        assert_eq!(
            start(&["bdm", "start", "x", "--no-worktree", "--worktree"]).unwrap(),
            (x, false, Some(true), false)
        );
    }

    #[test]
    fn start_takes_a_branch_and_no_prompt_for_a_bead() {
        for target in ["x", "--next"] {
            let args = ["bdm", "start", target, "--branch", "bug/abc-123"];
            match Cli::parse_from(args.iter().chain(&["--no-prompt"])).command {
                Some(Command::Start {
                    branch, no_prompt, ..
                }) => {
                    assert_eq!(branch.as_deref(), Some("bug/abc-123"));
                    assert!(no_prompt);
                }
                other => panic!("{other:?}"),
            }
        }
        for bad in [
            &["x", "--branch", "bug/a", "--no-worktree"][..],
            &["x", "--no-worktree", "--branch", "bug/a"],
            &["--next", "--branch", "bug/a", "--no-worktree"],
            // The last worktree flag wins.
            &["x", "--worktree", "--no-worktree", "--branch", "bug/a"],
            &["--project", "--branch", "bug/a"],
            &["--project", "--no-prompt"],
            &["x", "--branch", "main"],
            &["x", "--branch", ""],
        ] {
            let args = [&["bdm", "start"], bad].concat();
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?}");
        }
        for good in [
            &["x", "--worktree", "--branch", "bug/a"][..],
            &["x", "--no-worktree", "--worktree", "--branch", "bug/a"],
        ] {
            let args = [&["bdm", "start"], good].concat();
            assert!(Cli::try_parse_from(&args).is_ok(), "{args:?}");
        }
    }

    #[test]
    fn start_next_takes_no_bead() {
        assert_eq!(
            start(&["bdm", "start", "--next", "--worktree"]).unwrap(),
            (None, true, Some(true), false)
        );
        assert!(start(&["bdm", "start"]).is_err());
        assert!(start(&["bdm", "start", "x", "--next"]).is_err());
        assert!(start(&["bdm", "start", "--next", "--another"]).is_err());
    }

    #[test]
    fn start_takes_a_prompt_file_only_with_project() {
        for (file, expected) in [("task.md", "task.md"), ("-", "-")] {
            let args = ["bdm", "start", "--project", "--prompt-file", file];
            match Cli::parse_from(args).command {
                Some(Command::Start {
                    prompt_file: Some(path),
                    project: true,
                    ..
                }) => assert_eq!(path, Path::new(expected)),
                other => panic!("{other:?}"),
            }
        }
        for bad in [
            &["x", "--prompt-file", "task.md"][..],
            &["--next", "--prompt-file", "task.md"],
            &["--prompt-file", "task.md"],
            &["--project", "--prompt-file"],
        ] {
            let args = [&["bdm", "start"], bad].concat();
            let err = Cli::try_parse_from(&args).expect_err("a usage error");
            assert_eq!(err.exit_code(), 2, "{args:?}");
        }
        let mut command = Cli::command();
        let start = command.find_subcommand_mut("start").expect("start");
        let help = start.render_long_help().to_string();
        let limit = beadmux_core::agent::prompt::PROMPT_LIMIT.to_string();
        assert!(help.contains(&format!("{limit} bytes")), "{help}");
    }

    #[test]
    fn start_takes_json_for_each_target() {
        for target in [&["x"][..], &["--next"], &["--project"]] {
            let cli = Cli::parse_from([&["bdm", "start", "--json"], target].concat());
            assert!(
                matches!(cli.command, Some(Command::Start { json: true, .. })),
                "{target:?}"
            );
        }
    }

    #[test]
    fn start_takes_an_agent_id() {
        for args in [
            &["bdm", "start", "x", "--agent", "codex"][..],
            &["bdm", "start", "--next", "--agent", "codex"],
            &["bdm", "start", "--project", "--agent", "codex"],
        ] {
            match Cli::parse_from(args).command {
                Some(Command::Start { agent, .. }) => {
                    assert_eq!(agent.as_deref(), Some("codex"), "{args:?}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn review_takes_a_number_and_the_options_of_start() {
        match Cli::parse_from(["bdm", "review", "7"]).command {
            Some(Command::Review {
                number,
                branch,
                base,
                agent,
                model,
                effort,
                size,
                json,
            }) => {
                assert_eq!(number, Some(7));
                assert_eq!((branch, base), (None, None));
                assert_eq!((agent, model, effort, size), (None, None, None, None));
                assert!(!json);
            }
            other => panic!("{other:?}"),
        }
        let args = [
            "bdm", "review", "12", "--agent", "codex", "--model", "m", "--effort", "high",
            "--size", "100x30", "--json",
        ];
        match Cli::parse_from(args).command {
            Some(Command::Review {
                number,
                agent,
                model,
                effort,
                size,
                json,
                ..
            }) => {
                assert_eq!(number, Some(12));
                assert_eq!(agent.as_deref(), Some("codex"));
                assert_eq!(model.as_deref(), Some("m"));
                assert_eq!(effort.as_deref(), Some("high"));
                assert_eq!(
                    size,
                    Some(PaneSize {
                        cols: 100,
                        rows: 30
                    })
                );
                assert!(json);
            }
            other => panic!("{other:?}"),
        }
        for bad in [
            &["bdm", "review"][..],
            &["bdm", "review", "0"],
            &["bdm", "review", "-1"],
            &["bdm", "review", "#7"],
            &["bdm", "review", "7", "8"],
            &["bdm", "review", "7", "--size", "0x3"],
            &["bdm", "review", "7", "--worktree"],
            &["bdm", "review", "7", "--prompt-file", "task.md"],
            &["bdm", "review", "7", "--branch", "x"],
            &["bdm", "review", "7", "--base", "main"],
            &["bdm", "review", "--base", "main"],
            &["bdm", "review", "--branch"],
            &["bdm", "review", "--branch", "bead/x", "--base"],
        ] {
            let err = Cli::try_parse_from(bad).expect_err("a usage error");
            assert_eq!(err.exit_code(), 2, "{bad:?}");
        }
    }

    #[test]
    fn review_takes_a_branch_and_a_base_without_a_number() {
        let args = [
            "bdm", "review", "--branch", "bead/x-1", "--base", "dev", "--agent", "codex", "--json",
        ];
        match Cli::parse_from(args).command {
            Some(Command::Review {
                number,
                branch,
                base,
                agent,
                json,
                ..
            }) => {
                assert_eq!(number, None);
                assert_eq!(branch.as_deref(), Some("bead/x-1"));
                assert_eq!(base.as_deref(), Some("dev"));
                assert_eq!(agent.as_deref(), Some("codex"));
                assert!(json);
            }
            other => panic!("{other:?}"),
        }
        // A name that starts with `-` goes to the check of bdm, which gives
        // the exit status 1, not to clap.
        for args in [
            &["bdm", "review", "--branch", "-x"][..],
            &["bdm", "review", "--branch=-x"],
        ] {
            match Cli::parse_from(args).command {
                Some(Command::Review { branch, base, .. }) => {
                    assert_eq!(branch.as_deref(), Some("-x"));
                    assert_eq!(base, None);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn wait_takes_a_target_a_time_limit_and_json() {
        match Cli::parse_from(["bdm", "wait", "x-1"]).command {
            Some(Command::Wait {
                target,
                timeout,
                json,
            }) => {
                assert_eq!(target, "x-1");
                assert_eq!(timeout, 1800);
                assert!(!json);
            }
            other => panic!("{other:?}"),
        }
        let args = ["bdm", "wait", "bdm-root-demo-2", "--timeout", "1", "--json"];
        match Cli::parse_from(args).command {
            Some(Command::Wait {
                target,
                timeout,
                json,
            }) => {
                assert_eq!(target, "bdm-root-demo-2");
                assert_eq!(timeout, 1);
                assert!(json);
            }
            other => panic!("{other:?}"),
        }
        for bad in [
            &["bdm", "wait"][..],
            &["bdm", "wait", "x", "--timeout", "-1"],
            &["bdm", "wait", "x", "--timeout", "soon"],
        ] {
            let err = Cli::try_parse_from(bad).expect_err("a usage error");
            assert_eq!(err.exit_code(), 2, "{bad:?}");
        }
        let mut command = Cli::command();
        let wait = command.find_subcommand_mut("wait").expect("wait");
        let help = wait.render_long_help().to_string();
        let settle = beadmux_core::runtime::IDLE_SETTLE.as_secs();
        assert!(
            help.contains(&format!("{settle} seconds of Idle")),
            "{help}"
        );
    }

    #[test]
    fn result_takes_a_target() {
        match Cli::parse_from(["bdm", "result", "bdm-root-demo-2"]).command {
            Some(Command::Result { target }) => assert_eq!(target, "bdm-root-demo-2"),
            other => panic!("{other:?}"),
        }
        let err = Cli::try_parse_from(["bdm", "result"]).expect_err("a usage error");
        assert_eq!(err.exit_code(), 2);
        let mut command = Cli::command();
        let result = command.find_subcommand_mut("result").expect("result");
        let help = result.render_long_help().to_string();
        let limit = result::RESULT_LIMIT.to_string();
        assert!(help.contains(&format!("{limit} bytes")), "{help}");
    }

    #[test]
    fn send_takes_a_target_a_file_and_the_options_of_wait() {
        match Cli::parse_from(["bdm", "send", "bdm-root-demo-2", "--file", "-"]).command {
            Some(Command::Send {
                target,
                file,
                wait,
                timeout,
                json,
            }) => {
                assert_eq!(target, "bdm-root-demo-2");
                assert_eq!(file, Path::new("-"));
                assert!(!wait && !json);
                assert_eq!(timeout, 1800);
            }
            other => panic!("{other:?}"),
        }
        let args = [
            "bdm",
            "send",
            "x-1",
            "--file",
            "answer.md",
            "--wait",
            "--timeout",
            "60",
            "--json",
        ];
        match Cli::parse_from(args).command {
            Some(Command::Send {
                target,
                file,
                wait,
                timeout,
                json,
            }) => {
                assert_eq!(target, "x-1");
                assert_eq!(file, Path::new("answer.md"));
                assert!(wait && json);
                assert_eq!(timeout, 60);
            }
            other => panic!("{other:?}"),
        }
        for bad in [
            &["bdm", "send", "x"][..],
            &["bdm", "send", "--file", "answer.md"],
            &["bdm", "send", "x", "answer.md"],
            &["bdm", "send", "x", "--file"],
            &["bdm", "send", "x", "--file", "a.md", "--json"],
            &["bdm", "send", "x", "--file", "a.md", "--timeout", "5"],
            &[
                "bdm",
                "send",
                "x",
                "--file",
                "a.md",
                "--wait",
                "--timeout",
                "-1",
            ],
        ] {
            let err = Cli::try_parse_from(bad).expect_err("a usage error");
            assert_eq!(err.exit_code(), 2, "{bad:?}");
        }
        let mut command = Cli::command();
        let send = command.find_subcommand_mut("send").expect("send");
        let help = send.render_long_help().to_string();
        let limit = beadmux_core::agent::prompt::SEND_LIMIT.to_string();
        assert!(help.contains(&format!("{limit} bytes")), "{help}");
    }

    #[test]
    fn hook_accepts_any_arguments() {
        let cli = Cli::parse_from(["bdm", "hook", "--event", "Stop", "--status", "idle", "-x"]);
        match cli.command {
            Some(Command::Hook { args }) => assert_eq!(args.len(), 5),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pr_takes_a_target_and_a_base() {
        match Cli::parse_from(["bdm", "pr", "x-1", "--base", "release"]).command {
            Some(Command::Pr { target, base }) => {
                assert_eq!(target, "x-1");
                assert_eq!(base.as_deref(), Some("release"));
            }
            other => panic!("{other:?}"),
        }
        match Cli::parse_from(["bdm", "pr", "bdm-x-1"]).command {
            Some(Command::Pr { base, .. }) => assert_eq!(base, None),
            other => panic!("{other:?}"),
        }
        assert!(Cli::try_parse_from(["bdm", "pr"]).is_err());
    }

    #[test]
    fn prs_takes_json_and_all_and_the_help_names_the_limit() {
        assert!(matches!(
            Cli::parse_from(["bdm", "prs", "--json", "--all"]).command,
            Some(Command::Prs {
                json: true,
                all: true
            })
        ));
        assert!(matches!(
            Cli::parse_from(["bdm", "prs"]).command,
            Some(Command::Prs {
                json: false,
                all: false
            })
        ));
        assert!(Cli::try_parse_from(["bdm", "prs", "x-1"]).is_err());
        let help = Cli::command()
            .find_subcommand("prs")
            .and_then(|prs| prs.get_about())
            .map(ToString::to_string)
            .unwrap_or_default();
        let limit = format!(
            "at most {} pull requests",
            beadmux_core::pr_list::LIST_LIMIT
        );
        assert!(help.contains(&limit), "{help}");
    }

    #[test]
    fn no_command_opens_the_tui() {
        assert!(Cli::parse_from(["bdm"]).command.is_none());
    }

    #[test]
    fn no_sandbox_goes_before_and_after_the_command() {
        assert!(Cli::parse_from(["bdm", "--no-sandbox"]).no_sandbox);
        let cli = Cli::parse_from(["bdm", "start", "x", "--no-sandbox"]);
        assert!(cli.no_sandbox);
        assert!(!Cli::parse_from(["bdm", "start", "x"]).no_sandbox);
    }

    #[test]
    fn agent_exec_takes_a_plan_file() {
        let cli = Cli::parse_from(["bdm", "agent-exec", "--plan", "/d/plan.json"]);
        match cli.command {
            Some(Command::AgentExec { plan }) => assert_eq!(plan, Path::new("/d/plan.json")),
            other => panic!("{other:?}"),
        }
        assert!(Cli::try_parse_from(["bdm", "agent-exec"]).is_err());
    }

    #[test]
    fn heavy_takes_a_command_after_two_dashes() {
        let name = beadmux_core::heavy::HEAVY_COMMAND;
        let cli = Cli::parse_from(["bdm", name, "--", "cargo", "test", "--", "--no-capture"]);
        match cli.command {
            Some(Command::Heavy { command }) => {
                assert_eq!(command, ["cargo", "test", "--", "--no-capture"]);
            }
            other => panic!("{other:?}"),
        }
        assert!(Cli::try_parse_from(["bdm", name]).is_err());
        assert!(Cli::try_parse_from(["bdm", name, "cargo"]).is_err());
    }

    #[test]
    fn run_checks_is_hidden_and_takes_no_command() {
        let name = beadmux_core::agent::launch::RUN_CHECKS_COMMAND;
        let cli = Cli::parse_from(["bdm", name]);
        assert!(matches!(cli.command, Some(Command::RunChecks)));
        assert!(Cli::try_parse_from(["bdm", name, "true"]).is_err());
        let command = <Cli as clap::CommandFactory>::command();
        assert!(
            command
                .find_subcommand(name)
                .is_some_and(clap::Command::is_hide_set)
        );
    }
}
