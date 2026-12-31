//! The launch plan of an agent session: argv, environment, prompt and the
//! hook settings file (ARCHITECTURE 8.3 and 8.4). [`crate::agent::prompt`]
//! renders the prompt.
//!
//! [`LaunchPlan::build`] is pure. [`LaunchPlan::write_files`] writes the
//! settings file, the plugin files and the plan file of `bdm agent-exec`.
//!
//! The agent gets a new agent session id only when its definition has
//! `session_id_args`. A resume fails when the definition has no
//! `resume_args`, or when its `resume_args` need an id that the record does
//! not have.
//!
//! A bead of the type `epic` gets the epic prompt template, other beads get
//! the prompt template ([`prompt_template`]).
//!
//! A project session (an empty bead id) without an owner gets the project
//! system prompt (`agents.<id>.project_system_prompt`, default
//! [`crate::config::PROJECT_SYSTEM_PROMPT`]) with the commands for helper
//! sessions and the rule to start an agent on a bead and not to do the
//! work, at a start and at a resume. `{bdm}` in the text is the absolute
//! path of `bdm`, quoted for `sh`. A helper session in the project
//! root gets no system prompt, because it cannot start sessions. A project
//! session gets no `BEADS_ACTOR`. Its start gets the prompt of the caller
//! ([`LaunchRequest::project_prompt`]) through `prompt_args`, else no
//! prompt. It does not use the configured `args` and `permission_mode`. It
//! gets the `project_permission_mode` of the agent definition, so its
//! permission checks stay on. It never has the sandbox of a bead session.
//!
//! A locked project session ([`LaunchRequest::root_lock`], ARCHITECTURE
//! 8.29) runs in an outer sandbox: the command line of
//! [`RootLock::argv`] comes before the argv of the agent in the pane. The
//! agent gets the `locked_permission_mode` of its definition, a note at the
//! end of its system prompt, also with a custom text and as a helper
//! session, and the rules of the lock in its hook commands.
//!
//! A project session without an owner also gets the plugin `bdm`
//! ([`crate::agent::plugin`]), when the agent definition has
//! `plugin_dir_args`: the plan gives the plugin directory of the session
//! ([`Paths::session_plugin_dir`]), at a start and at a resume. No other
//! session gets a plugin.
//!
//! A helper session has an owner ([`LaunchRequest::owner`], ARCHITECTURE
//! 8.20). The first prompt of its start ends with the result note
//! ([`RESULT_NOTE`]) and the absolute path of its result file
//! ([`Paths::session_result_file`]). This applies to a bead session, a
//! review session and a project session. A start without a prompt and a
//! resume get no note.
//!
//! Each session can have a model ([`LaunchRequest::model`]) and an effort
//! level ([`LaunchRequest::effort`]), also a project session: they do not
//! change the permission checks. A start gets them from [`start_model`] and
//! [`start_effort`], a resume from its record. The model replaces a model
//! in the configured `args`, because an agent can refuse two models.
//!
//! A sandboxed bead session ([`LaunchRequest::sandbox`]) needs the
//! `[sandbox]` table of the agent definition ([`check_sandbox`]). Its
//! settings file also gets the sandbox settings of the definition, with the
//! lists of [`SandboxRules`]. Its argv gets the sandbox `args` and one
//! `config_args` group for each key of the sandbox `config`, after the
//! permission mode, the model and the effort, and before the prompt. The tmux
//! pane runs `bdm agent-exec --plan <file>`, which starts the agent with a
//! reduced environment ([`crate::agent::exec`]). In a workspace in the `bd` server
//! mode, the sandbox must have a rule for the Dolt server
//! ([`check_bd_server`]).
//!
//! A bead session with a wrapper ([`LaunchRequest::wrapper`], setting
//! `agent.wrapper`) always runs through `bdm agent-exec`, also without a
//! sandbox. The pane argv is the wrapper, then `bdm agent-exec --plan
//! <file>`. Inside the wrapper, `agent-exec` and the hook commands run
//! `bdm` from the absolute path [`LaunchRequest::wrapper_bdm`] (setting
//! `agent.wrapper_bdm`, default: the path of `bdm` on the host). `bdm` never
//! finds itself by name on the `PATH`, because the agent can write a file
//! named `bdm` into a directory of the `PATH`, and the agent runs the hook
//! commands outside the sandbox. For the same reason, the path must not be
//! in the working directory or in a write path of the sandbox
//! ([`CoreError::WrapperBdmWritable`]). The bead text is only in the plan
//! file, so no bead text goes through the wrapper. A project session never
//! has a wrapper.
//!
//! Each hook command in the settings file has this form:
//!
//! ```text
//! '<bdm>' hook --event <event> --status <status> [--waiting-tool <tool>]...
//! ```
//!
//! The agent runs the command through `sh`, so every element is quoted for
//! `sh`. The command carries the status, so `bdm hook` needs no
//! configuration. The session name comes from `BDM_SESSION` and the data
//! directory from `BDM_DATA_DIR`. The plan puts both in the environment.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::agent::def::{AgentDef, HookDef, SANDBOX_LIST_PLACEHOLDERS, SandboxDef};
use crate::agent::exec::ExecPlan;
use crate::agent::hook::{HookArgs, HookStatus, SESSION_ENV};
use crate::agent::models::is_valid_model;
use crate::agent::plugin;
use crate::agent::prompt::{
    BeadBrief, ChecksBrief, ReadingBrief, ReviewTarget, clean_line, project_prompt,
    render_branch_review_prompt, render_prompt, render_review_prompt, with_earlier_work_note,
    with_paths_note, with_promotion_note,
};
use crate::agent::root_lock::RootLock;
use crate::agent::sandbox::{BdServer, SandboxRules};
use crate::config::{
    AgentConfig, BRANCH_REVIEW_SYSTEM_PROMPT, CHECKS_PROMPT, CHECKS_SYSTEM_PROMPT,
    COMPLETENESS_NOTE, COMPLETENESS_SYSTEM_PROMPT, DEFAULT_EPIC_PROMPT, HEAVY_NOTE, READING_NOTE,
    READING_SYSTEM_PROMPT, RESULT_NOTE, REVIEW_SYSTEM_PROMPT,
};
use crate::error::{CoreError, Result};
use crate::expected::Permitted;
use crate::fsutil::{atomic_write, remove_optional};
use crate::heavy::HEAVY_COMMAND;
use crate::paths::{
    CHANGE_FILE_NAME, COMPLETENESS_FILE_NAME, CONFIG_DIR_ENV, DATA_DIR_ENV, Paths,
    READING_FILE_NAME,
};
use crate::promote::SessionPromotion;
use crate::session::model::ReadingTask;
use crate::session::model::is_valid_session_name;
use crate::worktree::default_branch;

/// The environment variable that tells `bd` the workspace path.
pub const BEADS_DIR_ENV: &str = "BEADS_DIR";
/// The environment variable that gives the `bd` audit trail actor.
pub const BEADS_ACTOR_ENV: &str = "BEADS_ACTOR";
/// The tmux socket of the `bdm` that started the agent. `bdm` reads it when
/// its command line has no `--socket`.
pub const SOCKET_ENV: &str = "BDM_SOCKET";
/// The `--bd` option of the `bdm` that started the agent. `bdm` reads it when
/// its command line has no `--bd`.
pub const BD_ENV: &str = "BDM_BD";
/// The timeout of one hook command, in seconds.
pub const HOOK_TIMEOUT_SECS: u64 = 10;
/// The hidden subcommand of `bdm` that starts a sandboxed agent.
pub const AGENT_EXEC_COMMAND: &str = "agent-exec";
/// The hidden subcommand of `bdm` that runs the checks of a validation
/// session.
pub const RUN_CHECKS_COMMAND: &str = "run-checks";

/// Start a new agent session, or resume an old one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LaunchMode {
    /// A new session with a new agent session id and the prompt.
    Start,
    /// A resume of the agent session id, without a prompt.
    Resume,
}

/// The model that the operator chose for a start
/// ([`crate::runtime::StartOptions::model`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelChoice {
    /// No model arguments, also when the setting `agents.<id>.model` has a
    /// value. The agent uses its own setting.
    NoFlag,
    /// A model of the agent CLI. `bdm` does not compare it with the model
    /// list, because the CLIs also accept other names.
    Model(String),
}

/// The effort that the operator chose for a start
/// ([`crate::runtime::StartOptions::effort`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffortChoice {
    /// No effort arguments, also when the setting `agents.<id>.effort` has
    /// a value. The agent uses its own setting.
    NoFlag,
    /// One of the `efforts` of the agent definition.
    Level(String),
    /// A level that the model list of the agent CLI gives for the selected
    /// model. The `efforts` of the agent definition do not limit it.
    ModelLevel(String),
}

/// The input of [`LaunchPlan::build`].
#[derive(Debug, Clone, Copy)]
pub struct LaunchRequest<'a> {
    /// The agent definition.
    pub def: &'a AgentDef,
    /// The agent configuration.
    pub config: &'a AgentConfig,
    /// The directories of `bdm`.
    pub paths: &'a Paths,
    /// The bead id. Empty for a project session.
    pub bead_id: &'a str,
    /// The bead data for the prompt. It is untrusted text.
    pub bead: &'a BeadBrief,
    /// The tmux session name.
    pub session_name: &'a str,
    /// The agent session id: a new UUID for a start, the id of the record
    /// for a resume. The agent gets it only when its definition uses
    /// `{uuid}` or `{session_id}`.
    pub agent_session_id: Option<&'a str>,
    /// The project root, where the agent runs.
    pub project_root: &'a Path,
    /// The workspace (`.beads`) path.
    pub workspace: &'a Path,
    /// The absolute path of the `bdm` executable, for the hook commands and
    /// for `{bdm}` in the project system prompt.
    pub bdm_exe: &'a Path,
    /// The tmux socket for the `bdm` commands of the agent ([`SOCKET_ENV`]).
    /// A session with a sandbox or a wrapper does not get it: its commands
    /// cannot use the tmux server.
    pub tmux_socket: Option<&'a str>,
    /// The `bd` program for the `bdm` commands of the agent ([`BD_ENV`]), with
    /// the rule of `tmux_socket`.
    pub bd: Option<&'a str>,
    /// Start or resume.
    pub mode: LaunchMode,
    /// The sandbox rules of a sandboxed bead session. `None`: no sandbox.
    /// A project session ignores them.
    pub sandbox: Option<&'a SandboxRules>,
    /// What a review session reviews (ARCHITECTURE 8.17): a pull request
    /// or a branch. The session gets the review prompt and the review
    /// system prompt of the target. A review session is not a project
    /// session, also without a bead.
    pub review: Option<ReviewTarget<'a>>,
    /// The outer sandbox of a locked project session. `None`: no lock. Other
    /// sessions ignore it.
    pub root_lock: Option<&'a RootLock>,
    /// The command before the pane command (setting `agent.wrapper`).
    /// Empty: no wrapper. A project session ignores it.
    pub wrapper: &'a [String],
    /// The absolute path of `bdm` inside the wrapper (setting
    /// `agent.wrapper_bdm`). `None`: `bdm_exe`.
    pub wrapper_bdm: Option<&'a Path>,
    /// A start without the first prompt: the operator types it. The system
    /// prompt stays.
    pub no_prompt: bool,
    /// The first prompt of a project session, for example the text of
    /// `bdm start --project --prompt-file`. It is not a template
    /// ([`project_prompt`]). `None`: no prompt. A resume, a bead session and
    /// a review session ignore it.
    pub project_prompt: Option<&'a str>,
    /// The branch of the session worktree, for the placeholder `{branch}`
    /// of the prompt. `None` or an empty branch gives `bead/<bead id>`.
    pub branch: Option<&'a str>,
    /// The model: the result of [`start_model`] for a start, the model of
    /// the record for a resume. `None`: no model arguments.
    pub model: Option<&'a str>,
    /// The effort level: the result of [`start_effort`] for a start, the
    /// level of the record for a resume. `None`: no effort arguments.
    pub effort: Option<&'a str>,
    /// The owner of a helper session (ARCHITECTURE 8.20): the name of the
    /// project session that started it. `None`: no owner. The prompt of a
    /// start with an owner ends with the result note ([`RESULT_NOTE`]). A
    /// project session with an owner gets no system prompt.
    pub owner: Option<&'a str>,
    /// The promotion in the record of a bead session (ARCHITECTURE 8.25).
    /// The prompt of a start gets the promotion note
    /// ([`with_promotion_note`]). `None`: no note.
    pub promotion: Option<&'a SessionPromotion>,
    /// The paths that a bead session can change (ARCHITECTURE 8.26). The
    /// prompt of a start gets the paths note ([`with_paths_note`]). `None`:
    /// no note.
    pub permitted: Option<Permitted<'a>>,
}

/// Everything that is necessary to start the agent in tmux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// The agent program and its arguments.
    pub argv: Vec<String>,
    /// What the tmux pane runs, without a shell: `argv`, or `<bdm>
    /// agent-exec --plan <exec_path>` for a sandboxed session. In a locked
    /// project session, the outer sandbox comes before `argv`. With a
    /// wrapper: the wrapper, then `<wrapper_bdm> agent-exec --plan
    /// <exec_path>`.
    pub pane_argv: Vec<String>,
    /// The plan of `bdm agent-exec`. `Some` only for a sandboxed or a
    /// wrapped session.
    pub exec: Option<ExecPlan>,
    /// The path of the plan file of `bdm agent-exec`.
    pub exec_path: PathBuf,
    /// The environment for the tmux session (`new-session -e`).
    pub env: Vec<(String, String)>,
    /// The working directory (`new-session -c`).
    pub workdir: PathBuf,
    /// The content of the settings file.
    pub settings: Value,
    /// The path of the settings file.
    pub settings_path: PathBuf,
    /// The plugin directory. `Some` only for a project session without an
    /// owner, when the agent definition has `plugin_dir_args`.
    pub plugin_dir: Option<PathBuf>,
    /// The rendered prompt. `None` for a resume.
    pub prompt: Option<String>,
    /// The rendered system prompt.
    pub system_prompt: String,
    /// The agent session id that the agent got. `None` when the agent
    /// selects its own session id.
    pub agent_session_id: Option<String>,
}

impl<'a> LaunchRequest<'a> {
    /// The path of `bdm` where the agent runs: inside the wrapper, else on
    /// the host.
    fn agent_bdm(&self) -> &'a Path {
        match self.wrapper_bdm {
            Some(bdm) if !self.wrapper.is_empty() => bdm,
            _ => self.bdm_exe,
        }
    }
}

impl LaunchPlan {
    /// Builds the plan. This function does no I/O.
    pub fn build(req: &LaunchRequest<'_>) -> Result<Self> {
        if !is_valid_session_name(req.session_name) {
            return Err(CoreError::InvalidSessionName(req.session_name.to_string()));
        }
        let launch = &req.def.launch;
        let (session_args, needs_id) = match req.mode {
            LaunchMode::Start => (&launch.session_id_args, launch.takes_session_id()),
            LaunchMode::Resume if !launch.can_resume() => {
                return Err(CoreError::ResumeNotSupported {
                    name: req.session_name.to_string(),
                    agent: req.def.name.clone(),
                });
            }
            LaunchMode::Resume => (&launch.resume_args, launch.resume_needs_session_id()),
        };
        let agent_session_id = match req.mode {
            LaunchMode::Start => req.agent_session_id.filter(|_| needs_id),
            LaunchMode::Resume => req.agent_session_id,
        };
        if needs_id && agent_session_id.is_none() {
            return Err(CoreError::NoAgentSessionId(req.session_name.to_string()));
        }
        let session_id = agent_session_id.unwrap_or_default();
        let settings_path = req.paths.session_settings_file(req.session_name);
        let settings_str = utf8(&settings_path)?;
        let project = req.bead_id.is_empty() && req.review.is_none();
        let sandbox = match req.sandbox.filter(|_| !project) {
            Some(rules) => {
                let def = check_sandbox(req.def, req.config)?;
                let server = rules.bd_server.as_ref();
                let allowed =
                    server.is_some_and(|s| s.allowed(&rules.unix_sockets, rules.local_ports));
                check_bd_server(req.def, server, allowed)?;
                Some((def, rules))
            }
            None => None,
        };
        let bead_id = clean_line(req.bead_id);
        let bead_title = clean_line(&req.bead.title);
        let vars = [("id", bead_id.as_str()), ("title", bead_title.as_str())];
        let root_lock = req.root_lock.filter(|_| project);
        let mut system_prompt = match req.review {
            _ if project && req.owner.is_some() => String::new(),
            _ if project => {
                let bdm = shell_quote(utf8(req.bdm_exe)?);
                expand_placeholders(&req.config.project_system_prompt, &[("bdm", &bdm)])
                    .trim()
                    .to_string()
            }
            Some(ReviewTarget::PullRequest(review)) => {
                let number = review.number.to_string();
                expand_placeholders(REVIEW_SYSTEM_PROMPT, &[("number", &number)])
            }
            Some(ReviewTarget::Branch(review)) => {
                let branch = clean_line(&review.branch);
                expand_placeholders(BRANCH_REVIEW_SYSTEM_PROMPT, &[("branch", &branch)])
            }
            Some(ReviewTarget::Checks(brief)) => {
                let run = run_text(brief);
                expand_placeholders(CHECKS_SYSTEM_PROMPT, &[("run", &run)])
            }
            Some(ReviewTarget::Reading(brief)) => match brief.task {
                ReadingTask::Bead => READING_SYSTEM_PROMPT.to_owned(),
                ReadingTask::Completeness => COMPLETENESS_SYSTEM_PROMPT.to_owned(),
            },
            None => expand_placeholders(&req.config.system_prompt, &vars)
                .trim()
                .to_string(),
        };
        let mut add_note = |note: &str| {
            if !system_prompt.is_empty() {
                system_prompt.push_str("\n\n");
            }
            system_prompt.push_str(note);
        };
        if root_lock.is_some() {
            let bdm = shell_quote(utf8(req.bdm_exe)?);
            add_note(&RootLock::note(&bdm, req.owner.is_some()));
        }
        if let Some(note) = sandbox.and_then(|(_, rules)| rules.packed_refs_note()) {
            add_note(note);
        }
        let prompt = match (req.mode, req.review) {
            _ if req.no_prompt => None,
            (LaunchMode::Start, Some(ReviewTarget::PullRequest(review))) => Some(
                render_review_prompt(&req.config.review_prompt, req.bead_id, review),
            ),
            (LaunchMode::Start, Some(ReviewTarget::Branch(review))) => Some(
                render_branch_review_prompt(&req.config.branch_review_prompt, req.bead_id, review),
            ),
            (LaunchMode::Start, Some(ReviewTarget::Checks(brief))) => {
                Some(checks_prompt(brief, req.agent_bdm())?)
            }
            (LaunchMode::Start, Some(ReviewTarget::Reading(brief))) => {
                let dir = req.paths.session_result_dir(req.session_name);
                Some(reading_prompt(brief, &dir)?)
            }
            (LaunchMode::Start, None) if !project => {
                let template = prompt_template(req.def, req.config, req.bead);
                let branch = match req.branch.filter(|branch| !branch.is_empty()) {
                    Some(branch) => branch.to_owned(),
                    None => default_branch(req.bead_id),
                };
                let prompt = render_prompt(template, req.bead_id, &branch, req.bead);
                let prompt = match req.bead.earlier_work {
                    true => with_earlier_work_note(&prompt),
                    false => prompt,
                };
                let prompt = match &req.bead.note {
                    Some(note) => format!("{}\n\n{}", prompt.trim_end(), note.trim_end()),
                    None => prompt,
                };
                let prompt = match req.promotion {
                    Some(promotion) => with_promotion_note(&prompt, &branch, promotion),
                    None => prompt,
                };
                Some(match req.permitted {
                    Some(permitted) => with_paths_note(&prompt, permitted),
                    None => prompt,
                })
            }
            (LaunchMode::Start, None) => req.project_prompt.map(project_prompt),
            (LaunchMode::Resume, _) => None,
        };
        // The result of a validation session is the file of the checks, not
        // a text of the model. A reader session has its own result note.
        let reading = matches!(req.review, Some(ReviewTarget::Reading(_)));
        let checks = reading || matches!(req.review, Some(ReviewTarget::Checks(_)));
        let prompt = match prompt {
            Some(prompt) if !project && !checks => Some(with_heavy_note(&prompt, req.agent_bdm())?),
            prompt => prompt,
        };
        let prompt = match prompt {
            Some(prompt) if req.owner.is_some() && !checks => {
                let file = req.paths.session_result_file(req.session_name);
                Some(with_result_note(&prompt, &file)?)
            }
            prompt => prompt,
        };

        let command = req.config.command.as_deref().unwrap_or(&req.def.command);
        let mut argv = vec![command.to_string()];
        // The configured arguments can turn off the permission checks.
        if !project {
            match req.model {
                Some(_) if launch.takes_model() => {
                    argv.extend(launch.args_without_model(&req.config.args));
                }
                _ => argv.extend(req.config.args.iter().cloned()),
            }
        }
        push_expanded(
            &mut argv,
            session_args,
            &[("uuid", session_id), ("session_id", session_id)],
        );
        push_expanded(&mut argv, &launch.settings_args, &[("path", settings_str)]);
        if !system_prompt.is_empty() {
            let text_toml = toml_string(&system_prompt);
            push_expanded(
                &mut argv,
                &launch.system_prompt_args,
                &[("text", &system_prompt), ("text_toml", &text_toml)],
            );
        }
        let plugin_dir = (project && req.owner.is_none() && !launch.plugin_dir_args.is_empty())
            .then(|| req.paths.session_plugin_dir(req.session_name));
        if let Some(dir) = &plugin_dir {
            push_expanded(&mut argv, &launch.plugin_dir_args, &[("path", utf8(dir)?)]);
        }
        let permission_mode = match &launch.locked_permission_mode {
            Some(_) if root_lock.is_some() => &launch.locked_permission_mode,
            _ if project => &launch.project_permission_mode,
            _ => &req.config.permission_mode,
        };
        if let Some(mode) = permission_mode {
            push_expanded(&mut argv, &launch.permission_mode_args, &[("mode", mode)]);
        }
        if let Some(model) = req.model {
            push_expanded(&mut argv, &launch.model_args, &[("model", model)]);
        }
        if let Some(effort) = req.effort {
            push_expanded(&mut argv, &launch.effort_args, &[("effort", effort)]);
        }
        if let Some((def, rules)) = sandbox {
            argv.extend(def.args.iter().cloned());
            for (key, value) in &def.config {
                let value = inline_toml(&req.def.id, key, &expand_lists(value, rules))?;
                push_expanded(
                    &mut argv,
                    &def.config_args,
                    &[("key", key), ("value", &value)],
                );
            }
        }
        if let Some(prompt) = &prompt {
            push_expanded(&mut argv, &launch.prompt_args, &[("prompt", prompt)]);
        }

        // The directories go to the agent, so that `bdm hook` writes to the
        // data directory of this `bdm` and does not need the home directory.
        let mut env = vec![
            (SESSION_ENV.to_string(), req.session_name.to_string()),
            (
                CONFIG_DIR_ENV.to_string(),
                utf8(req.paths.config_dir())?.to_string(),
            ),
            (
                DATA_DIR_ENV.to_string(),
                utf8(req.paths.data_dir())?.to_string(),
            ),
        ];
        // A reader session has no access to the workspace.
        if !reading {
            env.push((BEADS_DIR_ENV.to_string(), utf8(req.workspace)?.to_string()));
        }
        if let Some(actor) = req.config.actor.as_ref().filter(|_| !project) {
            // A review without a bead has the id `pr<number>`, a branch
            // review without a bead the id `review`.
            let id = match req.review {
                _ if !bead_id.is_empty() => bead_id.clone(),
                Some(ReviewTarget::PullRequest(review)) => format!("pr{}", review.number),
                Some(ReviewTarget::Branch(_)) => "review".to_owned(),
                Some(ReviewTarget::Checks(_)) => "checks".to_owned(),
                Some(ReviewTarget::Reading(_)) => "read".to_owned(),
                None => bead_id.clone(),
            };
            let actor = expand_placeholders(
                actor,
                &[
                    ("id", &id),
                    ("agent", &req.def.id),
                    ("session", req.session_name),
                ],
            );
            env.push((BEADS_ACTOR_ENV.to_string(), actor));
        }

        let wrapped = !project && !req.wrapper.is_empty();
        if sandbox.is_none() && !wrapped {
            for (name, value) in [(SOCKET_ENV, req.tmux_socket), (BD_ENV, req.bd)] {
                env.extend(value.map(|value| (name.to_owned(), value.to_owned())));
            }
        }
        let bdm_exe = if wrapped {
            let bdm = req.agent_bdm();
            check_wrapper_bdm(bdm, req.project_root, sandbox.map(|(_, rules)| rules))?;
            bdm
        } else {
            req.bdm_exe
        };
        let mut settings = hook_settings(req.def, bdm_exe, root_lock)?;
        let exec_path = req.paths.session_plan_file(req.session_name);
        let mut pass = Vec::new();
        if let Some((def, rules)) = sandbox {
            if let Value::Object(map) = &mut settings {
                map.extend(sandbox_settings(def, rules));
            }
            env.extend(rules.vars.iter().cloned());
            pass.clone_from(&rules.env);
        }
        // Without a sandbox, a wrapped agent gets the `sandbox.env` names of
        // its definition, for example the API key of the agent.
        if let Some(def) = sandbox.map(|(def, _)| def).or(req.def.sandbox.as_ref()) {
            for name in &def.env {
                if !pass.contains(name) {
                    pass.push(name.clone());
                }
            }
        }
        let (pane_argv, exec) = if sandbox.is_some() || wrapped {
            let mut pane_argv = if wrapped {
                req.wrapper.to_vec()
            } else {
                Vec::new()
            };
            pane_argv.extend([
                utf8(bdm_exe)?.to_owned(),
                AGENT_EXEC_COMMAND.to_owned(),
                "--plan".to_owned(),
                utf8(&exec_path)?.to_owned(),
            ]);
            let exec = ExecPlan {
                argv: argv.clone(),
                env: env.clone(),
                pass,
            };
            (pane_argv, Some(exec))
        } else {
            let mut pane_argv = root_lock
                .map(RootLock::argv)
                .transpose()?
                .unwrap_or_default();
            pane_argv.extend(argv.iter().cloned());
            (pane_argv, None)
        };

        Ok(Self {
            argv,
            pane_argv,
            exec,
            exec_path,
            env,
            workdir: req.project_root.to_path_buf(),
            settings,
            settings_path,
            plugin_dir,
            prompt,
            system_prompt,
            agent_session_id: agent_session_id.map(str::to_owned),
        })
    }

    /// The sandbox that this plan forces on each shell command of the agent:
    /// `Seatbelt` or `bubblewrap`. `Err` gives the reason when the plan
    /// forces none.
    ///
    /// The function reads the arguments and the settings that the agent
    /// really gets, not the setting `agent.sandbox`. It knows the two
    /// sandboxes that `bdm` can judge: the settings of Claude Code and a
    /// permission profile of Codex. A `[sandbox]` table of another form gives
    /// an error, because `bdm` cannot tell what it does.
    pub fn enforced_sandbox(&self) -> std::result::Result<&'static str, String> {
        let exec = self
            .exec
            .as_ref()
            .ok_or("the session does not start in a sandbox")?;
        // The prompt comes after `--`.
        let args: Vec<&str> = exec
            .argv
            .iter()
            .map(String::as_str)
            .take_while(|arg| *arg != "--")
            .collect();
        if let Some(arg) = args.iter().find(|arg| leaves_sandbox(arg)) {
            return Err(format!("the argument {arg} turns the sandbox off"));
        }
        let settings_path = utf8(&self.settings_path).map_err(|err| err.to_string())?;
        let has_settings = args.contains(&settings_path);
        if !(has_settings && claude_sandbox(&self.settings) || codex_sandbox(&args)) {
            return Err("its definition has no sandbox that bdm can verify".to_owned());
        }
        Ok(if cfg!(target_os = "macos") {
            "Seatbelt"
        } else {
            "bubblewrap"
        })
    }

    /// Writes the settings file, the plugin files of a project session, and
    /// the plan file of a sandboxed or a wrapped session, atomically. It creates the parent directories. Without a sandbox, it
    /// deletes an old plan file.
    pub fn write_files(&self) -> Result<()> {
        let mut bytes =
            serde_json::to_vec_pretty(&self.settings).map_err(|source| CoreError::Json {
                path: self.settings_path.clone(),
                source,
            })?;
        bytes.push(b'\n');
        atomic_write(&self.settings_path, &bytes)?;
        if let Some(dir) = &self.plugin_dir {
            plugin::write(dir)?;
        }
        match &self.exec {
            Some(exec) => exec.write(&self.exec_path),
            None => remove_optional(&self.exec_path),
        }
    }
}

/// The model of a start: the model of `choice`, or the setting
/// `agents.<id>.model` when `choice` is `None`. `Ok(None)` gives no model
/// arguments. An empty model, a model that starts with `-`, and a model for
/// an agent without `model_args` give [`CoreError::InvalidModel`].
pub fn start_model(
    def: &AgentDef,
    config: &AgentConfig,
    choice: Option<&ModelChoice>,
) -> Result<Option<String>> {
    let (model, given) = match (choice, &config.model) {
        (Some(ModelChoice::NoFlag), _) | (None, None) => return Ok(None),
        (Some(ModelChoice::Model(model)), _) => (model, format!("the model {model:?}")),
        (None, Some(model)) => (model, format!("agents.{}.model = {model:?}", def.id)),
    };
    let reason = if !def.launch.takes_model() {
        format!("the {} agent has no model choice", def.name)
    } else if !is_valid_model(model) {
        "a model cannot be empty or start with -".to_owned()
    } else {
        return Ok(Some(model.clone()));
    };
    Err(CoreError::InvalidModel { given, reason })
}

/// The effort level of a start: the level of `choice`, or the setting
/// `agents.<id>.effort` when `choice` is `None`. `Ok(None)` gives no effort
/// arguments. A level that is not in the `efforts` of the definition gives
/// [`CoreError::InvalidEffort`].
pub fn start_effort(
    def: &AgentDef,
    config: &AgentConfig,
    choice: Option<&EffortChoice>,
) -> Result<Option<String>> {
    let (level, given) = match (choice, &config.effort) {
        (Some(EffortChoice::NoFlag), _) | (None, None) => return Ok(None),
        (Some(EffortChoice::ModelLevel(level)), _) => return Ok(Some(level.clone())),
        (Some(EffortChoice::Level(level)), _) => (level, format!("the effort {level:?}")),
        (None, Some(level)) => (level, format!("agents.{}.effort = {level:?}", def.id)),
    };
    if !def.launch.efforts.contains(level) {
        return Err(CoreError::InvalidEffort {
            given,
            agent: def.name.clone(),
            levels: def.launch.efforts.clone(),
        });
    }
    Ok(Some(level.clone()))
}

/// Checks that the agent can start in its sandbox: its definition has a
/// `[sandbox]` table ([`CoreError::NoSandbox`]), and the configured `args`
/// and `permission_mode` do not turn off or widen the sandbox
/// ([`CoreError::SandboxRefused`]). Returns the `[sandbox]` table.
pub fn check_sandbox<'a>(def: &'a AgentDef, config: &AgentConfig) -> Result<&'a SandboxDef> {
    let sandbox = def.sandbox.as_ref().ok_or_else(|| CoreError::NoSandbox {
        agent: def.name.clone(),
    })?;
    match sandbox.refused(&config.args, config.permission_mode.as_deref()) {
        Some((key, value)) => Err(CoreError::SandboxRefused {
            key: format!("agents.{}.{key}", def.id),
            value: value.to_owned(),
        }),
        None => Ok(sandbox),
    }
}

/// Checks before a start that the agent can run the checks of a deliver run:
/// its launch plan must force a sandbox ([`LaunchPlan::enforced_sandbox`]).
/// `sandbox` is the setting `agent.sandbox`. The start examines its real
/// plan again.
pub fn check_validation(def: &AgentDef, config: &AgentConfig, sandbox: bool) -> Result<()> {
    let refused = |reason: String| CoreError::ValidationSandbox {
        agent: def.id.clone(),
        reason,
    };
    if !sandbox {
        let reason = "the sandbox is off (agent.sandbox = false or --no-sandbox)";
        return Err(refused(reason.to_owned()));
    }
    match check_sandbox(def, config) {
        Ok(_) => {}
        Err(CoreError::NoSandbox { .. }) => {
            return Err(refused("its definition has no sandbox".to_owned()));
        }
        Err(CoreError::SandboxRefused { key, value }) => {
            let reason = format!("{key} = {value:?} turns off or widens its sandbox");
            return Err(refused(reason));
        }
        Err(err) => return Err(err),
    }
    let brief = ChecksBrief {
        run: String::new(),
        head_oid: String::new(),
        checks: Vec::new(),
        voyage: false,
    };
    let root = Path::new("/");
    let plan = LaunchPlan::build(&LaunchRequest {
        def,
        config,
        paths: &Paths::new(root, root),
        bead_id: "",
        bead: &BeadBrief::default(),
        session_name: "bdm-checks",
        agent_session_id: Some("checks"),
        project_root: root,
        workspace: root,
        bdm_exe: root,
        tmux_socket: None,
        bd: None,
        mode: LaunchMode::Start,
        sandbox: Some(&SandboxRules::default()),
        root_lock: None,
        review: Some(ReviewTarget::Checks(&brief)),
        wrapper: &[],
        wrapper_bdm: None,
        no_prompt: false,
        project_prompt: None,
        branch: None,
        model: None,
        effort: None,
        owner: None,
        promotion: None,
        permitted: None,
    })?;
    plan.enforced_sandbox().map(|_| ()).map_err(refused)
}

/// True for an argument that turns the sandbox of Claude Code or of Codex
/// off. The definition of the operator can miss it in `refused_args`.
fn leaves_sandbox(arg: &str) -> bool {
    const FLAGS: [&str; 6] = [
        "--dangerously-skip-permissions",
        "--allow-dangerously-skip-permissions",
        "--dangerously-bypass-approvals-and-sandbox",
        "--yolo",
        "--sandbox",
        "-s",
    ];
    let (flag, value) = arg.split_once('=').unwrap_or((arg, arg));
    FLAGS.contains(&flag)
        || flag == "sandbox_mode"
        || ["bypassPermissions", "danger-full-access"].contains(&value.trim_matches('"'))
}

/// True for settings of Claude Code that run each command in its sandbox,
/// without a way out.
fn claude_sandbox(settings: &Value) -> bool {
    let sandbox = &settings["sandbox"];
    let excluded = sandbox["excludedCommands"].as_array();
    sandbox["enabled"] == true
        && sandbox["failIfUnavailable"] == true
        && sandbox["allowUnsandboxedCommands"] == false
        && excluded.is_none_or(Vec::is_empty)
}

/// True for arguments of Codex that select a permission profile with a
/// read-only file system, without a question to leave it.
fn codex_sandbox(args: &[&str]) -> bool {
    let value = |key: &str| -> Option<toml::Value> {
        let texts = args.windows(2).filter(|pair| pair[0] == "-c");
        let found = texts.map(|pair| pair[1]).rfind(|text| {
            let name = text.split_once('=').map(|(name, _)| name.trim());
            name == Some(key)
        })?;
        toml::from_str::<toml::Table>(found).ok()?.remove(key)
    };
    let Some(name) = value("default_permissions") else {
        return false;
    };
    let profiles = value("permissions");
    let profile = profiles
        .as_ref()
        .zip(name.as_str())
        .and_then(|(profiles, name)| profiles.get(name));
    let Some(profile) = profile else {
        return false;
    };
    let root = profile
        .get("filesystem")
        .and_then(|files| files.get(":root"));
    let asks = args
        .windows(2)
        .filter(|pair| pair[0] == "--ask-for-approval")
        .all(|pair| pair[1] == "never");
    root.and_then(toml::Value::as_str) == Some("read")
        && asks
        && args.contains(&"--ask-for-approval")
}

/// Checks that the sandbox of the agent can reach the Dolt server of a
/// workspace in the `bd` server mode ([`CoreError::SandboxBdServer`]).
/// `allowed` is [`BdServer::allowed`] for the global settings. An agent
/// without a sandbox passes.
pub fn check_bd_server(def: &AgentDef, server: Option<&BdServer>, allowed: bool) -> Result<()> {
    check_bd_server_on(def, server, allowed, std::env::consts::OS)
}

fn check_bd_server_on(
    def: &AgentDef,
    server: Option<&BdServer>,
    allowed: bool,
    os: &str,
) -> Result<()> {
    let (Some(sandbox), Some(server)) = (def.sandbox.as_ref(), server) else {
        return Ok(());
    };
    let supports = |systems: &[String]| systems.iter().any(|s| s == os);
    let sockets = supports(&sandbox.unix_socket_systems);
    let ports = supports(&sandbox.local_port_systems);
    let name = &def.name;
    let mut ways = vec!["Start with --no-sandbox"];
    let reason = match server {
        BdServer::Socket(_) if sockets && allowed => return Ok(()),
        BdServer::Socket(_) if sockets => {
            ways.push("add the socket to agent.sandbox_sockets in the global configuration file");
            format!("the sandbox of {name} allows only the Unix sockets of agent.sandbox_sockets")
        }
        BdServer::Socket(_) => {
            format!("the sandbox of {name} on {os} cannot allow one Unix socket")
        }
        BdServer::Port { .. } if !server.is_local_port() => format!(
            "the sandbox of {name} blocks the connection to a Dolt server on another machine"
        ),
        BdServer::Port { .. } if ports && allowed => return Ok(()),
        BdServer::Port { .. } => {
            if sockets {
                ways.push("start the Dolt server on a Unix socket of agent.sandbox_sockets");
            }
            if ports {
                ways.push("set agent.sandbox_local_ports = true in the global configuration file");
                format!(
                    "the sandbox of {name} can connect to a local port only when it can connect \
                     to all local ports"
                )
            } else {
                format!("the sandbox of {name} on {os} cannot connect to a local port")
            }
        }
    };
    let hint = match ways.split_last() {
        Some((last, first)) if !first.is_empty() => format!("{}, or {last}.", first.join(", ")),
        _ => format!("{}.", ways.join("")),
    };
    Err(CoreError::SandboxBdServer {
        server: server.to_string(),
        reason,
        hint,
    })
}

/// The sandbox settings of the agent definition, with each list placeholder
/// replaced by its list. With `rules.local_ports`, the
/// `local_port_settings` merge into them.
fn sandbox_settings(def: &SandboxDef, rules: &SandboxRules) -> Map<String, Value> {
    let mut settings: Map<String, Value> = def
        .settings
        .iter()
        .map(|(key, value)| (key.clone(), expand_lists(value, rules)))
        .collect();
    if rules.local_ports {
        for (key, value) in &def.local_port_settings {
            merge_value(
                settings.entry(key.clone()).or_insert(Value::Null),
                expand_lists(value, rules),
            );
        }
    }
    settings
}

/// Merges `add` into `target`: tables merge key by key, other values
/// replace.
fn merge_value(target: &mut Value, add: Value) {
    match (target, add) {
        (Value::Object(target), Value::Object(add)) => {
            for (key, value) in add {
                merge_value(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, add) => *target = add,
    }
}

/// Expands the list placeholders: an array element to the elements of its
/// list, a table key to one key for each element. When two keys are equal,
/// a literal key wins, then the first placeholder of
/// [`SANDBOX_LIST_PLACEHOLDERS`].
fn expand_lists(value: &Value, rules: &SandboxRules) -> Value {
    match value {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str().and_then(|text| rules.list(text)) {
                    Some(list) => out.extend(list.iter().cloned().map(Value::String)),
                    None => out.push(expand_lists(item, rules)),
                }
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out: Map<String, Value> = map
                .iter()
                .filter(|(key, _)| rules.list(key).is_none())
                .map(|(key, item)| (key.clone(), expand_lists(item, rules)))
                .collect();
            for placeholder in SANDBOX_LIST_PLACEHOLDERS {
                let (Some(item), Some(list)) = (map.get(placeholder), rules.list(placeholder))
                else {
                    continue;
                };
                let item = expand_lists(item, rules);
                for name in list {
                    out.entry(name.clone()).or_insert_with(|| item.clone());
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// One value of `[sandbox.config]` as one inline TOML value.
fn inline_toml(agent: &str, key: &str, value: &Value) -> Result<String> {
    use serde::Serialize as _;
    let mut out = String::new();
    value
        .serialize(toml::ser::ValueSerializer::new(&mut out))
        .map_err(|err| CoreError::InvalidAgentDef {
            id: agent.to_owned(),
            reason: format!("sandbox.config.{key} is not a TOML value: {err}"),
        })?;
    Ok(out)
}

/// The prompt template for a bead. An epic gets `agents.<id>.epic_prompt`,
/// else the `epic_prompt` of the agent definition, else
/// [`DEFAULT_EPIC_PROMPT`]. Other beads get `agents.<id>.prompt`.
pub fn prompt_template<'a>(
    def: &'a AgentDef,
    config: &'a AgentConfig,
    bead: &BeadBrief,
) -> &'a str {
    if !bead.is_epic() {
        return &config.prompt;
    }
    config
        .epic_prompt
        .as_deref()
        .or(def.epic_prompt.as_deref())
        .unwrap_or(DEFAULT_EPIC_PROMPT)
}

/// The first prompt of a validation session. `bdm` is the path of `bdm`
/// where the agent runs.
fn checks_prompt(brief: &ChecksBrief, bdm: &Path) -> Result<String> {
    let command = format!("{} {RUN_CHECKS_COMMAND}", shell_quote(utf8(bdm)?));
    let change = match brief.voyage {
        true => format!("the change of {}", run_text(brief)),
        false => format!("the combined change of {}", run_text(brief)),
    };
    let vars = [
        ("change", change.as_str()),
        ("commit", brief.head_oid.as_str()),
        ("command", command.as_str()),
    ];
    Ok(expand_placeholders(CHECKS_PROMPT, &vars))
}

fn run_text(brief: &ChecksBrief) -> String {
    let kind = if brief.voyage {
        "voyage"
    } else {
        "delegated run"
    };
    format!("the {kind} {}", brief.run)
}

/// The prompt of a reader session: its task, then the note about the result
/// file in `dir`. The bead text in the task expands no placeholder.
fn reading_prompt(brief: &ReadingBrief, dir: &Path) -> Result<String> {
    let (file, note) = match brief.task {
        ReadingTask::Bead => (READING_FILE_NAME, READING_NOTE),
        ReadingTask::Completeness => (COMPLETENESS_FILE_NAME, COMPLETENESS_NOTE),
    };
    let path = shell_quote(utf8(&dir.join(file))?);
    let change = shell_quote(utf8(&dir.join(CHANGE_FILE_NAME))?);
    let operation = brief.operation.to_string();
    let vars = [
        ("path", path.as_str()),
        ("change", change.as_str()),
        ("operation", operation.as_str()),
    ];
    let note = expand_placeholders(note, &vars);
    Ok(project_prompt(&format!(
        "{}\n\n{note}",
        brief.prompt.trim_end()
    )))
}

/// `prompt` with the note about the slot for heavy commands at its end, after
/// an empty line. `bdm` is the path of `bdm` where the agent runs.
fn with_heavy_note(prompt: &str, bdm: &Path) -> Result<String> {
    let command = format!("{} {HEAVY_COMMAND}", shell_quote(utf8(bdm)?));
    let note = expand_placeholders(HEAVY_NOTE, &[("command", &command)]);
    Ok(format!("{}\n\n{note}", prompt.trim_end()))
}

/// `prompt` with the result note of a helper session at its end, after an
/// empty line. `result_file` is the absolute path of the result file. The
/// note gives it quoted for `sh`, because the data directory of macOS has a
/// space.
fn with_result_note(prompt: &str, result_file: &Path) -> Result<String> {
    let path = shell_quote(utf8(result_file)?);
    let note = expand_placeholders(RESULT_NOTE, &[("path", &path)]);
    Ok(format!("{}\n\n{note}", prompt.trim_end()))
}

/// The settings JSON with one matcher group per `[[hooks]]` entry:
/// `{ "hooks": { "<event>": [ { "matcher": "...", "hooks": [ { "type":
/// "command", "command": "...", "timeout": 10 } ] } ] } }`. `lock` is the
/// lock of a locked project session.
pub fn hook_settings(def: &AgentDef, bdm_exe: &Path, lock: Option<&RootLock>) -> Result<Value> {
    let exe = utf8(bdm_exe)?;
    let mut events = Map::new();
    for hook in &def.hooks {
        if hook.locked_only && lock.is_none() {
            continue;
        }
        let mut group = Map::new();
        if let Some(matcher) = hook.matcher.as_deref().filter(|m| !m.is_empty()) {
            group.insert("matcher".to_string(), Value::String(matcher.to_string()));
        }
        group.insert(
            "hooks".to_string(),
            json!([{
                "type": "command",
                "command": hook_command(exe, hook, lock)?,
                "timeout": HOOK_TIMEOUT_SECS,
            }]),
        );
        if let Value::Array(groups) = events
            .entry(hook.event.clone())
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            groups.push(Value::Object(group));
        }
    }
    Ok(json!({ "hooks": events }))
}

/// The shell command of one hook entry. `waiting_tools` go on the command
/// line only when they can change the status. The paths of `lock` go on the
/// command line of a hook that can give an answer about it.
pub fn hook_command(bdm_exe: &str, hook: &HookDef, lock: Option<&RootLock>) -> Result<String> {
    let waiting_tools = if hook.status == HookStatus::Waiting {
        Vec::new()
    } else {
        hook.waiting_tools.clone()
    };
    let mut args = HookArgs {
        event: Some(hook.event.clone()),
        status: Some(hook.status),
        waiting_tools,
        ..HookArgs::default()
    };
    if let Some(lock) = lock.filter(|_| hook.locked_only || !hook.edit_tools.is_empty()) {
        args.edit_tools.clone_from(&hook.edit_tools);
        args.locked_root = Some(utf8(&lock.root)?.to_owned());
        for path in &lock.writable {
            args.writable.push(utf8(path)?.to_owned());
        }
    }
    let mut command = shell_quote(bdm_exe);
    command.push_str(" hook");
    for arg in args.to_args() {
        command.push(' ');
        command.push_str(&shell_quote(&arg));
    }
    Ok(command)
}

/// Quotes one word for `sh`. A word of safe characters stays as it is.
/// Other words go in single quotes, and each `'` becomes `'\''`.
pub fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./:@%+,".contains(&b));
    if safe {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// The text as a TOML basic string, with quotes. Codex reads the value of
/// `-c key=value` as TOML, so this form keeps the text one string value.
pub fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Replaces each `{name}` of `vars` in one pass. Other text, and a value
/// that contains a placeholder, stays as it is.
pub fn expand_placeholders(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let value = after.find('}').and_then(|end| {
            let name = &after[..end];
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value, end))
        });
        match value {
            Some((value, end)) => {
                out.push_str(value);
                rest = &after[end + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn push_expanded(argv: &mut Vec<String>, args: &[String], vars: &[(&str, &str)]) {
    argv.extend(args.iter().map(|arg| expand_placeholders(arg, vars)));
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| CoreError::NonUtf8Path(path.to_path_buf()))
}

/// Refuses a `bdm` of a wrapper that is not absolute, or that the agent
/// can write: a path in the working directory or in a write path of the
/// sandbox. The hook commands run this file outside the sandbox.
fn check_wrapper_bdm(bdm: &Path, workdir: &Path, rules: Option<&SandboxRules>) -> Result<()> {
    if !bdm.is_absolute() {
        return Err(CoreError::InvalidConfig {
            path: PathBuf::new(),
            key: "agent.wrapper_bdm".to_owned(),
            reason: format!("{} is not an absolute path", bdm.display()),
        });
    }
    let mut dirs = vec![workdir];
    if let Some(rules) = rules {
        dirs.push(Path::new(&rules.workdir));
        dirs.extend(rules.write.iter().map(Path::new));
    }
    match dirs.into_iter().find(|dir| bdm.starts_with(dir)) {
        Some(dir) => Err(CoreError::WrapperBdmWritable {
            path: bdm.to_path_buf(),
            dir: dir.to_path_buf(),
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::hook::HookArgs;
    use crate::agent::prompt::{BeadContent, PROMPT_LIMIT, ReviewBrief};
    use crate::agent::root_lock::LockProgram;
    use crate::config::{
        Config, ConfigOverrides, ConfigSource, DEFAULT_PROMPT, DEFAULT_SYSTEM_PROMPT,
        PROJECT_SYSTEM_PROMPT,
    };
    use crate::session::model::BranchReview;

    const UUID: &str = "5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10";

    fn claude() -> AgentDef {
        AgentDef::builtin("claude").unwrap().unwrap()
    }

    fn plan(def: &AgentDef, config: &AgentConfig, mode: LaunchMode) -> LaunchPlan {
        let paths = Paths::new("/cfg", "/data");
        LaunchPlan::build(&LaunchRequest {
            def,
            config,
            paths: &paths,
            bead_id: "bdtest-hkd.2",
            bead: &BeadBrief::title_only("Session store"),
            session_name: "bdm-bdtest-hkd_2",
            agent_session_id: Some(UUID),
            project_root: Path::new("/repo"),
            workspace: Path::new("/repo/.beads"),
            bdm_exe: Path::new("/usr/local/bin/bdm"),
            tmux_socket: None,
            bd: None,
            mode,
            sandbox: None,
            root_lock: None,
            review: None,
            wrapper: &[],
            wrapper_bdm: None,
            no_prompt: false,
            project_prompt: None,
            branch: None,
            model: None,
            effort: None,
            owner: None,
            promotion: None,
            permitted: None,
        })
        .unwrap()
    }

    fn system_prompt() -> String {
        DEFAULT_SYSTEM_PROMPT.replace("{id}", "bdtest-hkd.2")
    }

    /// The system prompt of a project session without an owner, with the
    /// `bdm` of [`request`].
    fn project_system_prompt() -> String {
        PROJECT_SYSTEM_PROMPT.replace("{bdm}", "/usr/local/bin/bdm")
    }

    /// `prompt` with the note about heavy commands, with the `bdm` of
    /// [`request`].
    fn noted(prompt: &str) -> String {
        with_heavy_note(prompt, Path::new("/usr/local/bin/bdm")).unwrap()
    }

    #[test]
    fn the_note_about_heavy_commands_names_the_program_and_the_exit_code() {
        let note = with_heavy_note("Do it.\n", Path::new("/vm/it's/bdm")).unwrap();
        let command = "`'/vm/it'\\''s/bdm' heavy -- <command>`";
        assert!(note.starts_with("Do it.\n\nHeavy commands: "), "{note}");
        assert!(note.contains(command), "{note}");
        let code = format!("Exit code {}:", crate::heavy::HELD_EXIT_CODE);
        assert!(note.contains(&code), "{note}");
    }

    #[test]
    fn start_plan_argv_env_and_prompt() {
        let config = AgentConfig {
            args: vec!["--model".to_string(), "opus".to_string()],
            permission_mode: Some("acceptEdits".to_string()),
            ..AgentConfig::default()
        };
        let plan = plan(&claude(), &config, LaunchMode::Start);
        let brief = BeadBrief::title_only("Session store");
        let prompt = render_prompt(DEFAULT_PROMPT, "bdtest-hkd.2", "bead/bdtest-hkd.2", &brief);
        let prompt = noted(&prompt);
        assert_eq!(
            plan.argv,
            vec![
                "claude".to_string(),
                "--model".to_string(),
                "opus".to_string(),
                "--session-id".to_string(),
                UUID.to_string(),
                "--settings".to_string(),
                "/data/sessions/bdm-bdtest-hkd_2/settings.json".to_string(),
                "--append-system-prompt".to_string(),
                system_prompt(),
                "--permission-mode".to_string(),
                "acceptEdits".to_string(),
                prompt.clone(),
            ]
        );
        assert_eq!(plan.prompt.as_deref(), Some(prompt.as_str()));
        assert!(prompt.starts_with("You work on bead bdtest-hkd.2: \"Session store\"."));
        assert_eq!(
            plan.env,
            vec![
                ("BDM_SESSION".to_string(), "bdm-bdtest-hkd_2".to_string()),
                ("BDM_CONFIG_DIR".to_string(), "/cfg".to_string()),
                ("BDM_DATA_DIR".to_string(), "/data".to_string()),
                ("BEADS_DIR".to_string(), "/repo/.beads".to_string()),
            ]
        );
        assert_eq!(plan.workdir, Path::new("/repo"));
        assert_eq!(
            plan.settings_path,
            Path::new("/data/sessions/bdm-bdtest-hkd_2/settings.json")
        );
    }

    /// The commands of a session with a sandbox or a wrapper cannot use tmux.
    #[test]
    fn only_a_session_that_can_use_tmux_gets_the_socket_and_the_bd() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let rules = rules();
        let wrapper = ["in-vm".to_string()];
        let vars = |req: &LaunchRequest<'_>| -> Vec<(String, String)> {
            let env = LaunchPlan::build(req).unwrap().env;
            let own = |name: &str| [SOCKET_ENV, BD_ENV].contains(&name);
            env.into_iter().filter(|(name, _)| own(name)).collect()
        };
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        assert_eq!(vars(&req), vec![]);
        req.tmux_socket = Some("work");
        req.bd = Some("/opt/bd");
        let both = vec![
            ("BDM_SOCKET".to_string(), "work".to_string()),
            ("BDM_BD".to_string(), "/opt/bd".to_string()),
        ];
        assert_eq!(vars(&req), both);
        req.wrapper = &wrapper;
        assert_eq!(vars(&req), vec![]);
        // A project session ignores the wrapper and the sandbox.
        req.sandbox = Some(&rules);
        req.bead_id = "";
        assert_eq!(vars(&req), both);
        req.bead_id = "t-1";
        req.wrapper = &[];
        assert_eq!(vars(&req), vec![]);
    }

    #[test]
    fn a_start_without_the_prompt_keeps_the_system_prompt() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        req.no_prompt = true;
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(plan.prompt, None);
        assert_eq!(plan.system_prompt, system_prompt());
        assert_eq!(
            plan.argv.last(),
            Some(&system_prompt()),
            "no prompt after the system prompt"
        );
    }

    #[test]
    fn the_prompt_names_the_branch_of_the_worktree() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let permits = |plan: LaunchPlan, branch: &str| {
            let text = format!("permits commits on the session branch `{branch}`.");
            plan.prompt.is_some_and(|prompt| prompt.contains(&text))
        };
        // A session without a worktree, and the detached worktree of a review.
        for branch in [None, Some("")] {
            req.branch = branch;
            let plan = LaunchPlan::build(&req).unwrap();
            assert!(permits(plan, "bead/bdtest-hkd.2"), "{branch:?}");
        }
        req.branch = Some("bug/abc-123");
        assert!(permits(LaunchPlan::build(&req).unwrap(), "bug/abc-123"));

        // The promotion note is only in the prompt of a start.
        let promotion = SessionPromotion {
            base: "feature/a".to_owned(),
            to: crate::promote::NONE.to_owned(),
            route: Vec::new(),
        };
        let has_note = |plan: LaunchPlan| {
            let prompt = plan.prompt.unwrap_or_default();
            prompt.contains("the base branch of `bug/abc-123` is `feature/a`")
        };
        assert!(!has_note(LaunchPlan::build(&req).unwrap()));
        req.promotion = Some(&promotion);
        assert!(has_note(LaunchPlan::build(&req).unwrap()));
        let expected = ["src/a".to_owned()];
        req.permitted = Some(Permitted {
            expected: &expected,
            always: &[],
        });
        let prompt = LaunchPlan::build(&req).unwrap().prompt.unwrap();
        assert!(prompt.contains("Expected paths:") && prompt.contains("`src/a`"));
        req.no_prompt = true;
        assert_eq!(LaunchPlan::build(&req).unwrap().prompt, None);
    }

    #[test]
    fn resume_plan_has_no_prompt() {
        let config = AgentConfig {
            command: Some("/opt/claude".to_string()),
            actor: Some("{agent}@{session}".to_string()),
            ..AgentConfig::default()
        };
        let plan = plan(&claude(), &config, LaunchMode::Resume);
        assert_eq!(
            plan.argv,
            vec![
                "/opt/claude".to_string(),
                "--resume".to_string(),
                UUID.to_string(),
                "--settings".to_string(),
                "/data/sessions/bdm-bdtest-hkd_2/settings.json".to_string(),
                "--append-system-prompt".to_string(),
                system_prompt(),
            ]
        );
        assert_eq!(plan.prompt, None);
        assert_eq!(
            plan.env.last(),
            Some(&(
                "BEADS_ACTOR".to_string(),
                "claude@bdm-bdtest-hkd_2".to_string()
            ))
        );
    }

    #[test]
    fn a_review_session_gets_the_review_prompts_and_is_no_project_session() {
        let config = AgentConfig {
            args: vec!["--model".to_string(), "opus".to_string()],
            actor: Some("{agent}-{id}".to_string()),
            ..AgentConfig::default()
        };
        let def = claude();
        let paths = Paths::new("/cfg", "/data");
        let review = ReviewBrief {
            number: 7,
            title: "Session store".to_owned(),
            head_oid: "a".repeat(40),
            ..ReviewBrief::default()
        };
        let mut req = LaunchRequest {
            def: &def,
            config: &config,
            paths: &paths,
            bead_id: "",
            bead: &BeadBrief::default(),
            session_name: "bdm-pr7-repo",
            agent_session_id: Some(UUID),
            project_root: Path::new("/repo/.bdm/worktrees/bdm-pr7-repo"),
            workspace: Path::new("/repo/.beads"),
            bdm_exe: Path::new("/usr/local/bin/bdm"),
            tmux_socket: None,
            bd: None,
            mode: LaunchMode::Start,
            sandbox: None,
            root_lock: None,
            review: Some(ReviewTarget::PullRequest(&review)),
            wrapper: &[],
            wrapper_bdm: None,
            no_prompt: false,
            project_prompt: None,
            branch: None,
            model: None,
            effort: None,
            owner: None,
            promotion: None,
            permitted: None,
        };
        let plan = LaunchPlan::build(&req).unwrap();
        let prompt = noted(&render_review_prompt(&config.review_prompt, "", &review));
        assert_eq!(plan.prompt.as_deref(), Some(prompt.as_str()));
        assert_eq!(
            plan.system_prompt,
            REVIEW_SYSTEM_PROMPT.replace("{number}", "7")
        );
        // The configured arguments and the actor apply, as for a bead.
        assert!(plan.argv.contains(&"opus".to_string()));
        let actor = plan.env.iter().find(|(key, _)| key == BEADS_ACTOR_ENV);
        assert_eq!(actor.map(|(_, value)| value.as_str()), Some("claude-pr7"));

        req.bead_id = "bdtest-hkd.2";
        let plan = LaunchPlan::build(&req).unwrap();
        let actor = plan.env.iter().find(|(key, _)| key == BEADS_ACTOR_ENV);
        assert_eq!(
            actor.map(|(_, value)| value.as_str()),
            Some("claude-bdtest-hkd.2")
        );
        assert!(
            plan.prompt
                .unwrap()
                .contains("bd comments add bdtest-hkd.2")
        );

        req.mode = LaunchMode::Resume;
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(plan.prompt, None);
        assert_eq!(
            plan.system_prompt,
            REVIEW_SYSTEM_PROMPT.replace("{number}", "7")
        );
    }

    #[test]
    fn a_branch_review_gets_the_branch_review_prompts_and_the_result_note() {
        let config = AgentConfig {
            args: vec!["--model".to_string(), "opus".to_string()],
            permission_mode: Some("acceptEdits".to_string()),
            actor: Some("{agent}-{id}".to_string()),
            ..AgentConfig::default()
        };
        let def = claude();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let review = BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        };
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        req.bead_id = "";
        req.session_name = "bdm-review-bead-x-1";
        req.project_root = Path::new("/repo/.bdm/worktrees/bdm-review-bead-x-1");
        req.review = Some(ReviewTarget::Branch(&review));
        let plan = LaunchPlan::build(&req).unwrap();
        let prompt = plan.prompt.clone().unwrap();
        assert_eq!(
            prompt,
            noted(&render_branch_review_prompt(
                &config.branch_review_prompt,
                "",
                &review
            ))
        );
        assert!(prompt.starts_with("You review the branch `bead/x-1`."));
        assert!(prompt.contains("The base branch is `main`."), "{prompt}");
        assert!(prompt.contains(&"a".repeat(40)), "{prompt}");
        assert_eq!(plan.argv.last(), Some(&prompt));
        assert_eq!(
            plan.system_prompt,
            BRANCH_REVIEW_SYSTEM_PROMPT.replace("{branch}", "bead/x-1")
        );
        // The configured arguments, the permission mode and the actor apply,
        // as for a bead. Without a bead, the actor has the id `review`.
        assert!(plan.argv.contains(&"opus".to_string()));
        assert!(plan.argv.contains(&"acceptEdits".to_string()));
        let actor = |plan: &LaunchPlan| {
            let found = plan.env.iter().find(|(key, _)| key == BEADS_ACTOR_ENV);
            found.map(|(_, value)| value.clone())
        };
        assert_eq!(actor(&plan).as_deref(), Some("claude-review"));
        req.bead_id = "x-1";
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(actor(&plan).as_deref(), Some("claude-x-1"));
        assert!(plan.prompt.unwrap().contains("bd comments add x-1"));

        // A helper session gets the result note at the end of the prompt.
        let helper = LaunchRequest {
            owner: Some("bdm-root-repo"),
            ..req
        };
        let plan = LaunchPlan::build(&helper).unwrap();
        let plain = LaunchPlan::build(&req).unwrap().prompt.unwrap();
        let path = "/data/sessions/bdm-review-bead-x-1/result/result.md";
        let note = RESULT_NOTE.replace("{path}", path);
        assert_eq!(plan.prompt, Some(format!("{plain}\n\n{note}")));

        // A resume gets the system prompt again and no prompt.
        let plan = LaunchPlan::build(&LaunchRequest {
            mode: LaunchMode::Resume,
            ..helper
        })
        .unwrap();
        assert_eq!(plan.prompt, None);
        assert_eq!(
            plan.system_prompt,
            BRANCH_REVIEW_SYSTEM_PROMPT.replace("{branch}", "bead/x-1")
        );
    }

    #[test]
    fn a_project_session_keeps_the_permission_checks() {
        let config = AgentConfig {
            args: vec!["--dangerously-skip-permissions".to_string()],
            permission_mode: Some("bypassPermissions".to_string()),
            actor: Some("{agent}@{session}".to_string()),
            ..AgentConfig::default()
        };
        let def = claude();
        let paths = Paths::new("/cfg", "/data");
        let mut req = LaunchRequest {
            def: &def,
            config: &config,
            paths: &paths,
            bead_id: "",
            bead: &BeadBrief::default(),
            session_name: "bdm-root-repo",
            agent_session_id: Some(UUID),
            project_root: Path::new("/repo"),
            workspace: Path::new("/repo/.beads"),
            bdm_exe: Path::new("/usr/local/bin/bdm"),
            tmux_socket: None,
            bd: None,
            mode: LaunchMode::Start,
            sandbox: None,
            root_lock: None,
            review: None,
            wrapper: &[],
            wrapper_bdm: None,
            no_prompt: false,
            project_prompt: None,
            branch: None,
            model: None,
            effort: None,
            owner: None,
            promotion: None,
            permitted: None,
        };
        let settings = "/data/sessions/bdm-root-repo/settings.json".to_string();
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(
            plan.argv,
            vec![
                "claude".to_string(),
                "--session-id".to_string(),
                UUID.to_string(),
                "--settings".to_string(),
                settings.clone(),
                "--append-system-prompt".to_string(),
                project_system_prompt(),
                "--plugin-dir".to_string(),
                "/data/sessions/bdm-root-repo/plugin".to_string(),
                "--permission-mode".to_string(),
                "default".to_string(),
            ]
        );
        assert_eq!(plan.prompt, None);
        assert_eq!(plan.system_prompt, project_system_prompt());
        assert!(plan.env.iter().all(|(key, _)| key != BEADS_ACTOR_ENV));
        assert_eq!(
            plan.settings,
            hook_settings(&def, req.bdm_exe, None).unwrap()
        );

        req.mode = LaunchMode::Resume;
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(
            plan.argv,
            vec![
                "claude".to_string(),
                "--resume".to_string(),
                UUID.to_string(),
                "--settings".to_string(),
                settings,
                "--append-system-prompt".to_string(),
                project_system_prompt(),
                "--plugin-dir".to_string(),
                "/data/sessions/bdm-root-repo/plugin".to_string(),
                "--permission-mode".to_string(),
                "default".to_string(),
            ]
        );

        let mut def = claude();
        def.launch.project_permission_mode = None;
        req.def = &def;
        let plan = LaunchPlan::build(&req).unwrap();
        assert!(!plan.argv.iter().any(|a| a == "--permission-mode"));
    }

    #[test]
    fn a_project_session_gets_the_prompt_of_the_caller_as_one_argument() {
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let config = AgentConfig {
            args: vec!["--dangerously-skip-permissions".to_string()],
            permission_mode: Some("bypassPermissions".to_string()),
            actor: Some("{agent}@{session}".to_string()),
            ..AgentConfig::default()
        };
        // Placeholders, shell text and a trailing line break stay as they are.
        let text = "Review {id} on {branch} with {prompt}: \"$(x)\" `y`;\n\n- one\n";
        let cases = [
            ("claude", vec![text.to_string()]),
            ("codex", vec!["--".to_string(), text.to_string()]),
            ("opencode", vec![format!("--prompt={text}")]),
        ];
        for (id, prompt_args) in cases {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            let mut req = LaunchRequest {
                bead_id: "",
                session_name: "bdm-root-repo",
                model: Some("model-a"),
                ..request(&def, &config, &paths, &brief, LaunchMode::Start)
            };
            let without = LaunchPlan::build(&req).unwrap();
            assert_eq!(without.prompt, None, "{id}");
            req.project_prompt = Some(text);
            let with = LaunchPlan::build(&req).unwrap();
            assert_eq!(with.prompt.as_deref(), Some(text), "{id}");
            let mut expected = without.argv.clone();
            expected.extend(prompt_args);
            assert_eq!(with.argv, expected, "{id}");
            assert_eq!(with.pane_argv, with.argv, "{id}");
            assert_eq!(with.system_prompt, project_system_prompt(), "{id}");
            assert!(with.env.iter().all(|(key, _)| key != BEADS_ACTOR_ENV));
            // The other parts of the plan do not change.
            let rest = LaunchPlan {
                argv: without.argv.clone(),
                pane_argv: without.pane_argv.clone(),
                prompt: None,
                ..with
            };
            assert_eq!(rest, without, "{id}");

            // A resume gives no prompt.
            req.mode = LaunchMode::Resume;
            let resumed = LaunchPlan::build(&req).unwrap();
            req.project_prompt = None;
            assert_eq!(resumed, LaunchPlan::build(&req).unwrap(), "{id}");
        }

        // A leading `-` gets a space, so the agent does not read an option.
        let def = claude();
        let req = LaunchRequest {
            bead_id: "",
            project_prompt: Some("--dangerously-skip-permissions"),
            ..request(&def, &config, &paths, &brief, LaunchMode::Start)
        };
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(
            plan.argv.last().map(String::as_str),
            Some(" --dangerously-skip-permissions")
        );
        assert_eq!(
            plan.argv
                .iter()
                .filter(|a| a.contains("--dangerously-skip-permissions"))
                .count(),
            1
        );

        // A bead session and a review session keep their own prompts.
        let bead = LaunchRequest {
            project_prompt: Some(text),
            ..request(&def, &config, &paths, &brief, LaunchMode::Start)
        };
        let plan = LaunchPlan::build(&bead).unwrap();
        assert!(
            plan.prompt
                .is_some_and(|prompt| prompt.starts_with("You work on bead bdtest-hkd.2"))
        );
        let review = ReviewBrief {
            number: 7,
            ..ReviewBrief::default()
        };
        let reviewed = LaunchRequest {
            bead_id: "",
            review: Some(ReviewTarget::PullRequest(&review)),
            ..bead
        };
        let plan = LaunchPlan::build(&reviewed).unwrap();
        assert!(
            plan.prompt
                .is_some_and(|prompt| prompt.starts_with("You review pull request #7"))
        );
    }

    /// A project request of the agent `def`: no bead, the project root.
    fn project_request<'a>(
        def: &'a AgentDef,
        config: &'a AgentConfig,
        paths: &'a Paths,
        brief: &'a BeadBrief,
        mode: LaunchMode,
    ) -> LaunchRequest<'a> {
        LaunchRequest {
            bead_id: "",
            session_name: "bdm-root-repo",
            ..request(def, config, paths, brief, mode)
        }
    }

    /// The system prompt arguments of the plan of `req`.
    fn system_prompt_args(req: &LaunchRequest<'_>) -> Vec<String> {
        let argv = LaunchPlan::build(req).unwrap().argv;
        let [flag, value] = &req.def.launch.system_prompt_args[..] else {
            return Vec::new();
        };
        // Codex also gives the effort with `-c`, so the value must match.
        let prefix = value.split('{').next().unwrap_or_default();
        argv.windows(2)
            .find(|args| args[0] == *flag && args[1].starts_with(prefix))
            .map(<[String]>::to_vec)
            .unwrap_or_default()
    }

    #[test]
    fn a_project_session_gets_the_commands_for_helper_sessions_as_its_system_prompt() {
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let text = project_system_prompt();
        assert!(!text.contains("{bdm}"), "{text}");
        assert!(text.contains("use /usr/local/bin/bdm."), "{text}");
        let cases = [
            (
                "claude",
                vec!["--append-system-prompt".to_owned(), text.clone()],
            ),
            (
                "codex",
                vec![
                    "-c".to_owned(),
                    format!("developer_instructions={}", toml_string(&text)),
                ],
            ),
            ("opencode", Vec::new()),
        ];
        for (id, expected) in cases {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            // A start and a resume give the text.
            for mode in [LaunchMode::Start, LaunchMode::Resume] {
                let req = project_request(&def, &config, &paths, &brief, mode);
                assert_eq!(system_prompt_args(&req), expected, "{id} {mode:?}");
                let plan = LaunchPlan::build(&req).unwrap();
                assert_eq!(plan.system_prompt, text, "{id} {mode:?}");
                if id == "opencode" {
                    // OpenCode has no flag for a system prompt.
                    assert!(
                        plan.argv.iter().all(|arg| !arg.contains("project session")),
                        "{:?}",
                        plan.argv
                    );
                }

                // A helper session in the project root cannot start
                // sessions, so it gets no system prompt.
                let helper = LaunchRequest {
                    owner: Some("bdm-root-repo-2"),
                    project_prompt: Some("Review #7."),
                    ..req
                };
                assert_eq!(system_prompt_args(&helper), Vec::<String>::new(), "{id}");
                let plan = LaunchPlan::build(&helper).unwrap();
                assert_eq!(plan.system_prompt, "", "{id} {mode:?}");
                assert!(
                    plan.argv.iter().all(|arg| !arg.contains("project session")),
                    "{:?}",
                    plan.argv
                );
            }
        }

        // The value after `=` of Codex is one TOML string with the exact text.
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let req = project_request(&codex, &config, &paths, &brief, LaunchMode::Start);
        let args = system_prompt_args(&req);
        let value = args[1].trim_start_matches("developer_instructions=");
        let parsed: toml::Table = toml::from_str(&format!("x = {value}")).unwrap();
        assert_eq!(parsed["x"].as_str(), Some(text.as_str()));

        // A bead session and a review session keep their own system prompts.
        let def = claude();
        let bead = request(&def, &config, &paths, &brief, LaunchMode::Start);
        assert_eq!(
            LaunchPlan::build(&bead).unwrap().system_prompt,
            system_prompt()
        );
        let review = ReviewBrief {
            number: 7,
            ..ReviewBrief::default()
        };
        let reviewed = LaunchRequest {
            review: Some(ReviewTarget::PullRequest(&review)),
            ..project_request(&def, &config, &paths, &brief, LaunchMode::Start)
        };
        assert_eq!(
            LaunchPlan::build(&reviewed).unwrap().system_prompt,
            REVIEW_SYSTEM_PROMPT.replace("{number}", "7")
        );

        // `{bdm}` is quoted for `sh` when the path has a space.
        let req = LaunchRequest {
            bdm_exe: Path::new("/Applications/My Tools/bdm"),
            ..project_request(&def, &config, &paths, &brief, LaunchMode::Start)
        };
        let plan = LaunchPlan::build(&req).unwrap();
        assert!(
            plan.system_prompt
                .contains("use '/Applications/My Tools/bdm'."),
            "{}",
            plan.system_prompt
        );
    }

    #[test]
    fn the_setting_replaces_the_project_system_prompt_and_an_empty_text_gives_none() {
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        fn load(global: &str, project: &str) -> Config {
            let source = |path: &'static str, text| {
                let path = Path::new(path);
                Some(ConfigSource { path, text })
            };
            let global = source("/c/config.toml", global);
            let project = source("/p/.bdm.toml", project);
            Config::from_sources(global, project, &ConfigOverrides::default())
                .unwrap()
                .0
        }
        for id in ["claude", "codex"] {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            let section = format!("[agents.{id}]\n");

            // An empty text, or only whitespace, gives no system prompt, also
            // at a resume.
            for empty in ["\"\"", "\" \\n \""] {
                let config = load(&format!("{section}project_system_prompt = {empty}\n"), "");
                let config = config.agent_config(id);
                for mode in [LaunchMode::Start, LaunchMode::Resume] {
                    let req = LaunchRequest {
                        effort: def.launch.efforts.first().map(String::as_str),
                        ..project_request(&def, &config, &paths, &brief, mode)
                    };
                    let plan = LaunchPlan::build(&req).unwrap();
                    assert_eq!(plan.system_prompt, "", "{id} {mode:?}");
                    assert_eq!(system_prompt_args(&req), Vec::<String>::new(), "{id}");
                    // Only the effort can use the same flag.
                    let flag = &def.launch.system_prompt_args[0];
                    let flags = plan.argv.iter().filter(|arg| *arg == flag).count();
                    assert_eq!(flags, usize::from(id == "codex"), "{:?}", plan.argv);
                }
            }

            // Another value replaces the text, with `{bdm}`.
            let global = format!("{section}project_system_prompt = \"Run {{bdm}} ls --json.\"\n");
            let config = load(&global, "").agent_config(id);
            let req = project_request(&def, &config, &paths, &brief, LaunchMode::Start);
            let plan = LaunchPlan::build(&req).unwrap();
            assert_eq!(plan.system_prompt, "Run /usr/local/bin/bdm ls --json.");
            let args = system_prompt_args(&req);
            assert!(
                args[1].contains("Run /usr/local/bin/bdm ls --json."),
                "{args:?}"
            );

            // The key in `.bdm.toml` has no effect.
            let project = format!("{section}project_system_prompt = \"\"\n");
            let config = load("", &project).agent_config(id);
            let req = project_request(&def, &config, &paths, &brief, LaunchMode::Start);
            assert_eq!(
                LaunchPlan::build(&req).unwrap().system_prompt,
                project_system_prompt()
            );
            let config = load(&global, &project).agent_config(id);
            let req = project_request(&def, &config, &paths, &brief, LaunchMode::Start);
            assert_eq!(
                LaunchPlan::build(&req).unwrap().system_prompt,
                "Run /usr/local/bin/bdm ls --json."
            );
        }
    }

    /// The text of the project system prompt. Each project session gets it,
    /// so a change of the text shows in the review.
    #[test]
    fn only_a_project_session_of_claude_gets_the_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("c"), dir.path().join("d"));
        let config = AgentConfig::default();
        let brief = BeadBrief::title_only("Session store");
        let claude = claude();
        let plugin_dir = paths.session_plugin_dir("bdm-root-repo");
        for mode in [LaunchMode::Start, LaunchMode::Resume] {
            let req = project_request(&claude, &config, &paths, &brief, mode);
            let plan = LaunchPlan::build(&req).unwrap();
            let expected = ["--plugin-dir", plugin_dir.to_str().unwrap()];
            assert!(args_at(&plan.argv, &expected).is_some(), "{mode:?}");
            assert_eq!(plan.plugin_dir.as_deref(), Some(&*plugin_dir), "{mode:?}");
            assert!(!plugin_dir.exists(), "the build writes no file");
            plan.write_files().unwrap();
            for file in [
                plugin::MANIFEST_FILE,
                plugin::HARVEST_SKILL_FILE,
                plugin::HARVEST_SCRIPT_FILE,
            ] {
                assert!(plugin_dir.join(file).is_file(), "{mode:?} {file}");
            }
            let script = plugin_dir.join(plugin::HARVEST_SCRIPT_FILE);
            let skill =
                std::fs::read_to_string(plugin_dir.join(plugin::HARVEST_SKILL_FILE)).unwrap();
            assert!(skill.contains("\nname: harvest\n"));
            assert!(skill.contains(&format!("bash \"{}\"\n", script.display())));
            assert!(!skill.contains("~/.claude/skills"));
            std::fs::remove_dir_all(&plugin_dir).unwrap();
        }

        let pull_request = ReviewBrief {
            number: 7,
            head_oid: "a".repeat(40),
            ..ReviewBrief::default()
        };
        let branch = BranchReview {
            branch: "feature".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        };
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let bead = request(&claude, &config, &paths, &brief, LaunchMode::Start);
        let project = project_request(&claude, &config, &paths, &brief, LaunchMode::Start);
        let others = [
            ("bead", bead),
            (
                "review",
                LaunchRequest {
                    review: Some(ReviewTarget::PullRequest(&pull_request)),
                    ..project
                },
            ),
            (
                "branch review",
                LaunchRequest {
                    review: Some(ReviewTarget::Branch(&branch)),
                    ..project
                },
            ),
            (
                "helper",
                LaunchRequest {
                    owner: Some("bdm-root-repo"),
                    ..project
                },
            ),
            (
                "codex project",
                project_request(&codex, &config, &paths, &brief, LaunchMode::Start),
            ),
        ];
        for (name, req) in others {
            let plan = LaunchPlan::build(&req).unwrap();
            assert_eq!(plan.plugin_dir, None, "{name}");
            assert!(
                !plan.argv.iter().any(|arg| arg.starts_with("--plugin")),
                "{name}: {:?}",
                plan.argv
            );
            plan.write_files().unwrap();
            assert!(
                !paths.session_plugin_dir(req.session_name).exists(),
                "{name}"
            );
        }
    }

    #[test]
    fn the_project_system_prompt_renders_the_commands() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let req = project_request(&def, &config, &paths, &brief, LaunchMode::Start);
        let plan = LaunchPlan::build(&req).unwrap();
        insta::assert_snapshot!("project_system_prompt", plan.system_prompt);
    }

    /// One tmux command starts the agent, and tmux refuses a command of more
    /// than about 16 KiB (ARCHITECTURE 8.12). The largest start of a project
    /// session has the system prompt, the largest prompt of the caller, a
    /// model, an effort, long paths and the outer sandbox of the lock. Its
    /// argv and its environment must have at most 14 KiB, so 2 KiB stay free
    /// for the other words of the tmux command and the session options. tmux
    /// counts each argument with a NUL byte at its end.
    #[test]
    fn the_largest_project_start_stays_below_the_tmux_limit() {
        let home = format!("/Users/{}", "u".repeat(64));
        let data = format!("{home}/Library/Application Support/bdm");
        let paths = Paths::new(data.clone(), data);
        let root = format!("{home}/{}", "p".repeat(128));
        let workspace = format!("{root}/.beads");
        let bdm = format!("{home}/.cargo/bin/bdm");
        let name = crate::session_name_for_project(Path::new(&root));
        let brief = BeadBrief::default();
        let config = AgentConfig::default();
        let prompt = format!("{};", "\"".repeat(PROMPT_LIMIT - 1));
        assert_eq!(prompt.len(), PROMPT_LIMIT);
        let model = "m".repeat(64);
        // A lock with the usual write paths.
        let lock = RootLock {
            program: LockProgram::Bubblewrap("/usr/bin/bwrap".into()),
            root: root.clone().into(),
            writable: [".beads", ".beads.gate.lock", ".git", ".bdm"]
                .map(|name| Path::new(&root).join(name))
                .to_vec(),
        };
        for id in ["claude", "codex", "opencode"] {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            let req = LaunchRequest {
                session_name: &name,
                project_root: Path::new(&root),
                workspace: Path::new(&workspace),
                bdm_exe: Path::new(&bdm),
                project_prompt: Some(&prompt),
                model: Some(&model),
                effort: def.launch.efforts.last().map(String::as_str),
                root_lock: Some(&lock),
                ..project_request(&def, &config, &paths, &brief, LaunchMode::Start)
            };
            let plan = LaunchPlan::build(&req).unwrap();
            assert!(!plan.system_prompt.is_empty(), "{id}");
            let argv: usize = plan.pane_argv.iter().map(|arg| arg.len() + 1).sum();
            let env: usize = plan
                .env
                .iter()
                .map(|(key, value)| "-e".len() + 1 + key.len() + 1 + value.len() + 1)
                .sum();
            let total = argv + env;
            assert!(
                total <= PROMPT_LIMIT + 6 * 1024,
                "{id}: {total} bytes (argv {argv}, environment {env})"
            );
        }
    }

    #[test]
    fn a_helper_session_ends_its_first_prompt_with_the_result_note() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let review = ReviewBrief {
            number: 7,
            ..ReviewBrief::default()
        };
        let bead = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let reviewed = LaunchRequest {
            bead_id: "",
            review: Some(ReviewTarget::PullRequest(&review)),
            session_name: "bdm-pr7-repo",
            ..bead
        };
        let project = LaunchRequest {
            bead_id: "",
            session_name: "bdm-root-repo-2",
            project_prompt: Some("Review the pull request #7.\n"),
            ..bead
        };
        for req in [bead, reviewed, project] {
            let name = req.session_name;
            let without = LaunchPlan::build(&req).unwrap().prompt.unwrap();
            assert!(!without.contains("result.md"), "{name}: {without}");
            let helper = LaunchRequest {
                owner: Some("bdm-root-repo"),
                ..req
            };
            let plan = LaunchPlan::build(&helper).unwrap();
            let path = format!("/data/sessions/{name}/result/result.md");
            let note = RESULT_NOTE.replace("{path}", &path);
            let expected = format!("{}\n\n{note}", without.trim_end());
            assert_eq!(plan.prompt.as_deref(), Some(expected.as_str()), "{name}");
            assert!(note.contains(&format!("write your full result to the file {path}.")));
            assert_eq!(plan.argv.last(), Some(&expected), "{name}");
            // The rest of the plan does not change, except that a helper
            // session in the project root gets no system prompt.
            let plain = LaunchPlan::build(&req).unwrap();
            let in_root = req.bead_id.is_empty() && req.review.is_none();
            let system_prompt = if in_root { "" } else { &plain.system_prompt };
            assert_eq!(plan.system_prompt, system_prompt, "{name}");
            assert_eq!(plan.env, plain.env, "{name}");

            // No prompt, and a resume, give no note.
            for (no_prompt, mode) in [(true, LaunchMode::Start), (false, LaunchMode::Resume)] {
                let plan = LaunchPlan::build(&LaunchRequest {
                    no_prompt,
                    mode,
                    ..helper
                })
                .unwrap();
                assert_eq!(plan.prompt, None, "{name} {mode:?}");
                assert!(plan.argv.iter().all(|arg| !arg.contains("result.md")));
            }
        }
        // A project session without the prompt of the caller gets no note.
        let plan = LaunchPlan::build(&LaunchRequest {
            project_prompt: None,
            owner: Some("bdm-root-repo"),
            ..project
        })
        .unwrap();
        assert_eq!(plan.prompt, None);

        // The note quotes a path with a space for `sh`.
        let mac = Paths::new("/cfg", "/Users/u/Library/Application Support/bdm");
        let plan = LaunchPlan::build(&LaunchRequest {
            paths: &mac,
            owner: Some("bdm-root-repo"),
            ..project
        })
        .unwrap();
        let quoted =
            "'/Users/u/Library/Application Support/bdm/sessions/bdm-root-repo-2/result/result.md'";
        let prompt = plan.prompt.unwrap();
        assert!(
            prompt.contains(&format!("`cat > {quoted} <<'EOF'`")),
            "{prompt}"
        );
    }

    /// The index of the elements `args` in `argv`.
    fn args_at(argv: &[String], args: &[&str]) -> Option<usize> {
        argv.windows(args.len()).position(|window| window == args)
    }

    #[test]
    fn the_effort_comes_after_the_permission_mode_of_each_session() {
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let review = ReviewBrief {
            number: 7,
            ..ReviewBrief::default()
        };
        let rules = rules();
        let claude = claude();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let config = AgentConfig {
            permission_mode: Some("acceptEdits".to_string()),
            ..AgentConfig::default()
        };
        let cases = [
            (&claude, ["--effort", "high"]),
            (&codex, ["-c", "model_reasoning_effort=\"high\""]),
        ];
        for (def, expected) in cases {
            for mode in [LaunchMode::Start, LaunchMode::Resume] {
                let bead = request(def, &config, &paths, &brief, mode);
                let sandboxed = LaunchRequest {
                    sandbox: Some(&rules),
                    ..bead
                };
                let project = LaunchRequest {
                    bead_id: "",
                    ..bead
                };
                let reviewed = LaunchRequest {
                    review: Some(ReviewTarget::PullRequest(&review)),
                    ..project
                };
                for mut req in [bead, sandboxed, project, reviewed] {
                    // Without an effort, the arguments do not change.
                    let without = LaunchPlan::build(&req).unwrap().argv;
                    assert_eq!(args_at(&without, &expected), None, "{without:?}");
                    req.effort = Some("high");
                    let mut with = LaunchPlan::build(&req).unwrap().argv;
                    let at = args_at(&with, &expected).expect("the effort arguments");
                    let flag = &def.launch.permission_mode_args[0];
                    assert_eq!(&with[at - 2], flag, "{with:?}");
                    with.drain(at..at + expected.len());
                    assert_eq!(with, without);
                }
            }
            // The sandbox does not refuse the effort arguments.
            let args = expected.map(str::to_owned);
            assert_eq!(def.sandbox.as_ref().unwrap().refused(&args, None), None);
        }

        // An agent without effort levels can resume also when the record has
        // an effort, for example after a change of its definition.
        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        let mut req = request(&opencode, &config, &paths, &brief, LaunchMode::Resume);
        let without = LaunchPlan::build(&req).unwrap();
        req.effort = Some("high");
        assert_eq!(LaunchPlan::build(&req).unwrap(), without);
    }

    #[test]
    fn the_model_comes_directly_before_the_effort_in_each_session() {
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let review = ReviewBrief {
            number: 7,
            ..ReviewBrief::default()
        };
        let rules = rules();
        let config = AgentConfig {
            permission_mode: Some("acceptEdits".to_string()),
            ..AgentConfig::default()
        };
        for id in ["claude", "codex", "opencode"] {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            for mode in [LaunchMode::Start, LaunchMode::Resume] {
                let bead = request(&def, &config, &paths, &brief, mode);
                let sandboxed = LaunchRequest {
                    sandbox: def.sandbox.as_ref().map(|_| &rules),
                    ..bead
                };
                let project = LaunchRequest {
                    bead_id: "",
                    ..bead
                };
                let reviewed = LaunchRequest {
                    review: Some(ReviewTarget::PullRequest(&review)),
                    ..project
                };
                for mut req in [bead, sandboxed, project, reviewed] {
                    let without = LaunchPlan::build(&req).unwrap().argv;
                    assert!(!without.iter().any(|a| a == "--model"), "{without:?}");
                    req.effort = Some("high");
                    let effort = LaunchPlan::build(&req).unwrap().argv;
                    req.model = Some("model-a");
                    let mut with = LaunchPlan::build(&req).unwrap().argv;
                    let at = args_at(&with, &["--model", "model-a"]).expect("the model");
                    if let Some(flag) = def.launch.effort_args.first() {
                        assert_eq!(&with[at + 2], flag, "{with:?}");
                    }
                    with.drain(at..at + 2);
                    assert_eq!(with, effort);
                }
            }
            // The sandbox does not refuse the model arguments.
            let args = ["--model", "model-a"].map(str::to_owned);
            if let Some(sandbox) = &def.sandbox {
                assert_eq!(sandbox.refused(&args, None), None);
            }
        }
    }

    #[test]
    fn the_model_replaces_the_model_of_the_configured_args() {
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let args = [
            "--search",
            "--model",
            "old",
            "-m",
            "old",
            "--model=old",
            "-mold",
            "-m=old",
            "--model-x",
            "-c",
            "model=\"old\"",
        ];
        let config = AgentConfig {
            args: args.map(str::to_owned).to_vec(),
            ..AgentConfig::default()
        };
        let mut req = request(&codex, &config, &paths, &brief, LaunchMode::Start);
        // Without a model, the configured arguments do not change.
        assert_eq!(LaunchPlan::build(&req).unwrap().argv[1..12], args);
        for mode in [LaunchMode::Start, LaunchMode::Resume] {
            req.mode = mode;
            req.model = Some("model-a");
            let argv = LaunchPlan::build(&req).unwrap().argv;
            assert_eq!(argv[1..5], ["--search", "--model-x", "-c", "model=\"old\""]);
            let models = argv.iter().filter(|arg| *arg == "--model").count();
            assert_eq!(models, 1, "{argv:?}");
        }

        // A definition without a model choice keeps the arguments, also when
        // the record has a model.
        let mut def = codex.clone();
        def.launch.model_args.clear();
        req.def = &def;
        assert_eq!(LaunchPlan::build(&req).unwrap().argv[1..12], args);
    }

    #[test]
    fn the_model_of_a_start_is_not_empty_and_not_a_flag() {
        let claude = claude();
        let mut fixed = claude.clone();
        fixed.launch.model_args.clear();
        let given = |model: &str| Some(ModelChoice::Model(model.to_owned()));
        let model = |def: &AgentDef, setting: Option<&str>, choice: Option<ModelChoice>| {
            let config = AgentConfig {
                model: setting.map(str::to_owned),
                ..AgentConfig::default()
            };
            start_model(def, &config, choice.as_ref()).map_err(|err| err.to_string())
        };
        let a = Ok(Some("model-a".to_owned()));
        assert_eq!(model(&claude, None, None), Ok(None));
        assert_eq!(model(&claude, Some("model-a"), None), a);
        // The choice replaces the setting, also with no model arguments.
        assert_eq!(model(&claude, Some("model-b"), given("model-a")), a);
        for setting in [None, Some("model-b"), Some("-x")] {
            let none = model(&claude, setting, Some(ModelChoice::NoFlag));
            assert_eq!(none, Ok(None));
        }

        let reason = "is not valid: a model cannot be empty or start with -";
        for bad in ["", "  ", "-x", "--dangerous"] {
            assert_eq!(
                model(&claude, Some("model-a"), given(bad)),
                Err(format!("the model {bad:?} {reason}"))
            );
            assert_eq!(
                model(&claude, Some(bad), None),
                Err(format!("agents.claude.model = {bad:?} {reason}"))
            );
        }
        let no_choice = "is not valid: the Claude Code agent has no model choice";
        assert_eq!(
            model(&fixed, Some("model-a"), None),
            Err(format!("agents.claude.model = \"model-a\" {no_choice}"))
        );
        assert_eq!(
            model(&fixed, None, given("model-a")),
            Err(format!("the model \"model-a\" {no_choice}"))
        );
        assert_eq!(model(&fixed, None, None), Ok(None));
    }

    #[test]
    fn a_level_of_the_model_list_can_be_outside_the_levels_of_the_agent() {
        let config = AgentConfig {
            effort: Some("low".to_owned()),
            ..AgentConfig::default()
        };
        let level = EffortChoice::ModelLevel("persistent".to_owned());
        assert_eq!(
            start_effort(&claude(), &config, Some(&level)).unwrap(),
            Some("persistent".to_owned())
        );
    }

    #[test]
    fn the_effort_of_a_start_is_a_level_of_the_agent() {
        let claude = claude();
        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        let level = |level: &str| Some(EffortChoice::Level(level.to_owned()));
        let effort = |def: &AgentDef, setting: Option<&str>, choice: Option<EffortChoice>| {
            let config = AgentConfig {
                effort: setting.map(str::to_owned),
                ..AgentConfig::default()
            };
            start_effort(def, &config, choice.as_ref()).map_err(|err| err.to_string())
        };
        let high = Ok(Some("high".to_owned()));
        assert_eq!(effort(&claude, None, None), Ok(None));
        assert_eq!(effort(&claude, Some("high"), None), high);
        assert_eq!(effort(&claude, None, level("high")), high);
        // The choice replaces the setting, also with no effort arguments.
        assert_eq!(effort(&claude, Some("low"), level("high")), high);
        for def in [&claude, &opencode] {
            for setting in [None, Some("low")] {
                let none = effort(def, setting, Some(EffortChoice::NoFlag));
                assert_eq!(none, Ok(None));
            }
        }
        assert_eq!(effort(&opencode, None, None), Ok(None));

        let levels = "the Claude Code agent has the effort levels low, medium, high, xhigh, max";
        for bad in ["ultra", "High", ""] {
            assert_eq!(
                effort(&claude, Some("low"), level(bad)),
                Err(format!("the effort {bad:?} is not valid: {levels}"))
            );
            assert_eq!(
                effort(&claude, Some(bad), None),
                Err(format!(
                    "agents.claude.effort = {bad:?} is not valid: {levels}"
                ))
            );
        }
        assert_eq!(
            effort(&opencode, Some("high"), None),
            Err(
                "agents.opencode.effort = \"high\" is not valid: the OpenCode agent has no \
                 effort levels"
                    .to_owned()
            )
        );
        assert!(effort(&opencode, None, level("high")).is_err());
    }

    #[test]
    fn settings_json_snapshot() {
        let plan = plan(&claude(), &AgentConfig::default(), LaunchMode::Start);
        let cmd = |args: &str| json!([{ "type": "command", "command": format!("/usr/local/bin/bdm hook {args}"), "timeout": 10 }]);
        let expected = json!({
            "hooks": {
                "SessionStart": [{ "hooks": cmd("--event SessionStart --status idle") }],
                "UserPromptSubmit": [{ "hooks": cmd("--event UserPromptSubmit --status running") }],
                "PreToolUse": [{ "hooks": cmd(
                    "--event PreToolUse --status running --waiting-tool AskUserQuestion"
                ) }],
                "PostToolUse": [{ "hooks": cmd("--event PostToolUse --status running") }],
                "Stop": [{ "hooks": cmd("--event Stop --status idle") }],
                "StopFailure": [{ "hooks": cmd("--event StopFailure --status idle") }],
                "SessionEnd": [{ "hooks": cmd("--event SessionEnd --status exited") }],
                "Notification": [
                    {
                        "matcher": "permission_prompt|elicitation_dialog",
                        "hooks": cmd("--event Notification --status waiting"),
                    },
                    {
                        "matcher": "idle_prompt",
                        "hooks": cmd("--event Notification --status idle"),
                    },
                ],
            }
        });
        assert_eq!(plan.settings, expected);
    }

    fn rules() -> SandboxRules {
        let strings = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        SandboxRules {
            workdir: "/repo".to_owned(),
            write: strings(&["/repo/.beads", "/repo/.git/objects"]),
            deny_write: strings(&["/repo/.beads/config.yaml"]),
            read: strings(&["/home/u/repo", "/home/u/.cargo"]),
            deny_read: strings(&["/home/u"]),
            domains: strings(&["crates.io"]),
            env: strings(&["ANTHROPIC_API_KEY"]),
            vars: vec![("DOLT_ROOT_PATH".to_owned(), "/data/dolt".to_owned())],
            ..SandboxRules::default()
        }
    }

    #[test]
    fn a_sandboxed_plan_runs_agent_exec_with_the_sandbox_settings() {
        let def = claude();
        let config = AgentConfig {
            permission_mode: Some("acceptEdits".to_string()),
            ..AgentConfig::default()
        };
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let rules = rules();
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let open = LaunchPlan::build(&req).unwrap();
        req.sandbox = Some(&rules);
        let plan = LaunchPlan::build(&req).unwrap();

        // The agent gets the same arguments and variables, the sandbox
        // arguments before the prompt, and the Dolt root, through `bdm
        // agent-exec`.
        let mut argv = open.argv.clone();
        let prompt = argv.pop().unwrap();
        argv.extend(SETTING_SOURCES.map(str::to_owned));
        argv.push(prompt);
        assert_eq!(plan.argv, argv);
        let mut env = open.env.clone();
        env.push(("DOLT_ROOT_PATH".to_string(), "/data/dolt".to_string()));
        assert_eq!(plan.env, env);
        assert_eq!(open.pane_argv, open.argv);
        assert_eq!(open.exec, None);
        let exec_path = "/data/sessions/bdm-bdtest-hkd_2/plan.json";
        assert_eq!(plan.exec_path, Path::new(exec_path));
        assert_eq!(
            plan.pane_argv,
            vec!["/usr/local/bin/bdm", "agent-exec", "--plan", exec_path]
        );
        assert_eq!(
            plan.exec,
            Some(ExecPlan {
                argv: plan.argv.clone(),
                env: plan.env.clone(),
                pass: vec!["ANTHROPIC_API_KEY".to_string()],
            })
        );

        let mut expected = open.settings.clone();
        let map = expected.as_object_mut().unwrap();
        map.insert(
            "sandbox".to_string(),
            json!({
                "enabled": true,
                "failIfUnavailable": true,
                "allowUnsandboxedCommands": false,
                "autoAllowBashIfSandboxed": true,
                "filesystem": {
                    "allowWrite": ["/repo/.beads", "/repo/.git/objects"],
                    "denyWrite": ["/repo/.beads/config.yaml"],
                    "denyRead": ["/home/u"],
                    "allowRead": ["/home/u/repo", "/home/u/.cargo"],
                },
                "network": { "allowedDomains": ["crates.io"], "allowUnixSockets": [] },
            }),
        );
        map.insert(
            "permissions".to_string(),
            json!({
                "disableBypassPermissionsMode": "disable",
                "blockFileToolReadsOutsideWorkingDirectories": true,
                "blockWritesOutsideWorkingDirectories": true,
            }),
        );
        assert_eq!(plan.settings, expected);

        // A project session never has a sandbox, also for an agent without
        // one.
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        for def in [&def, &codex] {
            req.def = def;
            req.bead_id = "";
            req.session_name = "bdm-root-repo";
            let plan = LaunchPlan::build(&req).unwrap();
            assert_eq!(plan.pane_argv, plan.argv);
            assert_eq!(plan.exec, None);
            assert!(plan.settings.get("sandbox").is_none());
        }
    }

    /// The sandbox arguments of `claude.toml`.
    const SETTING_SOURCES: [&str; 3] = ["--setting-sources", "user", "--strict-mcp-config"];

    /// The index of the sandbox arguments of `claude.toml` in `argv`.
    fn setting_sources_at(argv: &[String]) -> Option<usize> {
        argv.windows(3).position(|window| window == SETTING_SOURCES)
    }

    /// The argument after the first `flag` in `argv`.
    fn arg_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
        let at = argv.iter().position(|arg| arg == flag)?;
        argv.get(at + 1).map(String::as_str)
    }

    /// A sandboxed bead session of Claude Code loads no settings file and
    /// no MCP server of the repository, so a `.claude/settings.json` of the
    /// repository cannot widen its sandbox. The settings file of `bdm`
    /// keeps the hooks. A project session and a session without the
    /// sandbox load all sources.
    #[test]
    fn only_a_sandboxed_bead_session_leaves_out_the_project_settings() {
        let def = claude();
        let config = AgentConfig {
            args: vec!["--mcp-config".to_string(), "/etc/bdm/mcp.json".to_string()],
            permission_mode: Some("acceptEdits".to_string()),
            ..AgentConfig::default()
        };
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let rules = rules();
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        req.sandbox = Some(&rules);

        // A start: after the permission mode and before the prompt.
        let plan = LaunchPlan::build(&req).unwrap();
        let at = setting_sources_at(&plan.argv).expect("the start has the arguments");
        assert_eq!(plan.argv[at - 2..at], ["--permission-mode", "acceptEdits"]);
        assert_eq!(at + 3, plan.argv.len() - 1);
        assert_eq!(plan.argv.last(), plan.prompt.as_ref());
        assert_eq!(plan.exec.as_ref().map(|exec| &exec.argv), Some(&plan.argv));
        assert_eq!(
            arg_after(&plan.argv, "--mcp-config"),
            Some("/etc/bdm/mcp.json")
        );
        assert!(plan.settings["hooks"]["SessionStart"].is_array());
        assert!(plan.settings["sandbox"]["enabled"].as_bool().unwrap());

        // A resume of the session gets the same arguments, at the end.
        req.mode = LaunchMode::Resume;
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(arg_after(&plan.argv, "--resume"), Some(UUID));
        assert_eq!(setting_sources_at(&plan.argv), Some(plan.argv.len() - 3));
        assert!(plan.settings["hooks"]["SessionStart"].is_array());

        // Without the sandbox (`--no-sandbox`), Claude Code loads all sources.
        req.sandbox = None;
        for mode in [LaunchMode::Start, LaunchMode::Resume] {
            req.mode = mode;
            let plan = LaunchPlan::build(&req).unwrap();
            assert!(!plan.argv.iter().any(|arg| arg == "--setting-sources"));
            assert!(!plan.argv.iter().any(|arg| arg == "--strict-mcp-config"));
        }

        // A project session never has a sandbox, so it loads all sources.
        req.sandbox = Some(&rules);
        req.bead_id = "";
        req.session_name = "bdm-root-repo";
        for mode in [LaunchMode::Start, LaunchMode::Resume] {
            req.mode = mode;
            let plan = LaunchPlan::build(&req).unwrap();
            assert_eq!(setting_sources_at(&plan.argv), None);
            assert!(plan.settings["hooks"]["SessionStart"].is_array());
        }

        // The configured arguments cannot select the setting sources of a
        // sandboxed session. Without the sandbox, their value stays.
        let wide = AgentConfig {
            args: vec!["--setting-sources".to_string(), "user,project".to_string()],
            ..AgentConfig::default()
        };
        let mut req = request(&def, &wide, &paths, &brief, LaunchMode::Start);
        req.sandbox = Some(&rules);
        match LaunchPlan::build(&req) {
            Err(CoreError::SandboxRefused { key, value }) => {
                assert_eq!(
                    (key.as_str(), value.as_str()),
                    ("agents.claude.args", "--setting-sources")
                );
            }
            other => panic!("{other:?}"),
        }
        req.sandbox = None;
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(
            arg_after(&plan.argv, "--setting-sources"),
            Some("user,project")
        );
        assert_eq!(setting_sources_at(&plan.argv), None);
    }

    #[test]
    fn the_dolt_server_of_the_server_mode_opens_only_with_a_rule() {
        let socket = BdServer::Socket(vec![
            PathBuf::from("/tmp/dolt.sock"),
            PathBuf::from("/private/tmp/dolt.sock"),
        ]);
        let port = BdServer::Port {
            host: "127.0.0.1".to_owned(),
            port: Some(3307),
        };
        let remote = BdServer::Port {
            host: "db.example".to_owned(),
            port: Some(3307),
        };
        let claude = claude();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        let check = |def: &AgentDef, server: Option<&BdServer>, allowed: bool, os: &str| {
            match check_bd_server_on(def, server, allowed, os) {
                Ok(()) => None,
                Err(err @ CoreError::SandboxBdServer { .. }) => Some(err.to_string()),
                Err(other) => panic!("{other:?}"),
            }
        };
        // The embedded mode, and an agent without a sandbox, always pass.
        for def in [&claude, &codex, &opencode] {
            assert_eq!(check(def, None, false, "linux"), None);
        }
        assert_eq!(check(&opencode, Some(&port), false, "macos"), None);

        // The global settings allow the server only on macOS.
        assert_eq!(check(&claude, Some(&socket), true, "macos"), None);
        assert_eq!(check(&claude, Some(&port), true, "macos"), None);
        let cases = [
            (
                &claude,
                &socket,
                false,
                "macos",
                "with the Unix socket /tmp/dolt.sock, and the sandbox of Claude Code allows only the Unix sockets of agent.sandbox_sockets. Start with --no-sandbox, or add the socket to agent.sandbox_sockets in the global configuration file.",
            ),
            (
                &claude,
                &socket,
                true,
                "linux",
                "with the Unix socket /tmp/dolt.sock, and the sandbox of Claude Code on linux cannot allow one Unix socket. Start with --no-sandbox.",
            ),
            (
                &claude,
                &port,
                false,
                "macos",
                "with the port 127.0.0.1:3307, and the sandbox of Claude Code can connect to a local port only when it can connect to all local ports. Start with --no-sandbox, start the Dolt server on a Unix socket of agent.sandbox_sockets, or set agent.sandbox_local_ports = true in the global configuration file.",
            ),
            (
                &claude,
                &port,
                true,
                "linux",
                "the sandbox of Claude Code on linux cannot connect to a local port. Start with --no-sandbox.",
            ),
            (
                &claude,
                &remote,
                true,
                "macos",
                "the sandbox of Claude Code blocks the connection to a Dolt server on another machine. Start with --no-sandbox.",
            ),
            (
                &codex,
                &socket,
                true,
                "macos",
                "the sandbox of Codex on macos cannot allow one Unix socket. Start with --no-sandbox.",
            ),
            (
                &codex,
                &port,
                true,
                "macos",
                "the sandbox of Codex on macos cannot connect to a local port. Start with --no-sandbox.",
            ),
        ];
        for (i, (def, server, allowed, os, expected)) in cases.into_iter().enumerate() {
            let message =
                check(def, Some(server), allowed, os).unwrap_or_else(|| panic!("case {i} passed"));
            assert!(
                message.starts_with("the workspace uses the bd server mode with "),
                "case {i}: {message}"
            );
            assert!(message.contains(expected), "case {i}: {message}");
        }
    }

    #[test]
    fn a_sandboxed_plan_allows_the_socket_or_the_local_ports_of_the_dolt_server() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Server mode");
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let network = |rules: &SandboxRules| {
            let mut req = req;
            req.sandbox = Some(rules);
            LaunchPlan::build(&req).map(|plan| plan.settings["sandbox"]["network"].clone())
        };

        let server = BdServer::Socket(vec![
            PathBuf::from("/tmp/dolt.sock"),
            PathBuf::from("/private/tmp/dolt.sock"),
        ]);
        let other = SandboxRules {
            unix_sockets: vec!["/run/other.sock".to_owned()],
            bd_server: Some(server.clone()),
            ..rules()
        };
        assert!(matches!(
            network(&other),
            Err(CoreError::SandboxBdServer { .. })
        ));
        let socket = SandboxRules {
            unix_sockets: vec!["/private/tmp/dolt.sock".to_owned()],
            bd_server: Some(server),
            ..rules()
        };
        let expected = json!({
            "allowedDomains": ["crates.io"],
            "allowUnixSockets": ["/private/tmp/dolt.sock"],
        });
        if std::env::consts::OS == "macos" {
            assert_eq!(network(&socket).unwrap(), expected);
        } else {
            assert!(matches!(
                network(&socket),
                Err(CoreError::SandboxBdServer { .. })
            ));
        }

        let port = BdServer::Port {
            host: "localhost".to_owned(),
            port: None,
        };
        let closed = SandboxRules {
            bd_server: Some(port.clone()),
            ..rules()
        };
        assert!(matches!(
            network(&closed),
            Err(CoreError::SandboxBdServer { .. })
        ));
        let open = SandboxRules {
            bd_server: Some(port),
            local_ports: true,
            ..rules()
        };
        let expected = json!({
            "allowedDomains": ["crates.io"],
            "allowUnixSockets": [],
            "allowLocalBinding": true,
        });
        if std::env::consts::OS == "macos" {
            assert_eq!(network(&open).unwrap(), expected);
        } else {
            assert!(matches!(
                network(&open),
                Err(CoreError::SandboxBdServer { .. })
            ));
        }

        // The local ports also open without the bd server mode, for another
        // local service of the operator.
        let service = SandboxRules {
            local_ports: true,
            ..rules()
        };
        assert_eq!(network(&service).unwrap(), expected);
        assert_eq!(
            network(&rules()).unwrap(),
            json!({ "allowedDomains": ["crates.io"], "allowUnixSockets": [] })
        );

        // A project session has no sandbox, so the server needs no rule.
        req.bead_id = "";
        req.session_name = "bdm-root-repo";
        req.sandbox = Some(&closed);
        assert!(LaunchPlan::build(&req).is_ok());
    }

    #[test]
    fn local_port_settings_merge_into_the_settings() {
        let mut target = json!({ "a": { "b": 1, "c": [1] }, "d": 1 });
        merge_value(
            &mut target,
            json!({ "a": { "c": [2], "e": true }, "f": "x" }),
        );
        assert_eq!(
            target,
            json!({ "a": { "b": 1, "c": [2], "e": true }, "d": 1, "f": "x" })
        );
    }

    #[test]
    fn a_sandboxed_start_refuses_what_turns_off_the_permission_checks() {
        let def = claude();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("T");
        let rules = rules();
        let configs = [
            AgentConfig {
                permission_mode: Some("bypassPermissions".to_string()),
                ..AgentConfig::default()
            },
            AgentConfig {
                args: vec!["--dangerously-skip-permissions".to_string()],
                ..AgentConfig::default()
            },
            AgentConfig {
                args: vec!["--allow-dangerously-skip-permissions".to_string()],
                ..AgentConfig::default()
            },
        ];
        let expected = [
            ("agents.claude.permission_mode", "bypassPermissions"),
            ("agents.claude.args", "--dangerously-skip-permissions"),
            ("agents.claude.args", "--allow-dangerously-skip-permissions"),
        ];
        for (config, (key, value)) in configs.iter().zip(expected) {
            let mut req = request(&def, config, &paths, &brief, LaunchMode::Resume);
            req.sandbox = Some(&rules);
            match LaunchPlan::build(&req) {
                Err(CoreError::SandboxRefused { key: k, value: v }) => {
                    assert_eq!((k.as_str(), v.as_str()), (key, value));
                }
                other => panic!("{other:?}"),
            }
            assert!(matches!(
                check_sandbox(&def, config),
                Err(CoreError::SandboxRefused { .. })
            ));
            // Without the sandbox (`--no-sandbox`) the start goes on.
            req.sandbox = None;
            assert!(LaunchPlan::build(&req).is_ok());
        }

        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        let config = AgentConfig::default();
        let mut req = request(&opencode, &config, &paths, &brief, LaunchMode::Start);
        req.sandbox = Some(&rules);
        match LaunchPlan::build(&req) {
            Err(err @ CoreError::NoSandbox { .. }) => {
                assert!(
                    err.to_string()
                        .starts_with("the OpenCode agent has no sandbox")
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// The `-c` values of a sandboxed Codex plan after `--no-daemon -a
    /// never`, parsed back from TOML, by key.
    fn codex_config(argv: &[String]) -> toml::Table {
        let start = argv.iter().position(|a| a == "--no-daemon").unwrap();
        assert_eq!(argv[start + 1..start + 3], ["--ask-for-approval", "never"]);
        let mut table = toml::Table::new();
        for pair in argv[start + 3..].chunks(2) {
            if pair[0] != "-c" {
                break;
            }
            let (key, value) = pair[1].split_once('=').unwrap();
            let parsed: toml::Table = toml::from_str(&format!("x = {value}")).unwrap();
            assert!(table.insert(key.to_owned(), parsed["x"].clone()).is_none());
        }
        table
    }

    #[test]
    fn the_packed_refs_note_ends_the_system_prompt_at_a_start_and_a_resume() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("T");
        let mut rules = rules();
        rules.write_locks = vec!["/repo/.git/packed-refs.lock".to_owned()];
        rules.write_file_entries = vec!["/repo/.git/packed-refs.lock/.git".to_owned()];
        let note = rules.packed_refs_note().unwrap();
        for mode in [LaunchMode::Start, LaunchMode::Resume] {
            let mut req = request(&def, &config, &paths, &brief, mode);
            req.sandbox = Some(&rules);
            let plan = LaunchPlan::build(&req).unwrap();
            assert_eq!(plan.system_prompt, format!("{}\n\n{note}", system_prompt()));
            // Without the sandbox, git can make the lock.
            req.sandbox = None;
            let plan = LaunchPlan::build(&req).unwrap();
            assert_eq!(plan.system_prompt, system_prompt());
        }
    }

    #[test]
    fn a_sandboxed_codex_plan_selects_the_permission_profile() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let config = AgentConfig {
            args: vec!["-m".to_string(), "o3".to_string()],
            ..AgentConfig::default()
        };
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let mut rules = rules();
        // A path in two lists: the denied write and the write win.
        rules.read.push("/repo/.beads/config.yaml".to_owned());
        rules.read.push("/repo/.beads".to_owned());
        // Codex gets the entries of the ancestors, not the home directory.
        rules.deny_read_entries = ["/home/u/.ssh", "/home/u/.zshrc", "/repo/.git/objects"]
            .map(str::to_owned)
            .to_vec();
        rules.write_file_entries = vec!["/repo/.beads.gate.lock/.git".to_owned()];
        rules.env.push("CODEX_HOME".to_owned());
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        req.sandbox = Some(&rules);
        let plan = LaunchPlan::build(&req).unwrap();

        let argv = &plan.argv;
        assert_eq!(argv[..5], ["codex", "-m", "o3", "-c", argv[4].as_str()]);
        assert!(argv[4].starts_with("developer_instructions="));
        let prompt = render_prompt(DEFAULT_PROMPT, "bdtest-hkd.2", "bead/bdtest-hkd.2", &brief);
        let prompt = noted(&prompt);
        assert_eq!(argv[argv.len() - 2..], ["--".to_string(), prompt]);
        assert!(!argv.iter().any(|a| a == "--sandbox"));
        let expected: toml::Table = toml::from_str(
            r#"
            default_permissions = "beadmux"
            [permissions.beadmux]
            extends = ":workspace"
            network.enabled = false
            [permissions.beadmux.filesystem]
            ":root" = "read"
            "/repo" = "write"
            "/repo/.beads/config.yaml" = "read"
            "/repo/.beads" = "write"
            "/repo/.git/objects" = "write"
            "/repo/.beads.gate.lock/.git" = "write"
            "/home/u/repo" = "read"
            "/home/u/.cargo" = "read"
            "/home/u/.ssh" = "deny"
            "/home/u/.zshrc" = "deny"
            [projects."/repo"]
            trust_level = "untrusted"
            "#,
        )
        .unwrap();
        assert_eq!(codex_config(argv), expected);
        // The configuration values come before the prompt, in one `-c`
        // element each.
        assert_eq!(argv.len(), 5 + 3 + 6 + 2);
        assert_eq!(
            plan.exec.as_ref().map(|exec| exec.pass.clone()),
            Some(vec![
                "ANTHROPIC_API_KEY".to_string(),
                "CODEX_HOME".to_string()
            ])
        );
        assert!(plan.settings.get("sandbox").is_none());

        // A resume puts the sandbox arguments after `resume`, so they win
        // over the configured arguments before it.
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Resume);
        req.sandbox = Some(&rules);
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(plan.argv[..5], ["codex", "-m", "o3", "resume", "--last"]);
        assert_eq!(codex_config(&plan.argv), expected);
        assert_eq!(plan.prompt, None);
    }

    #[test]
    fn a_sandboxed_codex_start_refuses_the_network_proxy() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("T");
        let rules = rules();
        let cases = [
            (vec!["--enable", "network_proxy"], "network_proxy"),
            (vec!["--enable=network_proxy"], "--enable=network_proxy"),
            (
                vec!["-c", "features.network_proxy=true"],
                "features.network_proxy=true",
            ),
            (
                vec!["-c", "features={network_proxy=true}"],
                "features={network_proxy=true}",
            ),
        ];
        for (args, value) in cases {
            let config = AgentConfig {
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                ..AgentConfig::default()
            };
            for mode in [LaunchMode::Start, LaunchMode::Resume] {
                let mut req = request(&def, &config, &paths, &brief, mode);
                req.sandbox = Some(&rules);
                match LaunchPlan::build(&req) {
                    Err(CoreError::SandboxRefused { key, value: v }) => {
                        assert_eq!((key.as_str(), v.as_str()), ("agents.codex.args", value));
                    }
                    other => panic!("{args:?}: {other:?}"),
                }
                // Without the sandbox (`--no-sandbox`), the arguments stay.
                req.sandbox = None;
                let plan = LaunchPlan::build(&req).unwrap();
                assert_eq!(plan.argv[1..=args.len()], args, "{args:?}");
            }
            assert!(matches!(
                check_sandbox(&def, &config),
                Err(CoreError::SandboxRefused { .. })
            ));
        }
    }

    #[test]
    fn untrusted_title_stays_one_argument() {
        let def = claude();
        let config = AgentConfig {
            prompt: "{title}".to_string(),
            ..AgentConfig::default()
        };
        let paths = Paths::new("/cfg", "/data");
        let mut req = LaunchRequest {
            def: &def,
            config: &config,
            paths: &paths,
            bead_id: "x.1",
            bead: &BeadBrief::title_only(
                "--dangerously-skip-permissions\n$(rm -rf ~) {id} '\u{1b}[2J",
            ),
            session_name: "bdm-x_1",
            agent_session_id: Some(UUID),
            project_root: Path::new("/repo"),
            workspace: Path::new("/repo/.beads"),
            bdm_exe: Path::new("/bdm"),
            tmux_socket: None,
            bd: None,
            mode: LaunchMode::Start,
            sandbox: None,
            root_lock: None,
            review: None,
            wrapper: &[],
            wrapper_bdm: None,
            no_prompt: false,
            project_prompt: None,
            branch: None,
            model: None,
            effort: None,
            owner: None,
            promotion: None,
            permitted: None,
        };
        let plan = LaunchPlan::build(&req).unwrap();
        let last = plan.argv.last().unwrap();
        let prompt = with_heavy_note(
            " --dangerously-skip-permissions $(rm -rf ~) {id} ' [2J",
            Path::new("/bdm"),
        )
        .unwrap();
        assert_eq!(last, &prompt);
        assert!(
            !plan
                .argv
                .iter()
                .any(|a| a == "--dangerously-skip-permissions")
        );

        req.session_name = "../x";
        assert!(matches!(
            LaunchPlan::build(&req),
            Err(CoreError::InvalidSessionName(_))
        ));
    }

    #[test]
    fn a_wrapped_bead_session_runs_agent_exec_after_the_wrapper() {
        let def = claude();
        let config = AgentConfig {
            prompt: "{title}".to_string(),
            ..AgentConfig::default()
        };
        let paths = Paths::new("/cfg", "/data");
        let title = "it's \"a\" $(rm -rf ~)\nnext `id`";
        let brief = BeadBrief::title_only(title);
        let wrapper = ["limactl", "shell", "my vm", "--"].map(str::to_owned);
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        req.wrapper = &wrapper;
        let plan = LaunchPlan::build(&req).unwrap();
        let exec_path = paths.session_plan_file(req.session_name);
        let mut expected = wrapper.to_vec();
        expected.extend([
            "/usr/local/bin/bdm".to_owned(),
            AGENT_EXEC_COMMAND.to_owned(),
            "--plan".to_owned(),
            exec_path.to_str().unwrap().to_owned(),
        ]);
        assert_eq!(plan.pane_argv, expected);
        for arg in &plan.pane_argv {
            assert!(!arg.contains("$(") && !arg.contains('\n') && !arg.contains('"'));
            assert!(!arg.contains("rm -rf"), "{arg}");
        }
        // The bead text is only in the plan file.
        let exec = plan.exec.as_ref().unwrap();
        assert_eq!(exec.argv, plan.argv);
        assert!(exec.argv.iter().any(|arg| arg.contains("$(rm -rf ~)")));
        // Without `agent.wrapper_bdm`, the hook commands inside the wrapper
        // use the absolute path of `bdm` on the host.
        assert_eq!(
            plan.settings,
            hook_settings(&def, Path::new("/usr/local/bin/bdm"), None).unwrap()
        );

        // `agent.wrapper_bdm` gives the absolute path inside the wrapper, for
        // the pane and for the hook commands.
        let inner = Path::new("/opt/bdm/bin/bdm");
        req.wrapper_bdm = Some(inner);
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(plan.pane_argv[wrapper.len()], "/opt/bdm/bin/bdm");
        assert_eq!(plan.settings, hook_settings(&def, inner, None).unwrap());
        let text = serde_json::to_string(&plan.settings).unwrap();
        assert!(text.contains("/opt/bdm/bin/bdm"), "{text}");

        // A relative path, or a path that the agent can write, is an error.
        req.wrapper_bdm = Some(Path::new("bdm"));
        assert!(matches!(
            LaunchPlan::build(&req),
            Err(CoreError::InvalidConfig { .. })
        ));
        req.wrapper_bdm = Some(Path::new("/repo/bin/bdm"));
        assert!(matches!(
            LaunchPlan::build(&req),
            Err(CoreError::WrapperBdmWritable { .. })
        ));
        req.wrapper_bdm = None;

        // A project session never has a wrapper.
        req.bead_id = "";
        let project = LaunchPlan::build(&req).unwrap();
        assert_eq!(project.pane_argv, project.argv);
        assert!(project.exec.is_none());
    }

    #[test]
    fn a_wrapped_review_without_a_bead_runs_agent_exec_after_the_wrapper() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let review = ReviewBrief {
            number: 7,
            head_oid: "a".repeat(40),
            ..ReviewBrief::default()
        };
        let wrapper = ["limactl", "shell", "vm", "--"].map(str::to_owned);
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        req.bead_id = "";
        req.session_name = "bdm-pr7-repo";
        req.review = Some(ReviewTarget::PullRequest(&review));
        req.wrapper = &wrapper;
        let plan = LaunchPlan::build(&req).unwrap();
        let exec_path = paths.session_plan_file(req.session_name);
        let mut expected = wrapper.to_vec();
        expected.extend([
            "/usr/local/bin/bdm".to_owned(),
            AGENT_EXEC_COMMAND.to_owned(),
            "--plan".to_owned(),
            exec_path.to_str().unwrap().to_owned(),
        ]);
        assert_eq!(plan.pane_argv, expected);
        assert_eq!(plan.exec.as_ref().map(|exec| &exec.argv), Some(&plan.argv));
    }

    #[test]
    fn a_wrapped_session_refuses_a_bdm_in_a_sandbox_write_path() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("T");
        let wrapper = ["env", "A=1"].map(str::to_owned);
        let mut rules = rules();
        rules.write.push("/home/u/.local/bin".to_owned());
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        req.wrapper = &wrapper;
        req.sandbox = Some(&rules);
        req.wrapper_bdm = Some(Path::new("/home/u/.local/bin/bdm"));
        match LaunchPlan::build(&req) {
            Err(CoreError::WrapperBdmWritable { dir, .. }) => {
                assert_eq!(dir, PathBuf::from("/home/u/.local/bin"));
            }
            other => panic!("{other:?}"),
        }
        req.wrapper_bdm = Some(Path::new("/opt/bdm/bin/bdm"));
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(plan.pane_argv[wrapper.len()], "/opt/bdm/bin/bdm");
    }

    #[test]
    fn no_wrapper_keeps_the_pane_command() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("T");
        let req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(plan.pane_argv, plan.argv);
        assert!(plan.exec.is_none());
        assert_eq!(
            plan.settings,
            hook_settings(&def, req.bdm_exe, None).unwrap()
        );

        let rules = rules();
        let sandboxed = LaunchPlan::build(&LaunchRequest {
            sandbox: Some(&rules),
            ..req
        })
        .unwrap();
        let exec_path = paths.session_plan_file(req.session_name);
        assert_eq!(
            sandboxed.pane_argv,
            vec![
                "/usr/local/bin/bdm",
                "agent-exec",
                "--plan",
                exec_path.to_str().unwrap()
            ]
        );
    }

    fn request<'a>(
        def: &'a AgentDef,
        config: &'a AgentConfig,
        paths: &'a Paths,
        brief: &'a BeadBrief,
        mode: LaunchMode,
    ) -> LaunchRequest<'a> {
        LaunchRequest {
            def,
            config,
            paths,
            bead_id: "bdtest-hkd.2",
            bead: brief,
            session_name: "bdm-bdtest-hkd_2",
            agent_session_id: Some(UUID),
            project_root: Path::new("/repo"),
            workspace: Path::new("/repo/.beads"),
            bdm_exe: Path::new("/usr/local/bin/bdm"),
            tmux_socket: None,
            bd: None,
            mode,
            sandbox: None,
            root_lock: None,
            review: None,
            wrapper: &[],
            wrapper_bdm: None,
            no_prompt: false,
            project_prompt: None,
            branch: None,
            model: None,
            effort: None,
            owner: None,
            promotion: None,
            permitted: None,
        }
    }

    fn epic_brief(issue_type: &str) -> BeadBrief {
        BeadBrief {
            title: "Sandbox".to_owned(),
            issue_type: issue_type.to_owned(),
            content: Some(BeadContent {
                description: "Sandbox the agents.".to_owned(),
                ..BeadContent::default()
            }),
            claimed: true,
            earlier_work: false,
            note: None,
        }
    }

    #[test]
    fn a_start_in_the_worktree_of_an_earlier_session_tells_the_agent_to_keep_the_work() {
        let (def, config) = (claude(), AgentConfig::default());
        let mut brief = epic_brief("task");
        let plain = start_prompt(&def, &config, &brief);
        assert!(!plain.contains("earlier agent session"), "{plain}");
        let (plain, _) = plain.split_once("\n\nHeavy commands: ").unwrap();
        brief.earlier_work = true;
        let note = start_prompt(&def, &config, &brief);
        assert!(note.starts_with(plain), "{note}");
        assert!(
            note.contains("Do not discard, reset or stash them."),
            "{note}"
        );
        brief.note = Some("Fix the failed test.\n".to_owned());
        let correction = start_prompt(&def, &config, &brief);
        assert!(
            correction.contains("\n\nFix the failed test.\n\n"),
            "{correction}"
        );
    }

    fn start_prompt(def: &AgentDef, config: &AgentConfig, brief: &BeadBrief) -> String {
        let paths = Paths::new("/cfg", "/data");
        let req = request(def, config, &paths, brief, LaunchMode::Start);
        LaunchPlan::build(&req).unwrap().prompt.unwrap()
    }

    #[test]
    fn an_epic_gets_the_epic_prompt_and_other_types_the_prompt() {
        let def = claude();
        let config = AgentConfig::default();
        let epic = epic_brief("epic");
        let epic_template = def.epic_prompt.as_deref().unwrap();
        assert_eq!(
            start_prompt(&def, &config, &epic),
            noted(&render_prompt(
                epic_template,
                "bdtest-hkd.2",
                "bead/bdtest-hkd.2",
                &epic
            ))
        );
        assert!(start_prompt(&def, &config, &epic).starts_with("You coordinate epic"));
        for issue_type in ["task", "bug", "feature", "chore", ""] {
            let brief = epic_brief(issue_type);
            assert_eq!(
                start_prompt(&def, &config, &brief),
                noted(&render_prompt(
                    DEFAULT_PROMPT,
                    "bdtest-hkd.2",
                    "bead/bdtest-hkd.2",
                    &brief
                )),
                "{issue_type}"
            );
        }
        // A resume never gets a prompt.
        let paths = Paths::new("/cfg", "/data");
        let req = request(&def, &config, &paths, &epic, LaunchMode::Resume);
        assert_eq!(LaunchPlan::build(&req).unwrap().prompt, None);
    }

    #[test]
    fn the_configured_epic_prompt_replaces_the_default() {
        let config = AgentConfig {
            prompt: "task {id}".to_owned(),
            epic_prompt: Some("epic {id} \"{title}\" {missing}".to_owned()),
            ..AgentConfig::default()
        };
        let epic = epic_brief("epic");
        for id in ["claude", "codex"] {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            assert_eq!(
                start_prompt(&def, &config, &epic),
                noted("epic bdtest-hkd.2 \"Sandbox\" {missing}"),
                "{id}"
            );
            assert_eq!(
                start_prompt(&def, &config, &epic_brief("task")),
                noted("task bdtest-hkd.2")
            );
        }
    }

    #[test]
    fn an_agent_without_an_epic_prompt_gets_the_sequential_default() {
        let config = AgentConfig::default();
        let epic = epic_brief("epic");
        for id in ["codex", "opencode"] {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            assert_eq!(def.epic_prompt, None, "{id}");
            assert_eq!(prompt_template(&def, &config, &epic), DEFAULT_EPIC_PROMPT);
            assert_eq!(
                prompt_template(&def, &config, &epic_brief("bug")),
                DEFAULT_PROMPT
            );
        }
    }

    /// The rendered default epic prompts. The text tells the agent the
    /// whole protocol, so a change of the text shows in the review.
    #[test]
    fn the_default_epic_prompts_render_the_protocol() {
        let mut epic = epic_brief("epic");
        epic.content = Some(BeadContent {
            description: "Sandbox the agents.".to_owned(),
            acceptance_criteria: "Each agent runs in a sandbox.".to_owned(),
            comment_count: 1,
            ..BeadContent::default()
        });
        let claude = claude();
        let config = AgentConfig::default();
        insta::assert_snapshot!("claude_epic_prompt", start_prompt(&claude, &config, &epic));
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        insta::assert_snapshot!(
            "sequential_epic_prompt",
            start_prompt(&codex, &config, &epic)
        );
    }

    #[test]
    fn codex_plans_have_no_session_id_and_resume_the_last_session() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let config = AgentConfig {
            permission_mode: Some("workspace-write".to_string()),
            ..AgentConfig::default()
        };
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let plan = LaunchPlan::build(&req).unwrap();
        let prompt = render_prompt(DEFAULT_PROMPT, "bdtest-hkd.2", "bead/bdtest-hkd.2", &brief);
        let prompt = noted(&prompt);
        let instructions = format!("developer_instructions={}", toml_string(&system_prompt()));
        assert_eq!(
            plan.argv,
            vec![
                "codex".to_string(),
                "-c".to_string(),
                instructions.clone(),
                "--sandbox".to_string(),
                "workspace-write".to_string(),
                "--".to_string(),
                prompt,
            ]
        );
        assert_eq!(plan.agent_session_id, None);
        // The value after `=` is one TOML string with the exact text.
        let value = instructions.trim_start_matches("developer_instructions=");
        let parsed: toml::Table = toml::from_str(&format!("x = {value}")).unwrap();
        assert_eq!(parsed["x"].as_str(), Some(system_prompt().as_str()));

        // A resume of a record without an agent session id.
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Resume);
        req.agent_session_id = None;
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(
            plan.argv,
            vec![
                "codex".to_string(),
                "resume".to_string(),
                "--last".to_string(),
                "-c".to_string(),
                instructions,
                "--sandbox".to_string(),
                "workspace-write".to_string(),
            ]
        );
        assert_eq!(plan.prompt, None);
    }

    #[test]
    fn opencode_plans_have_the_prompt_flag_and_resume_the_found_session() {
        let def = AgentDef::builtin("opencode").unwrap().unwrap();
        let config = AgentConfig {
            args: vec!["--model".to_string(), "x/y".to_string()],
            permission_mode: Some("ignored".to_string()),
            ..AgentConfig::default()
        };
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::title_only("Session store");
        let req = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let plan = LaunchPlan::build(&req).unwrap();
        let prompt = render_prompt(DEFAULT_PROMPT, "bdtest-hkd.2", "bead/bdtest-hkd.2", &brief);
        let prompt = noted(&prompt);
        assert_eq!(
            plan.argv,
            vec![
                "opencode".to_string(),
                "--model".to_string(),
                "x/y".to_string(),
                format!("--prompt={prompt}"),
            ]
        );
        assert_eq!(plan.agent_session_id, None);
        assert_eq!(plan.settings, json!({ "hooks": {} }));

        // A resume of the session id that bdm found after the start.
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Resume);
        req.agent_session_id = Some("ses_dbcbbc96cffe909Gt17990mrAk");
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(
            plan.argv,
            vec![
                "opencode".to_string(),
                "--model".to_string(),
                "x/y".to_string(),
                "--session".to_string(),
                "ses_dbcbbc96cffe909Gt17990mrAk".to_string(),
            ]
        );
        assert_eq!(
            plan.agent_session_id.as_deref(),
            Some("ses_dbcbbc96cffe909Gt17990mrAk")
        );
        assert_eq!(plan.prompt, None);

        req.agent_session_id = None;
        assert!(matches!(
            LaunchPlan::build(&req),
            Err(CoreError::NoAgentSessionId(name)) if name == "bdm-bdtest-hkd_2"
        ));
    }

    #[test]
    fn an_agent_without_resume_args_cannot_resume() {
        let mut def = AgentDef::builtin("opencode").unwrap().unwrap();
        def.launch.resume_args.clear();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let req = request(&def, &config, &paths, &brief, LaunchMode::Resume);
        match LaunchPlan::build(&req) {
            Err(CoreError::ResumeNotSupported { name, agent }) => {
                assert_eq!(
                    (name.as_str(), agent.as_str()),
                    ("bdm-bdtest-hkd_2", "OpenCode")
                );
            }
            other => panic!("unexpected result {other:?}"),
        }
    }

    #[test]
    fn the_older_uuid_placeholder_still_resumes() {
        let mut def = claude();
        def.launch.resume_args = vec!["--resume".to_string(), "{uuid}".to_string()];
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let req = request(&def, &config, &paths, &brief, LaunchMode::Resume);
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(&plan.argv[1..3], ["--resume", UUID]);
    }

    #[test]
    fn a_claude_resume_needs_the_agent_session_id() {
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let mut req = request(&def, &config, &paths, &brief, LaunchMode::Resume);
        req.agent_session_id = None;
        assert!(matches!(
            LaunchPlan::build(&req),
            Err(CoreError::NoAgentSessionId(name)) if name == "bdm-bdtest-hkd_2"
        ));
        req.mode = LaunchMode::Start;
        assert!(matches!(
            LaunchPlan::build(&req),
            Err(CoreError::NoAgentSessionId(_))
        ));
        req.agent_session_id = Some(UUID);
        let plan = LaunchPlan::build(&req).unwrap();
        assert_eq!(plan.agent_session_id.as_deref(), Some(UUID));
    }

    #[test]
    fn toml_strings_keep_the_text() {
        for text in [
            "plain",
            "",
            "a \"quoted\" \\ back\\slash",
            "two\nlines\tand tab\r",
            "bell\u{7} esc\u{1b} del\u{7f} ünïcode ❯",
            "\"\nnotify = [\"x\"]",
        ] {
            let value = toml_string(text);
            let parsed: toml::Table = toml::from_str(&format!("x = {value}")).unwrap();
            assert_eq!(parsed.len(), 1, "{value}");
            assert_eq!(parsed["x"].as_str(), Some(text), "{value}");
            assert!(!value.contains('\n'));
        }
    }

    #[test]
    fn placeholders_expand_in_one_pass() {
        let vars = [("id", "{title}"), ("title", "T")];
        assert_eq!(expand_placeholders("{id}/{title}", &vars), "{title}/T");
        assert_eq!(expand_placeholders("{x} {id", &vars), "{x} {id");
        assert_eq!(expand_placeholders("{{id}}", &vars), "{{title}}");
        assert_eq!(expand_placeholders("ü{title}ö", &vars), "üTö");
        let brief = BeadBrief::title_only("t");
        assert_eq!(render_prompt("a {id}\n\n", "1", "bead/1", &brief), "a 1");
    }

    #[test]
    fn shell_quote_cases() {
        assert_eq!(shell_quote("/usr/bin/bdm"), "/usr/bin/bdm");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("$HOME"), "'$HOME'");
        assert_eq!(shell_quote("A=B"), "'A=B'");
        assert_eq!(shell_quote("~/bin"), "'~/bin'");
    }

    #[test]
    fn write_settings_creates_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let def = claude();
        let config = AgentConfig::default();
        let paths = Paths::new(dir.path().join("c"), dir.path().join("d"));
        let plan = LaunchPlan::build(&LaunchRequest {
            def: &def,
            config: &config,
            paths: &paths,
            bead_id: "x.1",
            bead: &BeadBrief::title_only("T"),
            session_name: "bdm-x_1",
            agent_session_id: Some(UUID),
            project_root: dir.path(),
            workspace: dir.path(),
            bdm_exe: Path::new("/bdm"),
            tmux_socket: None,
            bd: None,
            mode: LaunchMode::Start,
            sandbox: None,
            root_lock: None,
            review: None,
            wrapper: &[],
            wrapper_bdm: None,
            no_prompt: false,
            project_prompt: None,
            branch: None,
            model: None,
            effort: None,
            owner: None,
            promotion: None,
            permitted: None,
        })
        .unwrap();
        plan.write_files().unwrap();
        let written: Value =
            serde_json::from_slice(&std::fs::read(&plan.settings_path).unwrap()).unwrap();
        assert_eq!(written, plan.settings);
        assert!(
            plan.settings_path
                .starts_with(dir.path().join("d/sessions/bdm-x_1"))
        );
        assert!(!plan.exec_path.exists());

        // A sandboxed plan writes the plan file. A later plan without the
        // sandbox deletes it.
        let rules = rules();
        let sandboxed = LaunchPlan::build(&LaunchRequest {
            def: &def,
            config: &config,
            paths: &paths,
            bead_id: "x.1",
            bead: &BeadBrief::title_only("T"),
            session_name: "bdm-x_1",
            agent_session_id: Some(UUID),
            project_root: dir.path(),
            workspace: dir.path(),
            bdm_exe: Path::new("/bdm"),
            tmux_socket: None,
            bd: None,
            mode: LaunchMode::Start,
            sandbox: Some(&rules),
            root_lock: None,
            review: None,
            wrapper: &[],
            wrapper_bdm: None,
            no_prompt: false,
            project_prompt: None,
            branch: None,
            model: None,
            effort: None,
            owner: None,
            promotion: None,
            permitted: None,
        })
        .unwrap();
        sandboxed.write_files().unwrap();
        assert_eq!(
            Some(ExecPlan::read(&sandboxed.exec_path).unwrap()),
            sandboxed.exec
        );
        plan.write_files().unwrap();
        assert!(!plan.exec_path.exists());
    }

    /// Runs each hook command through `sh -c` with a fake `bdm` at a path
    /// with a space and a single quote, and checks the arguments.
    #[test]
    fn hook_commands_survive_sh_with_a_strange_path() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("my tools/it's here");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join("bdm $(x)");
        let out = dir.path().join("args.txt");
        beadmux_testutil::write_executable(
            &exe,
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"$ARGS_OUT\"\n",
        );

        let def = claude();
        let lock = root_lock(LockProgram::Bubblewrap("/usr/bin/bwrap".into()));
        let settings = hook_settings(&def, &exe, Some(&lock)).unwrap();
        for hook in &def.hooks {
            let group = settings["hooks"][&hook.event]
                .as_array()
                .unwrap()
                .iter()
                .find(|g| g.get("matcher").and_then(Value::as_str) == hook.matcher.as_deref())
                .unwrap();
            let command = group["hooks"][0]["command"].as_str().unwrap();
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .env("ARGS_OUT", &out)
                .status()
                .unwrap();
            assert!(status.success(), "{command}");
            let text = std::fs::read_to_string(&out).unwrap();
            let args: Vec<&str> = text.lines().collect();
            assert_eq!(args[0], "hook");
            let parsed = HookArgs::parse(&args[1..]);
            assert_eq!(parsed.event.as_deref(), Some(hook.event.as_str()));
            assert_eq!(parsed.status, Some(hook.status));
            assert_eq!(parsed.waiting_tools, hook.waiting_tools);
            assert_eq!(parsed.edit_tools, hook.edit_tools);
            if hook.locked_only || !hook.edit_tools.is_empty() {
                assert_eq!(parsed.locked_root.as_deref(), Some("/repo/my project"));
                assert_eq!(parsed.writable.len(), lock.writable.len());
            }
        }
    }

    fn root_lock(program: LockProgram) -> RootLock {
        RootLock {
            program,
            root: "/repo/my project".into(),
            writable: vec![
                "/repo/my project/.beads".into(),
                "/repo/my project/.git".into(),
            ],
        }
    }

    #[test]
    fn a_locked_project_session_runs_in_the_outer_sandbox() {
        let config = AgentConfig::default();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let lock = root_lock(LockProgram::Bubblewrap("/usr/bin/bwrap".into()));
        for id in ["claude", "codex", "opencode"] {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            for mode in [LaunchMode::Start, LaunchMode::Resume] {
                let open = project_request(&def, &config, &paths, &brief, mode);
                let locked = LaunchPlan::build(&LaunchRequest {
                    root_lock: Some(&lock),
                    ..open
                })
                .unwrap();
                let open = LaunchPlan::build(&open).unwrap();
                let outer = lock.argv().unwrap();
                assert_eq!(locked.pane_argv[..outer.len()], outer, "{id}");
                assert_eq!(locked.pane_argv[outer.len()..], locked.argv, "{id}");
                assert_eq!(open.pane_argv, open.argv, "{id}");
                assert_eq!(locked.exec, None, "{id}");
                // Codex without its own sandbox starts only in the lock.
                let mode_of = |argv: &[String]| {
                    let at = argv.iter().position(|arg| arg == "--sandbox")?;
                    argv.get(at + 1).cloned()
                };
                let (inside, outside) = match id {
                    "codex" => (Some("danger-full-access"), Some("workspace-write")),
                    _ => (None, None),
                };
                assert_eq!(mode_of(&locked.argv).as_deref(), inside, "{id}");
                assert_eq!(mode_of(&open.argv).as_deref(), outside, "{id}");
            }
        }
    }

    #[test]
    fn a_locked_session_gets_the_note_also_with_a_custom_text_and_as_a_helper() {
        let def = claude();
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let lock = root_lock(LockProgram::Bubblewrap("/usr/bin/bwrap".into()));
        for text in ["Custom rules.", ""] {
            let config = AgentConfig {
                project_system_prompt: text.to_owned(),
                ..AgentConfig::default()
            };
            let req = LaunchRequest {
                root_lock: Some(&lock),
                ..project_request(&def, &config, &paths, &brief, LaunchMode::Start)
            };
            let prompt = LaunchPlan::build(&req).unwrap().system_prompt;
            assert!(prompt.starts_with(text), "{prompt}");
            let note = prompt[text.len()..].trim_start();
            insta::allow_duplicates! {
                insta::assert_snapshot!(note, @r#"This session is locked: the files in the project root are read-only for you and your commands, except in .beads, .git and .bdm. A write there fails with "Read-only file system" or "Operation not permitted". Do not work around it. For work that changes files, create or select a bead and run bdm start <bead id>. For a direct change in the project root, ask the operator to unlock this session (key U in bdm). To pull the project root, run /usr/local/bin/bdm pull-root: the operator approves it in bdm."#);
            }
            let helper = LaunchRequest {
                owner: Some("bdm-root-repo"),
                ..req
            };
            let prompt = LaunchPlan::build(&helper).unwrap().system_prompt;
            insta::allow_duplicates! {
                insta::assert_snapshot!(prompt, @r#"This session is locked: the files in the project root are read-only for you and your commands, except in .beads, .git and .bdm. A write there fails with "Read-only file system" or "Operation not permitted". Do not work around it. When files must change, say so in your result."#);
            }
        }
        // A bead session ignores the lock.
        let config = AgentConfig::default();
        let bead = request(&def, &config, &paths, &brief, LaunchMode::Start);
        let locked = LaunchRequest {
            root_lock: Some(&lock),
            ..bead
        };
        assert_eq!(
            LaunchPlan::build(&locked).unwrap(),
            LaunchPlan::build(&bead).unwrap()
        );
    }

    #[test]
    fn the_hooks_of_a_locked_session_know_the_locked_paths() {
        let lock = root_lock(LockProgram::Bubblewrap("/usr/bin/bwrap".into()));
        let command = |event: &str, lock: Option<&RootLock>| {
            let settings = hook_settings(&claude(), Path::new("/bdm"), lock).unwrap();
            settings["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .map(str::to_owned)
        };
        insta::assert_snapshot!(command("PreToolUse", Some(&lock)).unwrap(), @"/bdm hook --event PreToolUse --status running --waiting-tool AskUserQuestion --edit-tool Edit --edit-tool MultiEdit --edit-tool Write --edit-tool NotebookEdit --locked-root '/repo/my project' --writable '/repo/my project/.beads' --writable '/repo/my project/.git'");
        insta::assert_snapshot!(command("PostToolUseFailure", Some(&lock)).unwrap(), @"/bdm hook --event PostToolUseFailure --status running --locked-root '/repo/my project' --writable '/repo/my project/.beads' --writable '/repo/my project/.git'");
        assert_eq!(command("PostToolUseFailure", None), None);
        assert_eq!(command("Stop", Some(&lock)), command("Stop", None));
        assert!(
            !command("PreToolUse", None)
                .unwrap()
                .contains("--locked-root")
        );
    }

    /// The plan of a validation session of `def` with a sandbox.
    fn checks_plan(def: &AgentDef, config: &AgentConfig, wrapper: &[String]) -> LaunchPlan {
        let paths = Paths::new("/cfg", "/data");
        let brief = BeadBrief::default();
        let checks = ChecksBrief {
            run: "run-0000000b".to_owned(),
            head_oid: "c".repeat(40),
            checks: Vec::new(),
            voyage: false,
        };
        let rules = rules();
        let mut req = request(def, config, &paths, &brief, LaunchMode::Start);
        req.bead_id = "";
        req.session_name = "bdm-checks-run-0000000b";
        req.review = Some(ReviewTarget::Checks(&checks));
        req.sandbox = Some(&rules);
        req.owner = Some("bdm-root-repo");
        req.wrapper = wrapper;
        req.wrapper_bdm = Some(Path::new("/vm/it's/bdm"));
        LaunchPlan::build(&req).unwrap()
    }

    #[test]
    fn a_validation_session_gets_the_command_that_runs_the_checks() {
        let config = AgentConfig::default();
        let plan = checks_plan(&claude(), &config, &[]);
        let prompt = plan.prompt.clone().unwrap();
        assert!(
            prompt.contains("\n   /usr/local/bin/bdm run-checks\n"),
            "{prompt}"
        );
        assert!(prompt.contains(&"c".repeat(40)) && prompt.contains("run-0000000b"));
        // The result is the file of the checks, not a text of the model.
        assert!(!prompt.contains("result.md"), "{prompt}");
        assert!(
            plan.argv
                .iter()
                .any(|arg| arg.starts_with("You run the checks"))
        );
        // Inside a wrapper, `bdm` has another path.
        let plan = checks_plan(&claude(), &config, &["vm".to_owned()]);
        let prompt = plan.prompt.unwrap();
        assert!(
            prompt.contains("\n   '/vm/it'\\''s/bdm' run-checks\n"),
            "{prompt}"
        );
    }

    #[test]
    fn only_a_plan_that_forces_a_sandbox_can_run_checks() {
        let config = AgentConfig::default();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        for def in [&claude(), &codex] {
            let plan = checks_plan(def, &config, &[]);
            assert!(plan.enforced_sandbox().is_ok(), "{}", def.id);
            // A plan without `bdm agent-exec` has no sandbox.
            let mut off = plan.clone();
            off.exec = None;
            assert!(off.enforced_sandbox().is_err());
            // An argument that turns the sandbox off, also from a wrapper.
            for arg in [
                "--dangerously-skip-permissions",
                "--yolo",
                "--sandbox=danger-full-access",
                "sandbox_mode=\"danger-full-access\"",
                "bypassPermissions",
            ] {
                let mut wide = plan.clone();
                wide.exec.as_mut().unwrap().argv.insert(1, arg.to_owned());
                assert!(wide.enforced_sandbox().is_err(), "{arg}");
            }
        }
        let plan = checks_plan(&claude(), &config, &[]);
        for (key, value) in [
            ("enabled", json!(false)),
            ("failIfUnavailable", json!(false)),
            ("allowUnsandboxedCommands", json!(true)),
            ("excludedCommands", json!(["cargo *"])),
        ] {
            let mut wide = plan.clone();
            wide.settings["sandbox"][key] = value;
            assert!(wide.enforced_sandbox().is_err(), "{key}");
        }
        // The agent does not get the settings file.
        let mut other = plan.clone();
        other.settings_path = PathBuf::from("/other.json");
        assert!(other.enforced_sandbox().is_err());

        let plan = checks_plan(&codex, &config, &[]);
        for (old, new) in [
            ("default_permissions=", "other="),
            ("permissions=", "other="),
            ("never", "on-request"),
        ] {
            let mut wide = plan.clone();
            for arg in &mut wide.exec.as_mut().unwrap().argv {
                if arg.starts_with(old) {
                    *arg = arg.replacen(old, new, 1);
                }
            }
            assert!(wide.enforced_sandbox().is_err(), "{old}");
        }
    }

    #[test]
    fn a_validation_needs_an_agent_with_an_enforced_sandbox() {
        let config = AgentConfig::default();
        let claude = claude();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        let reason = |def: &AgentDef, config: &AgentConfig, sandbox: bool| match check_validation(
            def, config, sandbox,
        ) {
            Ok(()) => None,
            Err(CoreError::ValidationSandbox { agent, reason }) => {
                assert_eq!(agent, def.id);
                Some(reason)
            }
            Err(_) => panic!("the error is not ValidationSandbox"),
        };
        for def in [&claude, &codex] {
            assert_eq!(reason(def, &config, true), None);
            let off = reason(def, &config, false).unwrap();
            assert!(off.contains("the sandbox is off"));
        }
        let none = reason(&opencode, &config, true).unwrap();
        assert!(none.contains("no sandbox"));
        let wide = AgentConfig {
            args: vec!["--dangerously-skip-permissions".to_owned()],
            ..AgentConfig::default()
        };
        assert!(reason(&claude, &wide, true).is_some());
        // A definition whose sandbox table has no known form.
        let mut custom = claude.clone();
        custom.id = "custom".to_owned();
        custom.command = "custom".to_owned();
        custom.sandbox = opencode.sandbox.clone();
        assert!(reason(&custom, &config, true).is_some());
    }
}
