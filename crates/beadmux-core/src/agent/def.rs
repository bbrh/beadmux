//! Agent definitions, loaded from TOML.
//!
//! The built-in files `agents/claude.toml`, `agents/codex.toml` and
//! `agents/opencode.toml` are in the binary. A user file
//! `<config>/agents/<id>.toml` replaces the built-in definition with the same id.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agent::hook::{HookInput, HookStatus};
use crate::agent::models::ModelFormat;
use crate::agent::status::PaneStatus;
use crate::capacity::Source;
use crate::config::is_env_name;
use crate::error::{CoreError, Result, io_err};
use crate::paths::Paths;

const BUILTIN: &[(&str, &str)] = &[
    ("claude", include_str!("../../agents/claude.toml")),
    ("codex", include_str!("../../agents/codex.toml")),
    ("opencode", include_str!("../../agents/opencode.toml")),
];

/// An agent definition: how to start an agent, how to install its hooks and
/// how to read its status.
///
/// The TOML format:
///
/// ```toml
/// id = "claude"                     # [a-z0-9_-]+, equal to the file name
/// name = "Claude Code"
/// command = "claude"
/// install_hint = "npm install -g @anthropic-ai/claude-code"   # optional
/// epic_prompt = '''You coordinate epic {id}...'''  # optional
///
/// [launch]                          # each value is a list of argv elements
/// session_id_args = ["--session-id", "{uuid}"]               # optional
/// session_list_args = ["session", "list", "--format", "json"]  # optional
/// resume_args = ["--resume", "{session_id}"]                 # optional
/// settings_args = ["--settings", "{path}"]                   # optional
/// system_prompt_args = ["--append-system-prompt", "{text}"]  # optional
/// plugin_dir_args = ["--plugin-dir", "{path}"]               # optional
/// permission_mode_args = ["--permission-mode", "{mode}"]     # optional
/// project_permission_mode = "default"                        # optional
/// locked_permission_mode = "danger-full-access"              # optional, for a locked session
/// model_args = ["--model", "{model}"]                        # optional
/// model_flags = ["--model", "-m"]                            # optional, needs model_args
/// effort_args = ["--effort", "{effort}"]                     # optional
/// efforts = ["low", "medium", "high"]                        # needed with effort_args
/// prompt_args = ["{prompt}"]                                 # default ["{prompt}"]
///
/// [models]                          # optional, needs launch.model_args
/// args = ["debug", "models"]        # `<command> <args>` writes the model list
/// stdin = "..."                     # optional input of the command
/// format = "codex"                  # claude, codex or lines
///
/// [capacity]                        # optional: the source of the usage limits
/// source = "codex-app-server"       # or claude-status-line
/// args = ["app-server"]             # `<command> <args>`, only for codex-app-server
///
/// [[hooks]]                         # one entry per matcher group
/// event = "PreToolUse"              # the hook event name of the agent
/// matcher = "Bash"                  # optional, given to the agent as is
/// status = "running"                # running, waiting, idle or exited
/// waiting_tools = ["AskUserQuestion"]   # optional: "waiting" for these tools
/// edit_tools = ["Edit", "Write"]    # optional: a locked session refuses them in locked paths
/// locked_only = false               # optional: only for a locked session
///
/// [sandbox]                         # optional: the sandbox of a bead session
/// refused_permission_modes = ["bypassPermissions"]
/// refused_args = ["--dangerously-skip-permissions"]
/// refused_config = []               # config keys that args cannot set
/// config_flags = { "--enable" = "features.{value}=true" }  # flags that set a config key
/// domains = []                      # network domains of each sandboxed session
/// env = []                          # more variables that pass `bdm agent-exec`
/// args = []                         # more arguments of a sandboxed start
/// ignored_files = [".mcp.json"]     # project files that a sandboxed session does not load
/// mount_points = [".mcp.json"]      # empty files of the sandbox that a state check does not count
/// config_args = ["-c", "{key}={value}"]  # needed with [sandbox.config]
/// unix_socket_systems = ["macos"]   # needed with {unix_sockets}
/// local_port_systems = ["macos"]    # needed with [sandbox.local_port_settings]
/// nested_read_systems = ["macos"]   # optional, needs {deny_read_entries}
/// program_read_systems = ["linux"]  # optional
/// [sandbox.settings.sandbox]        # merged into the settings file
/// enabled = true
/// filesystem.allowWrite = ["{write_paths}"]
/// network.allowUnixSockets = ["{unix_sockets}"]
/// [sandbox.local_port_settings.sandbox]  # with agent.sandbox_local_ports
/// network.allowLocalBinding = true
/// [sandbox.config]                  # each key: config_args, value as TOML
/// default_permissions = "beadmux"
///
/// [pane]
/// last_lines = 15                   # default region of the pane rules
///
/// [start_screen]                    # optional, see StartScreenDef
/// contains_all = ["my agent v"]
/// input_prefix = "›"
///
/// [[pane_rules]]                    # the first match wins, case is ignored
/// status = "waiting"                # running, waiting or idle
/// contains_any = ["do you want to proceed?"]  # one of these strings
/// contains_all = []                 # and all of these strings
/// last_lines = 15                   # optional, overrides [pane]
/// ```
///
/// A placeholder in a launch element is replaced in one pass, so a value that
/// contains a placeholder name is not expanded again.
///
/// `session_id_args` give a new session the new UUID `{uuid}` from `bdm`.
/// Without them, the agent selects its own session id. Then
/// `session_list_args` can tell `bdm` how to find that id after the start:
/// `<command> <session_list_args>` runs in the working directory of the
/// session and writes a JSON array of objects with `id`, `directory` and
/// `created` (milliseconds since the Unix epoch), the format of
/// `opencode session list --format json`. Without both, the record of the
/// session has no agent session id.
///
/// `{session_id}` in `resume_args` is the agent session id of the record.
/// `{uuid}` is an older name of it. `resume_args` without `{session_id}`
/// tell the agent to find the session itself, for example the last session
/// of the working directory (`codex resume --last`). Without `resume_args`,
/// the agent cannot resume. `system_prompt_args` can use `{text_toml}`
/// instead of `{text}`: the text as a TOML string, for an agent that reads
/// the value of a flag as TOML.
///
/// `model_args` give the model that the operator selected. `model_flags` are
/// the flags that can give a model in the configured `args`. A start with a
/// selected model removes these flags and their values from `args`, because
/// an agent can refuse two models. `[models]` ([`ModelsDef`]) tells how to
/// get the list of the models for the start window. Without it, the model
/// comes only from `agents.<id>.model` and from `bdm start --model`.
///
/// `[sandbox]` tells how a bead agent session starts in a sandbox
/// ([`SandboxDef`]). Without it, the agent cannot start with the sandbox on.
///
/// `epic_prompt` is the default prompt template for a bead of the type
/// `epic`, with the placeholders of the prompt ([`crate::agent::prompt`]).
/// `agents.<id>.epic_prompt` in the configuration replaces it. Without both,
/// the agent gets [`crate::config::DEFAULT_EPIC_PROMPT`]. The text can use
/// features of one agent, for example the subagents of Claude Code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDef {
    /// The id, for example `claude`.
    pub id: String,
    /// The display name.
    pub name: String,
    /// The default program. The configuration can replace it.
    pub command: String,
    /// The text that tells the user how to install the agent.
    #[serde(default)]
    pub install_hint: Option<String>,
    /// The default prompt template for an epic. `None` uses
    /// [`crate::config::DEFAULT_EPIC_PROMPT`].
    #[serde(default)]
    pub epic_prompt: Option<String>,
    /// The launch arguments.
    pub launch: LaunchDef,
    /// The command that lists the models of the agent. `None`: `bdm` does
    /// not know the models.
    #[serde(default)]
    pub models: Option<ModelsDef>,
    /// The source of the usage limits. `None`: `bdm` does not read them.
    /// Only the definitions with an id of [`crate::capacity::Provider`] use
    /// it.
    #[serde(default)]
    pub capacity: Option<CapacityDef>,
    /// The pane rule defaults.
    #[serde(default)]
    pub pane: PaneDef,
    /// The screen before the agent submits its start prompt. `None`: an idle
    /// pane always gives the status `Idle`.
    #[serde(default)]
    pub start_screen: Option<StartScreenDef>,
    /// The hook events and their agent status.
    #[serde(default)]
    pub hooks: Vec<HookDef>,
    /// The pane rules, in order.
    #[serde(default)]
    pub pane_rules: Vec<PaneRule>,
    /// The sandbox of a bead agent session. `None`: the agent has no
    /// sandbox.
    #[serde(default)]
    pub sandbox: Option<SandboxDef>,
}

/// The list placeholders of [`SandboxDef::settings`] and
/// [`SandboxDef::config`]. In an array, an element that is one of these
/// strings expands to the list of `bdm`. In a table, a key that is one of
/// these strings expands to one key for each element of the list, with the
/// same value. `{workdir}` is a list with one element: the working
/// directory of the session. `{unix_sockets}` is the setting
/// `agent.sandbox_sockets`, with the real paths.
///
/// When two keys of a table are equal, a literal key wins, then the first
/// placeholder in this order. The order follows the rules of
/// [`crate::agent::sandbox::SandboxRules`]: a denied write wins over a
/// write, a write includes a read, and a read wins over a denied read.
pub const SANDBOX_LIST_PLACEHOLDERS: [&str; 9] = [
    "{workdir}",
    "{deny_write_paths}",
    "{write_paths}",
    WRITE_FILE_ENTRIES_PLACEHOLDER,
    "{read_paths}",
    "{deny_read_paths}",
    DENY_READ_ENTRIES_PLACEHOLDER,
    "{domains}",
    "{unix_sockets}",
];

/// The placeholder of the protected names of Codex below the write paths that
/// are files ([`crate::agent::sandbox::SandboxRules::write_file_entries`]).
/// `bdm` fills this list only on Linux.
pub const WRITE_FILE_ENTRIES_PLACEHOLDER: &str = "{write_file_entries}";

/// The placeholder of the deny list without the ancestors of the working
/// directory ([`crate::agent::sandbox::SandboxRules::deny_read_entries`]).
/// `bdm` lists the directories for this list only when the sandbox of the
/// agent uses the placeholder.
pub const DENY_READ_ENTRIES_PLACEHOLDER: &str = "{deny_read_entries}";

/// The placeholder of the Unix sockets of `agent.sandbox_sockets`.
pub const UNIX_SOCKETS_PLACEHOLDER: &str = "{unix_sockets}";

/// The `[sandbox]` table of an agent definition (ARCHITECTURE 8.13). It
/// needs `settings`, `config` or `args`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxDef {
    /// The settings that `bdm` adds to the settings file of a sandboxed
    /// session, next to `hooks`. The list placeholders
    /// ([`SANDBOX_LIST_PLACEHOLDERS`]) expand.
    #[serde(default)]
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The configuration values of a sandboxed start. For each key, the
    /// start gets `config_args` with `{key}` and `{value}`: the value as one
    /// inline TOML value, after the list placeholders expand.
    #[serde(default)]
    pub config: serde_json::Map<String, serde_json::Value>,
    /// The argument template of one key of `config`.
    #[serde(default)]
    pub config_args: Vec<String>,
    /// The arguments of a sandboxed start, before the `config` arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// The files and directories of the project, relative to the project
    /// root, that a sandboxed session of the agent does not load, for
    /// example because `args` turn them off. `bdm doctor` names the ones
    /// that exist.
    #[serde(default)]
    pub ignored_files: Vec<String>,
    /// The names of the mount point files of the sandbox, relative to the
    /// working directory of the session. While a command runs, the sandbox
    /// can make an empty file at each name that does not exist, for a path
    /// that the command cannot write. A state check does not count such a
    /// file ([`crate::worktree::mount_point_files`]).
    #[serde(default)]
    pub mount_points: Vec<String>,
    /// Network domains that each sandboxed session of the agent can reach.
    #[serde(default)]
    pub domains: Vec<String>,
    /// The names of the variables that a sandboxed session of the agent
    /// gets from the environment of `bdm agent-exec`, next to
    /// [`crate::agent::exec::BASE_ENV`].
    #[serde(default)]
    pub env: Vec<String>,
    /// Permission modes that turn off or widen the sandbox, so a sandboxed
    /// start refuses them.
    #[serde(default)]
    pub refused_permission_modes: Vec<String>,
    /// Arguments that turn off or widen the sandbox, refused in the same
    /// way. An argument also matches in the form `<argument>=<value>`, and
    /// a short option `-x` also with an attached value `-x<value>`.
    #[serde(default)]
    pub refused_args: Vec<String>,
    /// Configuration keys that turn off or widen the sandbox. A sandboxed
    /// start refuses an argument that sets one of them or a key below it:
    /// `<key>=<value>` or `<key>.<name>=<value>`, also after `--<flag>=` or
    /// a short option `-x` or `-x=`. It also refuses an argument that sets
    /// a table above the key, for example `<table>={...}`, because the
    /// table can contain the key.
    #[serde(default)]
    pub refused_config: Vec<String>,
    /// Flags that set a configuration key. The value is the equivalent
    /// `<key>=<value>` argument, with `{value}` for the value of the flag,
    /// for example `"--enable" = "features.{value}=true"`. `refused_config`
    /// applies to the equivalent argument of `<flag> <value>` and
    /// `<flag>=<value>`, and for a short flag `-x` also of `-x<value>`.
    #[serde(default)]
    pub config_flags: BTreeMap<String, String>,
    /// The systems (values of `std::env::consts::OS`) where the
    /// `{unix_sockets}` placeholder lets a command connect to the listed
    /// Unix sockets. On other systems, a workspace whose Dolt server uses a
    /// socket refuses a sandboxed start.
    #[serde(default)]
    pub unix_socket_systems: Vec<String>,
    /// The settings that `bdm` merges into `settings` when the global
    /// setting `agent.sandbox_local_ports` is on. These settings can open
    /// all local ports.
    #[serde(default)]
    pub local_port_settings: serde_json::Map<String, serde_json::Value>,
    /// The systems where `local_port_settings` let a command connect to a
    /// local port.
    #[serde(default)]
    pub local_port_systems: Vec<String>,
    /// The systems where a read path below a denied path of
    /// `{deny_read_entries}` opens: the narrower path wins. On the other
    /// systems the deny wins, so the list has no entry above a read path
    /// ([`crate::agent::sandbox::SandboxRules::add_deny_read_entries`]).
    #[serde(default)]
    pub nested_read_systems: Vec<String>,
    /// The systems where the sandbox starts the program of the agent again
    /// inside the sandbox. There, a program below the home directory gets a
    /// read rule for its file and for the targets of its symbolic links
    /// ([`crate::agent::sandbox::program_read_paths`]).
    #[serde(default)]
    pub program_read_systems: Vec<String>,
}

impl SandboxDef {
    /// True when a read path below a denied path opens on the system `os`
    /// (a value of `std::env::consts::OS`).
    pub fn nested_read(&self, os: &str) -> bool {
        self.nested_read_systems.iter().any(|system| system == os)
    }

    /// True when the sandbox must read the program of the agent on the
    /// system `os`.
    pub fn reads_program(&self, os: &str) -> bool {
        self.program_read_systems.iter().any(|system| system == os)
    }

    /// True when `settings` or `config` has the list placeholder
    /// `placeholder`, as an array element or as a table key.
    pub fn uses(&self, placeholder: &str) -> bool {
        fn has(value: &serde_json::Value, placeholder: &str) -> bool {
            match value {
                serde_json::Value::String(text) => text == placeholder,
                serde_json::Value::Array(items) => items.iter().any(|item| has(item, placeholder)),
                serde_json::Value::Object(map) => map
                    .iter()
                    .any(|(key, item)| key == placeholder || has(item, placeholder)),
                _ => false,
            }
        }
        self.settings
            .values()
            .chain(self.config.values())
            .any(|value| has(value, placeholder))
    }

    /// The first configured argument or permission mode that this sandbox
    /// refuses, as (key, value). `args` are the values of
    /// `agents.<id>.args`, `mode` the value of `agents.<id>.permission_mode`.
    pub fn refused<'a>(
        &self,
        args: &'a [String],
        mode: Option<&'a str>,
    ) -> Option<(&'static str, &'a str)> {
        let refused_mode = |value: &str| {
            self.refused_permission_modes.iter().any(|refused| {
                value == refused
                    || value
                        .split_once('=')
                        .is_some_and(|(_, after)| after == refused)
            })
        };
        if let Some(mode) = mode.filter(|mode| refused_mode(mode)) {
            return Some(("permission_mode", mode));
        }
        let refused_key = |text: &str| self.refused_config.iter().any(|key| sets_key(text, key));
        args.iter()
            .enumerate()
            .find_map(|(index, arg)| {
                let arg = arg.as_str();
                let refused = refused_mode(arg)
                    || self.refused_args.iter().any(|refused| {
                        let short = refused.len() == 2 && !refused.starts_with("--");
                        arg.strip_prefix(refused.as_str())
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('=') || short)
                    })
                    || config_texts(arg).any(refused_key);
                if refused {
                    return Some(arg);
                }
                // The element with the value of the flag is the refused one.
                let next = args.get(index + 1).map(String::as_str);
                self.config_flags.iter().find_map(|(flag, template)| {
                    let (value, element) = flag_value(arg, next, flag)?;
                    refused_key(&template.replace("{value}", value)).then_some(element)
                })
            })
            .map(|arg| ("args", arg))
    }

    fn validate(&self, has_settings_args: bool) -> std::result::Result<(), String> {
        if self.settings.is_empty() && self.config.is_empty() && self.args.is_empty() {
            return Err("sandbox needs settings, config or args".to_string());
        }
        if !self.settings.is_empty() && !has_settings_args {
            return Err("sandbox.settings needs launch.settings_args".to_string());
        }
        if self.settings.contains_key("hooks") || self.local_port_settings.contains_key("hooks") {
            return Err("sandbox.settings cannot set hooks".to_string());
        }
        if !self.local_port_settings.is_empty() && !has_settings_args {
            return Err("sandbox.local_port_settings needs launch.settings_args".to_string());
        }
        if self.local_port_settings.is_empty() != self.local_port_systems.is_empty() {
            return Err(
                "sandbox.local_port_settings and sandbox.local_port_systems need each other"
                    .to_string(),
            );
        }
        let uses_sockets = self
            .settings
            .values()
            .chain(self.config.values())
            .any(|value| has_placeholder(value, UNIX_SOCKETS_PLACEHOLDER));
        if uses_sockets == self.unix_socket_systems.is_empty() {
            return Err(
                "sandbox.unix_socket_systems and the placeholder {unix_sockets} need each other"
                    .to_string(),
            );
        }
        if !self.nested_read_systems.is_empty() && !self.uses(DENY_READ_ENTRIES_PLACEHOLDER) {
            return Err(
                "sandbox.nested_read_systems needs the placeholder {deny_read_entries}".to_string(),
            );
        }
        let template_ok = ["{key}", "{value}"]
            .iter()
            .all(|p| self.config_args.iter().any(|arg| arg.contains(p)));
        match (self.config.is_empty(), self.config_args.is_empty()) {
            (true, true) => {}
            (false, false) if template_ok => {}
            _ => {
                return Err(
                    "sandbox.config and sandbox.config_args with {key} and {value} need each other"
                        .to_string(),
                );
            }
        }
        let lists = [
            ("args", &self.args),
            ("ignored_files", &self.ignored_files),
            ("mount_points", &self.mount_points),
            ("domains", &self.domains),
            ("env", &self.env),
            ("refused_permission_modes", &self.refused_permission_modes),
            ("refused_args", &self.refused_args),
            ("refused_config", &self.refused_config),
            ("unix_socket_systems", &self.unix_socket_systems),
            ("local_port_systems", &self.local_port_systems),
            ("nested_read_systems", &self.nested_read_systems),
            ("program_read_systems", &self.program_read_systems),
        ];
        for (name, list) in lists {
            if list.iter().any(|value| value.trim().is_empty()) {
                return Err(format!("sandbox.{name} has an empty element"));
            }
        }
        if let Some(name) = self.env.iter().find(|name| !is_env_name(name)) {
            return Err(format!(
                "sandbox.env has {name:?}, which is not a variable name"
            ));
        }
        for (flag, template) in &self.config_flags {
            if !is_flag(flag) {
                return Err(format!(
                    "sandbox.config_flags has {flag:?}, which is not a flag"
                ));
            }
            if !template.contains("{value}") || !template.contains('=') {
                return Err(format!(
                    "sandbox.config_flags.{flag} needs {{value}} and = in {template:?}"
                ));
            }
        }
        let plain_relative = |path: &String| {
            Path::new(path)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        };
        for (name, list) in [
            ("ignored_files", &self.ignored_files),
            ("mount_points", &self.mount_points),
        ] {
            if let Some(path) = list.iter().find(|p| !plain_relative(p)) {
                return Err(format!(
                    "sandbox.{name} has {path:?}, which is not a relative path without . and .."
                ));
            }
        }
        let tables = [
            ("settings", &self.settings),
            ("config", &self.config),
            ("local_port_settings", &self.local_port_settings),
        ];
        for (table, map) in tables {
            for (key, value) in map {
                if is_placeholder(key) {
                    return Err(format!(
                        "sandbox.{table} has the placeholder {key} as a top key"
                    ));
                }
                check_sandbox_placeholders(table, value, false)?;
            }
        }
        Ok(())
    }
}

/// The texts of `arg` that can be a `<key>=<value>` argument: `arg`, and the
/// value after `--<flag>=`, `-x` or `-x=`.
fn config_texts(arg: &str) -> impl Iterator<Item = &str> {
    let attached = if arg.starts_with("--") {
        arg.split_once('=').map(|(_, value)| value)
    } else if arg.starts_with('-') {
        arg.get(2..)
            .map(|rest| rest.strip_prefix('=').unwrap_or(rest))
    } else {
        None
    };
    [Some(arg), attached].into_iter().flatten()
}

/// True when `text`, a `<key>=<value>` argument, sets `key`, a key below
/// it, or a table above it. The agent can trim the key, so spaces do not
/// help.
fn sets_key(text: &str, key: &str) -> bool {
    let text = text.trim_start();
    let sets = |path: &str, ends: &[char]| {
        text.strip_prefix(path)
            .is_some_and(|rest| rest.trim_start().starts_with(ends))
    };
    sets(key, &['=', '.'])
        || key
            .match_indices('.')
            .any(|(end, _)| sets(&key[..end], &['=']))
}

/// True for the name of a flag, for example `-m` or `--model`.
fn is_flag(text: &str) -> bool {
    text.len() >= 2 && text.starts_with('-') && !text.contains(char::is_whitespace)
}

/// The value of `flag` in `arg`, or in `next` when `arg` is the flag only,
/// and the element that has the value: `--flag value`, `--flag=value`, and
/// for a short flag also `-xvalue`.
fn flag_value<'a>(arg: &'a str, next: Option<&'a str>, flag: &str) -> Option<(&'a str, &'a str)> {
    let rest = arg.strip_prefix(flag)?;
    if rest.is_empty() {
        return next.map(|value| (value, value));
    }
    let short = flag.len() == 2 && !flag.starts_with("--");
    match rest.strip_prefix('=') {
        Some(value) => Some((value, arg)),
        None if short => Some((rest, arg)),
        None => None,
    }
}

/// True when `placeholder` is a string or a key in `value`.
fn has_placeholder(value: &serde_json::Value, placeholder: &str) -> bool {
    use serde_json::Value;
    match value {
        Value::String(text) => text == placeholder,
        Value::Array(items) => items.iter().any(|item| has_placeholder(item, placeholder)),
        Value::Object(map) => map
            .iter()
            .any(|(key, item)| key == placeholder || has_placeholder(item, placeholder)),
        _ => false,
    }
}

fn is_placeholder(text: &str) -> bool {
    text.starts_with('{') && text.ends_with('}')
}

/// A string or a key of the form `{name}` must be one of
/// [`SANDBOX_LIST_PLACEHOLDERS`]. A string placeholder must be an array
/// element.
fn check_sandbox_placeholders(
    table: &str,
    value: &serde_json::Value,
    in_array: bool,
) -> std::result::Result<(), String> {
    use serde_json::Value;
    let known = |text: &str| {
        if SANDBOX_LIST_PLACEHOLDERS.contains(&text) {
            Ok(())
        } else {
            Err(format!(
                "sandbox.{table} has the unknown placeholder {text}"
            ))
        }
    };
    match value {
        Value::String(text) if is_placeholder(text) => {
            known(text)?;
            if !in_array {
                return Err(format!("sandbox.{table} has {text} outside an array"));
            }
            Ok(())
        }
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| check_sandbox_placeholders(table, item, true)),
        Value::Object(map) => map.iter().try_for_each(|(key, item)| {
            if is_placeholder(key) {
                known(key)?;
            }
            check_sandbox_placeholders(table, item, false)
        }),
        _ => Ok(()),
    }
}

/// The `[launch]` table of an agent definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchDef {
    /// Arguments that give a new session its id, with `{uuid}`. Empty
    /// means that the agent selects its own session id.
    #[serde(default)]
    pub session_id_args: Vec<String>,
    /// Arguments of the command that lists the sessions of the agent as
    /// JSON, so that `bdm` can find the id that the agent selected. Empty
    /// means that `bdm` does not look for it.
    #[serde(default)]
    pub session_list_args: Vec<String>,
    /// Arguments for a resume, with or without `{session_id}`. Empty means
    /// that the agent cannot resume.
    #[serde(default)]
    pub resume_args: Vec<String>,
    /// Arguments that give the settings file, with `{path}`. Empty means
    /// that the agent gets no settings file, so it can have no hooks.
    #[serde(default)]
    pub settings_args: Vec<String>,
    /// Arguments that give the system prompt, with `{text}` or
    /// `{text_toml}`. Empty means no system prompt.
    #[serde(default)]
    pub system_prompt_args: Vec<String>,
    /// Arguments that give the plugin directory of a project session, with
    /// `{path}`. Empty means that the agent gets no plugin.
    #[serde(default)]
    pub plugin_dir_args: Vec<String>,
    /// Arguments that give the permission mode, with `{mode}`. Empty means
    /// that the configured permission mode is ignored.
    #[serde(default)]
    pub permission_mode_args: Vec<String>,
    /// The permission mode of a project session, a mode with the normal
    /// permission checks. A project session ignores the configured `args`
    /// and `permission_mode`, so they cannot turn off these checks. `None`
    /// gives no flag: the agent uses its own settings.
    #[serde(default)]
    pub project_permission_mode: Option<String>,
    /// The permission mode of a locked project session (ARCHITECTURE 8.29),
    /// for an agent whose own sandbox cannot start inside the outer sandbox.
    /// `None`: `project_permission_mode`.
    #[serde(default)]
    pub locked_permission_mode: Option<String>,
    /// Arguments that give the model, with `{model}`. Empty means that the
    /// agent has no model choice.
    #[serde(default)]
    pub model_args: Vec<String>,
    /// The flags that give a model in the configured `args`, for example
    /// `--model` and `-m` ([`LaunchDef::args_without_model`]).
    #[serde(default)]
    pub model_flags: Vec<String>,
    /// Arguments that give the effort, with `{effort}`. Empty means that
    /// the agent has no effort levels.
    #[serde(default)]
    pub effort_args: Vec<String>,
    /// The effort levels that the agent accepts, in the order of the start
    /// window. Empty only without `effort_args`.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// Arguments that give the prompt, with `{prompt}`. They come last.
    #[serde(default = "default_prompt_args")]
    pub prompt_args: Vec<String>,
}

impl LaunchDef {
    /// True when the agent gets its session id from `bdm`.
    pub fn takes_session_id(&self) -> bool {
        !self.session_id_args.is_empty()
    }

    /// True when `bdm` finds the session id that the agent selected.
    pub fn finds_session_id(&self) -> bool {
        !self.session_list_args.is_empty()
    }

    /// True when the agent can resume a session.
    pub fn can_resume(&self) -> bool {
        !self.resume_args.is_empty()
    }

    /// True when a resume needs the agent session id of the record.
    pub fn resume_needs_session_id(&self) -> bool {
        self.resume_args
            .iter()
            .any(|a| SESSION_ID_PLACEHOLDERS.iter().any(|p| a.contains(p)))
    }

    /// True when the agent can get a model from `bdm`.
    pub fn takes_model(&self) -> bool {
        !self.model_args.is_empty()
    }

    /// The configured `args` without the `model_flags` and their values:
    /// `--flag value`, `--flag=value`, and for a short flag also `-xvalue`.
    pub fn args_without_model(&self, args: &[String]) -> Vec<String> {
        let mut kept = Vec::with_capacity(args.len());
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if self.model_flags.contains(arg) {
                rest.next();
            } else if !self
                .model_flags
                .iter()
                .any(|flag| flag_value(arg, None, flag).is_some())
            {
                kept.push(arg.clone());
            }
        }
        kept
    }
}

/// The `[models]` table of an agent definition: the command that lists the
/// models that the agent can use, with the account and the settings of the
/// user ([`crate::agent::models`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelsDef {
    /// The arguments of the command. It must not send a prompt to a model.
    pub args: Vec<String>,
    /// The text that the command gets on its standard input. `None`: the
    /// command gets no input.
    #[serde(default)]
    pub stdin: Option<String>,
    /// The format of the output.
    pub format: ModelFormat,
}

/// The `[capacity]` table of an agent definition ([`crate::capacity`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapacityDef {
    /// Where the limits come from.
    pub source: Source,
    /// The arguments that start the app server.
    #[serde(default)]
    pub args: Vec<String>,
}

/// The placeholders of the agent session id in `resume_args`. `{uuid}` is
/// the older name.
pub const SESSION_ID_PLACEHOLDERS: [&str; 2] = ["{session_id}", "{uuid}"];

fn default_prompt_args() -> Vec<String> {
    vec!["{prompt}".to_string()]
}

/// The `[pane]` table of an agent definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneDef {
    /// The default region of a pane rule: the last N lines that are not empty.
    #[serde(default = "default_last_lines")]
    pub last_lines: usize,
}

impl Default for PaneDef {
    fn default() -> Self {
        Self {
            last_lines: default_last_lines(),
        }
    }
}

fn default_last_lines() -> usize {
    15
}

/// The `[start_screen]` table: an agent whose pane matches an `Idle` rule
/// before it submits the start prompt (ARCHITECTURE 8.6). The screen has no
/// conversation when it contains all strings of `contains_all`, and when
/// exactly one line, the input line, starts with `input_prefix`. The agent
/// must also use this prefix for each prompt in the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartScreenDef {
    /// The text above the conversation, for example the name of the agent.
    /// Case is ignored.
    pub contains_all: Vec<String>,
    /// The start of the input line and of each submitted prompt.
    pub input_prefix: String,
}

/// One `[[hooks]]` entry: a hook event, an optional matcher and the status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookDef {
    /// The hook event name, for example `Notification`.
    pub event: String,
    /// The matcher that the agent applies, for example `idle_prompt`.
    #[serde(default)]
    pub matcher: Option<String>,
    /// The status that the hook writes.
    pub status: HookStatus,
    /// Tools that give `waiting` instead of `status`.
    #[serde(default)]
    pub waiting_tools: Vec<String>,
    /// The tools that change a file. In a locked project session
    /// (ARCHITECTURE 8.29), the hook refuses them for a read-only path.
    #[serde(default)]
    pub edit_tools: Vec<String>,
    /// Only a locked project session gets this hook.
    #[serde(default)]
    pub locked_only: bool,
}

impl HookDef {
    /// The status for a tool call: `waiting` when the tool is in
    /// `waiting_tools`, else `status`.
    pub fn status_for_tool(&self, tool_name: Option<&str>) -> HookStatus {
        match tool_name {
            Some(tool) if self.waiting_tools.iter().any(|t| t == tool) => HookStatus::Waiting,
            _ => self.status,
        }
    }

    /// Returns true when this entry applies to `input`. This check is a
    /// simple version of the agent matcher: the alternatives of `a|b` must be
    /// equal to the tool name or the notification type. `*` and an empty
    /// matcher apply to all values.
    fn applies_to(&self, event: &str, input: &HookInput) -> bool {
        if self.event != event {
            return false;
        }
        let matcher = match self.matcher.as_deref() {
            None | Some("") | Some("*") => return true,
            Some(m) => m,
        };
        let subject = input
            .notification_type
            .as_deref()
            .or(input.tool_name.as_deref());
        subject.is_some_and(|s| matcher.split('|').any(|alt| alt == s))
    }
}

/// One `[[pane_rules]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneRule {
    /// The status when the rule matches.
    pub status: PaneStatus,
    /// The rule matches when the region contains one of these strings.
    #[serde(default)]
    pub contains_any: Vec<String>,
    /// The rule matches only when the region contains all of these strings.
    #[serde(default)]
    pub contains_all: Vec<String>,
    /// The region: the last N lines that are not empty. `None` uses
    /// `[pane] last_lines`.
    #[serde(default)]
    pub last_lines: Option<usize>,
}

impl AgentDef {
    /// Parses and checks a definition.
    pub fn from_toml(text: &str) -> Result<Self> {
        let def: Self = toml::from_str(text).map_err(|e| CoreError::InvalidAgentDef {
            id: id_hint(text),
            reason: e.to_string(),
        })?;
        def.validate()?;
        Ok(def)
    }

    /// Returns the built-in definition with this id.
    pub fn builtin(id: &str) -> Result<Option<Self>> {
        BUILTIN
            .iter()
            .find(|(builtin_id, _)| *builtin_id == id)
            .map(|(_, text)| Self::from_toml(text))
            .transpose()
    }

    /// Returns the status for a hook event from the `hooks` table. The first
    /// entry that applies wins. `bdm hook` uses this only when its command
    /// line has no `--status`.
    pub fn hook_status_for(&self, event: &str, input: &HookInput) -> Option<HookStatus> {
        self.hooks
            .iter()
            .find(|hook| hook.applies_to(event, input))
            .map(|hook| hook.status_for_tool(input.tool_name.as_deref()))
    }

    fn validate(&self) -> Result<()> {
        let fail = |reason: String| {
            Err(CoreError::InvalidAgentDef {
                id: self.id.clone(),
                reason,
            })
        };
        if self.id.is_empty()
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return fail("the id must be 1 or more of a-z, 0-9, - and _".to_string());
        }
        if self.command.trim().is_empty() {
            return fail("the command is empty".to_string());
        }
        if self
            .epic_prompt
            .as_ref()
            .is_some_and(|p| p.trim().is_empty())
        {
            return fail("the epic_prompt is empty".to_string());
        }
        let launch = &self.launch;
        let checks: [(&str, &[String], &[&str]); 8] = [
            ("session_id_args", &launch.session_id_args, &["{uuid}"]),
            ("settings_args", &launch.settings_args, &["{path}"]),
            (
                "system_prompt_args",
                &launch.system_prompt_args,
                &["{text}", "{text_toml}"],
            ),
            ("plugin_dir_args", &launch.plugin_dir_args, &["{path}"]),
            (
                "permission_mode_args",
                &launch.permission_mode_args,
                &["{mode}"],
            ),
            ("model_args", &launch.model_args, &["{model}"]),
            ("effort_args", &launch.effort_args, &["{effort}"]),
            ("prompt_args", &launch.prompt_args, &["{prompt}"]),
        ];
        for (name, args, placeholders) in checks {
            let found = args
                .iter()
                .any(|a| placeholders.iter().any(|p| a.contains(p)));
            if !args.is_empty() && !found {
                let placeholders = placeholders.join(" or ");
                return fail(format!("launch.{name} must contain {placeholders}"));
            }
        }
        if launch.takes_session_id() && launch.finds_session_id() {
            return fail(
                "launch.session_id_args and launch.session_list_args cannot both be set"
                    .to_string(),
            );
        }
        if launch.resume_needs_session_id()
            && !launch.takes_session_id()
            && !launch.finds_session_id()
        {
            return fail(
                "launch.resume_args contain {session_id}, but neither launch.session_id_args \
                 nor launch.session_list_args give it"
                    .to_string(),
            );
        }
        if launch.session_list_args.iter().any(String::is_empty) {
            return fail("launch.session_list_args has an empty element".to_string());
        }
        for (key, mode) in [
            ("project_permission_mode", &launch.project_permission_mode),
            ("locked_permission_mode", &launch.locked_permission_mode),
        ] {
            match mode {
                Some(mode) if mode.trim().is_empty() => {
                    return fail(format!("launch.{key} is empty"));
                }
                Some(_) if launch.permission_mode_args.is_empty() => {
                    return fail(format!("launch.{key} needs launch.permission_mode_args"));
                }
                _ => {}
            }
        }
        if !launch.takes_model() && (!launch.model_flags.is_empty() || self.models.is_some()) {
            return fail("launch.model_flags and models need launch.model_args".to_string());
        }
        if let Some(flag) = launch.model_flags.iter().find(|flag| !is_flag(flag)) {
            return fail(format!(
                "launch.model_flags has {flag:?}, which is not a flag"
            ));
        }
        if let Some(models) = &self.models
            && (models.args.is_empty() || models.args.iter().any(String::is_empty))
        {
            return fail("models.args is empty or has an empty element".to_string());
        }
        match &self.capacity {
            Some(CapacityDef {
                source: Source::CodexAppServer,
                args,
            }) if args.is_empty() || args.iter().any(String::is_empty) => {
                return fail("capacity.args is empty or has an empty element".to_string());
            }
            Some(CapacityDef {
                source: Source::ClaudeStatusLine,
                args,
            }) if !args.is_empty() || launch.settings_args.is_empty() => {
                return fail(
                    "the capacity source claude-status-line needs launch.settings_args and no args"
                        .to_string(),
                );
            }
            _ => {}
        }
        if launch.effort_args.is_empty() != launch.efforts.is_empty() {
            return fail("launch.effort_args and launch.efforts need each other".to_string());
        }
        if launch.efforts.iter().any(|level| level.trim().is_empty()) {
            return fail("launch.efforts has an empty element".to_string());
        }
        if !self.hooks.is_empty() && launch.settings_args.is_empty() {
            return fail("hooks need launch.settings_args".to_string());
        }
        if let Some(sandbox) = &self.sandbox
            && let Err(reason) = sandbox.validate(!launch.settings_args.is_empty())
        {
            return fail(reason);
        }
        for hook in &self.hooks {
            if hook.event.is_empty() || !hook.event.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return fail(format!("invalid hook event {:?}", hook.event));
            }
            if hook.waiting_tools.iter().any(|t| t.is_empty()) {
                return fail(format!("hook {} has an empty waiting tool", hook.event));
            }
            if hook.edit_tools.iter().any(|t| t.is_empty()) {
                return fail(format!("hook {} has an empty edit tool", hook.event));
            }
        }
        if self.pane.last_lines == 0 {
            return fail("pane.last_lines must be 1 or more".to_string());
        }
        if let Some(screen) = &self.start_screen {
            let texts = &screen.contains_all;
            if texts.is_empty()
                || texts.iter().any(String::is_empty)
                || screen.input_prefix.is_empty()
            {
                return fail("start_screen has an empty pattern".to_string());
            }
            // Only a Running match ends the wait for the start prompt.
            let running = |rule: &PaneRule| rule.status == PaneStatus::Running;
            if !self.pane_rules.iter().any(running) {
                return fail("start_screen needs a running pane rule".to_string());
            }
        }
        for (i, rule) in self.pane_rules.iter().enumerate() {
            if rule.contains_any.is_empty() && rule.contains_all.is_empty() {
                return fail(format!("pane rule {i} has no pattern"));
            }
            let mut patterns = rule.contains_any.iter().chain(&rule.contains_all);
            if patterns.any(|p| p.is_empty()) || rule.last_lines == Some(0) {
                return fail(format!("pane rule {i} has an empty pattern or region"));
            }
        }
        Ok(())
    }
}

fn id_hint(text: &str) -> String {
    toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|t| t.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .unwrap_or_default()
}

/// A problem with a user agent definition file. The loader skips the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDefWarning {
    /// The file.
    pub path: PathBuf,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for AgentDefWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

/// All agent definitions: the built-in ones and the user files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRegistry {
    defs: BTreeMap<String, AgentDef>,
}

impl AgentRegistry {
    /// Only the built-in definitions.
    pub fn builtin() -> Result<Self> {
        let mut defs = BTreeMap::new();
        for (_, text) in BUILTIN {
            let def = AgentDef::from_toml(text)?;
            defs.insert(def.id.clone(), def);
        }
        Ok(Self { defs })
    }

    /// The built-in definitions and the user files in `<config>/agents/`.
    pub fn load(paths: &Paths) -> Result<(Self, Vec<AgentDefWarning>)> {
        Self::load_dir(&paths.agents_dir())
    }

    /// The built-in definitions and the `*.toml` files in `dir`. A missing
    /// directory is not an error. A bad file gives a warning, and the loader
    /// skips it.
    pub fn load_dir(dir: &Path) -> Result<(Self, Vec<AgentDefWarning>)> {
        let mut registry = Self::builtin()?;
        let mut warnings = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok((registry, warnings));
            }
            Err(e) => return Err(io_err("read directory", dir)(e)),
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        files.sort();
        for path in files {
            let mut warn = |message: String| {
                warnings.push(AgentDefWarning {
                    path: path.clone(),
                    message,
                });
            };
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) => {
                    warn(format!("cannot read the file: {e}"));
                    continue;
                }
            };
            let def = match AgentDef::from_toml(&text) {
                Ok(def) => def,
                Err(e) => {
                    warn(e.to_string());
                    continue;
                }
            };
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            if stem.as_deref() != Some(def.id.as_str()) {
                warn(format!("the id {:?} is not equal to the file name", def.id));
                continue;
            }
            registry.defs.insert(def.id.clone(), def);
        }
        Ok((registry, warnings))
    }

    /// The definition with this id.
    pub fn get(&self, id: &str) -> Option<&AgentDef> {
        self.defs.get(id)
    }

    /// The definition with this id, or [`CoreError::UnknownAgent`].
    pub fn require(&self, id: &str) -> Result<&AgentDef> {
        self.get(id)
            .ok_or_else(|| CoreError::UnknownAgent(id.to_string()))
    }

    /// The ids of all definitions, in order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.defs.keys().map(String::as_str)
    }

    /// All definitions, in the order of their ids.
    pub fn defs(&self) -> impl Iterator<Item = &AgentDef> {
        self.defs.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude() -> AgentDef {
        AgentDef::builtin("claude").unwrap().unwrap()
    }

    fn input(tool: Option<&str>, notification: Option<&str>) -> HookInput {
        HookInput {
            tool_name: tool.map(str::to_string),
            notification_type: notification.map(str::to_string),
            ..HookInput::default()
        }
    }

    #[test]
    fn builtin_claude_parses() {
        let def = claude();
        assert_eq!(def.id, "claude");
        assert_eq!(def.command, "claude");
        assert_eq!(def.pane.last_lines, 15);
        assert_eq!(
            def.launch.project_permission_mode.as_deref(),
            Some("default")
        );
        assert_eq!(def.launch.plugin_dir_args, vec!["--plugin-dir", "{path}"]);
        assert_eq!(def.launch.model_args, vec!["--model", "{model}"]);
        assert_eq!(def.launch.model_flags, vec!["--model"]);
        let models = def.models.as_ref().unwrap();
        assert_eq!(models.format, ModelFormat::Claude);
        // The command does not load the settings of the project and runs no
        // hooks. The input is one line of JSON.
        for args in [
            ["--setting-sources", "user"],
            ["--settings", "{\"disableAllHooks\":true}"],
        ] {
            assert!(models.args.windows(2).any(|pair| pair == args), "{args:?}");
        }
        let input = models.stdin.as_deref().unwrap();
        assert_eq!(input.matches('\n').count(), 1);
        assert!(input.ends_with('\n'));
        let input: serde_json::Value = serde_json::from_str(input).unwrap();
        assert_eq!(input["request"]["subtype"], "initialize");
        assert_eq!(def.launch.effort_args, vec!["--effort", "{effort}"]);
        assert_eq!(
            def.launch.efforts,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        let events: Vec<_> = def.hooks.iter().map(|h| h.event.as_str()).collect();
        assert_eq!(
            events,
            vec![
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "PostToolUseFailure",
                "Stop",
                "StopFailure",
                "SessionEnd",
                "Notification",
                "Notification",
            ]
        );
        assert!(AgentDef::builtin("nope").unwrap().is_none());
        assert!(def.launch.takes_session_id());
        assert!(!def.launch.finds_session_id());
        assert!(def.launch.can_resume());
        assert!(def.launch.resume_needs_session_id());
        assert_eq!(def.launch.resume_args, vec!["--resume", "{session_id}"]);
        let epic = def.epic_prompt.as_deref().unwrap();
        for part in [
            "{id}",
            "{title}",
            "{branch}",
            "{claim}",
            "{content}",
            "Agent tool",
        ] {
            assert!(epic.contains(part), "{part}");
        }
    }

    #[test]
    fn builtin_codex_and_opencode_parse() {
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        assert_eq!((codex.id.as_str(), codex.name.as_str()), ("codex", "Codex"));
        assert_eq!(codex.command, "codex");
        assert!(!codex.launch.takes_session_id());
        assert!(!codex.launch.finds_session_id());
        assert!(codex.launch.can_resume());
        assert!(!codex.launch.resume_needs_session_id());
        assert_eq!(codex.launch.resume_args, vec!["resume", "--last"]);
        assert_eq!(
            codex.launch.locked_permission_mode.as_deref(),
            Some("danger-full-access")
        );
        assert_eq!(
            codex.launch.project_permission_mode.as_deref(),
            Some("workspace-write")
        );
        let models = codex.models.as_ref().unwrap();
        assert_eq!(models.args, vec!["debug", "models"]);
        assert_eq!((models.format, &models.stdin), (ModelFormat::Codex, &None));
        assert_eq!(codex.launch.model_args, vec!["--model", "{model}"]);
        assert_eq!(
            codex.launch.efforts,
            vec!["low", "medium", "high", "xhigh", "max", "ultra"]
        );
        assert!(codex.hooks.is_empty());
        assert_eq!(codex.epic_prompt, None);
        assert_eq!(codex.pane_rules.len(), 4);
        assert_eq!(
            AgentDef::builtin("opencode")
                .unwrap()
                .unwrap()
                .pane_rules
                .len(),
            4
        );

        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        assert_eq!(opencode.name, "OpenCode");
        assert!(!opencode.launch.takes_session_id());
        assert!(opencode.launch.finds_session_id());
        assert_eq!(
            opencode.launch.session_list_args,
            vec!["session", "list", "--format", "json"]
        );
        assert!(opencode.launch.can_resume());
        assert!(opencode.launch.resume_needs_session_id());
        assert_eq!(
            opencode.launch.resume_args,
            vec!["--session", "{session_id}"]
        );
        assert!(opencode.launch.system_prompt_args.is_empty());
        // Only Claude Code gets the plugin.
        assert!(codex.launch.plugin_dir_args.is_empty());
        assert!(opencode.launch.plugin_dir_args.is_empty());
        assert!(opencode.launch.permission_mode_args.is_empty());
        assert_eq!(opencode.launch.project_permission_mode, None);
        assert_eq!(opencode.launch.model_args, vec!["--model", "{model}"]);
        let models = opencode.models.as_ref().unwrap();
        assert_eq!(models.args, vec!["models"]);
        assert_eq!(models.format, ModelFormat::Lines);
        assert!(opencode.launch.effort_args.is_empty());
        assert!(opencode.launch.efforts.is_empty());
        assert_eq!(opencode.launch.prompt_args, vec!["--prompt={prompt}"]);
        assert!(opencode.hooks.is_empty());
        assert_eq!(opencode.epic_prompt, None);

        let registry = AgentRegistry::builtin().unwrap();
        assert_eq!(
            registry.ids().collect::<Vec<_>>(),
            vec!["claude", "codex", "opencode"]
        );
        let names: Vec<_> = registry.defs().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["Claude Code", "Codex", "OpenCode"]);
    }

    #[test]
    fn hook_mapping_of_claude() {
        let def = claude();
        let map = |event: &str, tool, notification| {
            def.hook_status_for(event, &input(tool, notification))
        };
        assert_eq!(
            map("UserPromptSubmit", None, None),
            Some(HookStatus::Running)
        );
        assert_eq!(
            map("PreToolUse", Some("Bash"), None),
            Some(HookStatus::Running)
        );
        assert_eq!(
            map("PreToolUse", Some("AskUserQuestion"), None),
            Some(HookStatus::Waiting)
        );
        assert_eq!(map("Stop", None, None), Some(HookStatus::Idle));
        assert_eq!(
            map("Notification", None, Some("permission_prompt")),
            Some(HookStatus::Waiting)
        );
        assert_eq!(
            map("Notification", None, Some("elicitation_dialog")),
            Some(HookStatus::Waiting)
        );
        assert_eq!(
            map("Notification", None, Some("idle_prompt")),
            Some(HookStatus::Idle)
        );
        assert_eq!(map("Notification", None, Some("auth_success")), None);
        assert_eq!(map("Notification", None, None), None);
        assert_eq!(map("SubagentStop", None, None), None);
    }

    #[test]
    fn invalid_definitions_are_rejected() {
        let base = claude_text();
        let cases = [
            base.replace("id = \"claude\"", "id = \"Claude!\""),
            base.replace("command = \"claude\"", "command = \" \""),
            base.replace("[\"--session-id\", \"{uuid}\"]", "[\"--session-id\"]"),
            // The resume needs an id that the start does not give.
            base.replace("session_id_args = [\"--session-id\", \"{uuid}\"]\n", ""),
            base.replace(
                "[\"--append-system-prompt\", \"{text}\"]",
                "[\"--append-system-prompt\", \"{txt}\"]",
            ),
            base.replace(
                "plugin_dir_args = [\"--plugin-dir\", \"{path}\"]",
                "plugin_dir_args = [\"--plugin-dir\"]",
            ),
            base.replace("prompt_args = [\"{prompt}\"]", "prompt_args = [\"x\"]"),
            base.replace("event = \"Stop\"", "event = \"St op\""),
            base.replace("last_lines = 15", "last_lines = 0"),
            format!("{base}\n[start_screen]\ncontains_all = []\ninput_prefix = \">\"\n"),
            format!("{base}\n[start_screen]\ncontains_all = [\"x\"]\ninput_prefix = \"\"\n"),
            base.replace(
                "status = \"idle\"\ncontains_any",
                "status = \"idle\"\ncontains_al",
            ),
            base.replace(
                "status = \"running\"\nwaiting_tools",
                "status = \"busy\"\nwaiting_tools",
            ),
            format!("{base}\nunknown_key = 1\n"),
            base.replace("settings_args = [\"--settings\", \"{path}\"]\n", ""),
            base.replace(
                "project_permission_mode = \"default\"",
                "project_permission_mode = \" \"",
            ),
            base.replace(
                "permission_mode_args = [\"--permission-mode\", \"{mode}\"]\n",
                "",
            ),
            // bdm gives the id, so it cannot also find it.
            base.replace(
                "[launch]\n",
                "[launch]\nsession_list_args = [\"sessions\"]\n",
            ),
            base.replace("session_id_args = [\"--session-id\", \"{uuid}\"]\n", "")
                .replace("[launch]\n", "[launch]\nsession_list_args = [\"\"]\n"),
            base.replace("[\"--effort\", \"{effort}\"]", "[\"--effort\"]"),
            base.replace("[\"--model\", \"{model}\"]", "[\"--model\"]"),
            base.replace("model_flags = [\"--model\"]", "model_flags = [\"model\"]"),
            // `model_flags` and `[models]` need `model_args`.
            base.replace("model_args = [\"--model\", \"{model}\"]\n", ""),
            base.replace("model_args = [\"--model\", \"{model}\"]\n", "")
                .replace("model_flags = [\"--model\"]\n", ""),
            base.replace("  \"-p\",\n", "  \"\",\n"),
            base.replace("format = \"claude\"", "format = \"xml\""),
            base.replace("claude-status-line", "other"),
            base.replace(
                "claude-status-line\"\n",
                "claude-status-line\"\nargs = [\"x\"]\n",
            ),
            base.replace("claude-status-line", "codex-app-server"),
            // The effort arguments and the levels need each other.
            base.replace("effort_args = [\"--effort\", \"{effort}\"]\n", ""),
            base.replace(EFFORTS, "efforts = []\n"),
            base.replace(EFFORTS, "efforts = [\"low\", \" \"]\n"),
        ];
        for (i, text) in cases.iter().enumerate() {
            assert_ne!(text, &base, "case {i} did not change the text");
            assert!(
                matches!(
                    AgentDef::from_toml(text),
                    Err(CoreError::InvalidAgentDef { .. })
                ),
                "case {i} was accepted"
            );
        }
    }

    /// The line with the effort levels in `claude.toml`.
    const EFFORTS: &str = "efforts = [\"low\", \"medium\", \"high\", \"xhigh\", \"max\"]\n";

    fn claude_text() -> String {
        BUILTIN[0].1.to_string()
    }

    #[test]
    fn minimal_definition_uses_defaults() {
        let def = AgentDef::from_toml(
            r#"
            id = "mini"
            name = "Mini"
            command = "mini"
            [launch]
            session_id_args = ["--id={uuid}"]
            resume_args = ["--resume={uuid}"]
            "#,
        )
        .unwrap();
        assert_eq!(def.launch.prompt_args, vec!["{prompt}"]);
        assert_eq!(def.launch.project_permission_mode, None);
        assert!(!def.launch.takes_model());
        assert_eq!(def.models, None);
        assert!(def.launch.effort_args.is_empty());
        assert!(def.launch.efforts.is_empty());
        assert_eq!(def.epic_prompt, None);

        let text =
            "id = \"mini\"\nname = \"M\"\ncommand = \"m\"\nepic_prompt = \" \\n\"\n[launch]\n";
        match AgentDef::from_toml(text) {
            Err(CoreError::InvalidAgentDef { reason, .. }) => {
                assert!(reason.contains("epic_prompt"), "{reason}");
            }
            other => panic!("an empty epic prompt was accepted: {other:?}"),
        }
        assert!(def.hooks.is_empty());
        assert_eq!(def.pane.last_lines, 15);

        // An agent without a session id, without a resume and with a TOML
        // system prompt.
        let def = AgentDef::from_toml(
            r#"
            id = "bare"
            name = "Bare"
            command = "bare"
            [launch]
            system_prompt_args = ["-c", "instructions={text_toml}"]
            "#,
        )
        .unwrap();
        assert!(!def.launch.takes_session_id());
        assert!(!def.launch.can_resume());
        assert!(!def.launch.resume_needs_session_id());

        // An agent that selects its own id, which bdm finds after the start.
        let def = AgentDef::from_toml(
            r#"
            id = "lister"
            name = "Lister"
            command = "lister"
            [launch]
            session_list_args = ["ls", "--json"]
            resume_args = ["--open", "{session_id}"]
            "#,
        )
        .unwrap();
        assert!(!def.launch.takes_session_id());
        assert!(def.launch.finds_session_id());
        assert!(def.launch.resume_needs_session_id());
    }

    const SANDBOXED: &str = r#"
        id = "boxed"
        name = "Boxed"
        command = "boxed"
        [launch]
        settings_args = ["--settings", "{path}"]
        [sandbox]
        domains = ["example.com"]
        refused_args = ["--yolo"]
        [sandbox.settings.box]
        on = true
        paths = ["/fixed", "{write_paths}"]
        "#;

    #[test]
    fn sandbox_definitions_are_checked() {
        let def = AgentDef::from_toml(SANDBOXED).unwrap();
        let sandbox = def.sandbox.unwrap();
        assert_eq!(sandbox.domains, vec!["example.com"]);
        assert!(sandbox.refused_permission_modes.is_empty());
        assert_eq!(
            serde_json::Value::Object(sandbox.settings),
            serde_json::json!({ "box": { "on": true, "paths": ["/fixed", "{write_paths}"] } })
        );
        assert!(sandbox.ignored_files.is_empty());
        assert!(sandbox.mount_points.is_empty());
        let claude = claude().sandbox.unwrap();
        assert_eq!(claude.refused_permission_modes, vec!["bypassPermissions"]);
        // A sandboxed session loads no settings file and no MCP server of
        // the repository.
        assert_eq!(
            claude.args,
            vec!["--setting-sources", "user", "--strict-mcp-config"]
        );
        assert!(
            claude
                .refused_args
                .contains(&"--setting-sources".to_owned())
        );
        for file in [".claude/settings.json", ".mcp.json", "CLAUDE.md"] {
            assert!(claude.ignored_files.contains(&file.to_owned()), "{file}");
        }
        // The 22 files that Claude Code 2.1.358 made on Linux, and the
        // settings file, which that worktree had.
        assert_eq!(claude.mount_points.len(), 23);
        for file in [".bashrc", ".idea", ".mcp.json", ".claude/skills"] {
            assert!(claude.mount_points.contains(&file.to_owned()), "{file}");
        }
        assert_eq!(claude.settings["sandbox"]["enabled"], true);
        assert_eq!(
            claude.settings["sandbox"]["network"]["allowUnixSockets"],
            serde_json::json!(["{unix_sockets}"])
        );
        assert_eq!(claude.unix_socket_systems, vec!["macos"]);
        assert_eq!(claude.local_port_systems, vec!["macos"]);
        assert_eq!(
            serde_json::Value::Object(claude.local_port_settings),
            serde_json::json!({ "sandbox": { "network": { "allowLocalBinding": true } } })
        );
        let codex = AgentDef::builtin("codex")
            .unwrap()
            .unwrap()
            .sandbox
            .unwrap();
        assert!(codex.settings.is_empty());
        assert_eq!(codex.config["default_permissions"], "beadmux");
        assert_eq!(
            codex.config["permissions"]["beadmux"]["network"]["enabled"],
            false
        );
        assert_eq!(codex.env, vec!["CODEX_HOME"]);
        assert!(codex.ignored_files.is_empty());
        assert!(codex.mount_points.is_empty());
        assert!(codex.unix_socket_systems.is_empty());
        assert!(codex.local_port_settings.is_empty());
        // Seatbelt opens a read path below a denied directory, bubblewrap
        // does not. Codex starts its program again only in bubblewrap.
        assert!(codex.uses(DENY_READ_ENTRIES_PLACEHOLDER));
        assert!(codex.nested_read("macos") && !codex.nested_read("linux"));
        assert!(codex.reads_program("linux") && !codex.reads_program("macos"));
        let claude = AgentDef::builtin("claude")
            .unwrap()
            .unwrap()
            .sandbox
            .unwrap();
        assert!(!claude.uses(DENY_READ_ENTRIES_PLACEHOLDER));
        assert!(claude.nested_read_systems.is_empty());
        assert!(!claude.reads_program("linux"));
        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        assert!(opencode.sandbox.is_none());

        let settings = "[sandbox.settings.box]\n        on = true\n        paths = [\"/fixed\", \"{write_paths}\"]\n";
        let cases = [
            (
                SANDBOXED.replace("settings_args = [\"--settings\", \"{path}\"]\n", ""),
                "needs launch.settings_args",
            ),
            (
                SANDBOXED.replace(settings, "settings = {}\n"),
                "sandbox needs settings, config or args",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nconfig = { a = 1 }\n"),
                "need each other",
            ),
            (
                SANDBOXED.replace(
                    "[sandbox]\n",
                    "[sandbox]\nconfig_args = [\"-c\", \"{key}\"]\nconfig = { a = 1 }\n",
                ),
                "need each other",
            ),
            (
                SANDBOXED.replace(
                    "[sandbox]\n",
                    "[sandbox]\nconfig_args = [\"-c\", \"{key}={value}\"]\n",
                ),
                "need each other",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nenv = [\"A-B\"]\n"),
                "sandbox.env has \"A-B\", which is not a variable name",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nrefused_config = [\"\"]\n"),
                "sandbox.refused_config has an empty element",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nignored_files = [\" \"]\n"),
                "sandbox.ignored_files has an empty element",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nignored_files = [\"/etc/x\"]\n"),
                "sandbox.ignored_files has \"/etc/x\", which is not a relative path",
            ),
            (
                SANDBOXED.replace(
                    "[sandbox]\n",
                    "[sandbox]\nignored_files = [\"a/../../x\"]\n",
                ),
                "sandbox.ignored_files has \"a/../../x\", which is not a relative path",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nmount_points = [\"\"]\n"),
                "sandbox.mount_points has an empty element",
            ),
            (
                SANDBOXED.replace(
                    "[sandbox]\n",
                    "[sandbox]\nmount_points = [\"../.bashrc\"]\n",
                ),
                "sandbox.mount_points has \"../.bashrc\", which is not a relative path",
            ),
            (
                SANDBOXED.replace("[sandbox.settings.box]", "[sandbox.settings.\"{workdir}\"]"),
                "the placeholder {workdir} as a top key",
            ),
            (
                SANDBOXED.replace("on = true", "\"{home}\" = true"),
                "unknown placeholder {home}",
            ),
            (
                SANDBOXED.replace("[sandbox.settings.box]", "[sandbox.settings.hooks]"),
                "cannot set hooks",
            ),
            (
                SANDBOXED.replace("{write_paths}", "{home}"),
                "unknown placeholder {home}",
            ),
            (
                SANDBOXED.replace("on = true", "on = \"{domains}\""),
                "{domains} outside an array",
            ),
            (
                SANDBOXED.replace("[\"--yolo\"]", "[\" \"]"),
                "sandbox.refused_args has an empty element",
            ),
            (
                SANDBOXED.replace("[\"example.com\"]", "[\"\"]"),
                "sandbox.domains has an empty element",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nunknown = 1\n"),
                "unknown field",
            ),
            (
                SANDBOXED.replace("\"/fixed\"", "\"{unix_sockets}\""),
                "sandbox.unix_socket_systems and the placeholder {unix_sockets} need each other",
            ),
            (
                SANDBOXED.replace(
                    "[sandbox]\n",
                    "[sandbox]\nunix_socket_systems = [\"macos\"]\n",
                ),
                "sandbox.unix_socket_systems and the placeholder {unix_sockets} need each other",
            ),
            (
                SANDBOXED.replace(
                    "[sandbox]\n",
                    "[sandbox]\nlocal_port_systems = [\"macos\"]\n",
                ),
                "sandbox.local_port_settings and sandbox.local_port_systems need each other",
            ),
            (
                SANDBOXED.replace(
                    "[sandbox]\n",
                    "[sandbox]\nnested_read_systems = [\"macos\"]\n",
                ),
                "sandbox.nested_read_systems needs the placeholder {deny_read_entries}",
            ),
            (
                SANDBOXED.replace("[sandbox]\n", "[sandbox]\nprogram_read_systems = [\"\"]\n"),
                "sandbox.program_read_systems has an empty element",
            ),
            (
                format!("{SANDBOXED}[sandbox.local_port_settings.box]\non = 1\n"),
                "sandbox.local_port_settings and sandbox.local_port_systems need each other",
            ),
            (
                format!(
                    "{}[sandbox.local_port_settings.box]\non = 1\n",
                    SANDBOXED.replace("[sandbox]\n", "[sandbox]\nlocal_port_systems = [\"\"]\n")
                ),
                "sandbox.local_port_systems has an empty element",
            ),
            (
                format!(
                    "{}[sandbox.local_port_settings.hooks]\non = 1\n",
                    SANDBOXED.replace(
                        "[sandbox]\n",
                        "[sandbox]\nlocal_port_systems = [\"macos\"]\n"
                    )
                ),
                "cannot set hooks",
            ),
            (
                format!(
                    "{}[sandbox.local_port_settings.box]\non = \"{{domains}}\"\n",
                    SANDBOXED.replace(
                        "[sandbox]\n",
                        "[sandbox]\nlocal_port_systems = [\"macos\"]\n"
                    )
                ),
                "sandbox.local_port_settings has {domains} outside an array",
            ),
        ];
        for (i, (text, expected)) in cases.iter().enumerate() {
            assert_ne!(text.as_str(), SANDBOXED, "case {i} did not change the text");
            match AgentDef::from_toml(text) {
                Err(CoreError::InvalidAgentDef { reason, .. }) => {
                    assert!(reason.contains(expected), "case {i}: {reason}");
                }
                other => panic!("case {i}: {other:?}"),
            }
        }
    }

    #[test]
    fn the_sandbox_refuses_modes_and_args_that_turn_off_the_checks() {
        let sandbox = claude().sandbox.unwrap();
        let args = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            sandbox.refused(&[], Some("bypassPermissions")),
            Some(("permission_mode", "bypassPermissions"))
        );
        assert_eq!(sandbox.refused(&[], Some("acceptEdits")), None);
        assert_eq!(sandbox.refused(&[], None), None);
        let refused = [
            args(&["--dangerously-skip-permissions"]),
            args(&["--model", "opus", "--allow-dangerously-skip-permissions"]),
            args(&["--allow-dangerously-skip-permissions=true"]),
            args(&["--permission-mode", "bypassPermissions"]),
            args(&["--permission-mode=bypassPermissions"]),
        ];
        for list in &refused {
            let found = sandbox.refused(list, Some("acceptEdits"));
            assert_eq!(found.map(|(key, _)| key), Some("args"), "{list:?}");
            assert_eq!(
                found.map(|(_, value)| value),
                list.last().map(String::as_str)
            );
        }
        // The sandbox gives --setting-sources, so the configured arguments
        // cannot add the project or local settings.
        for (list, value) in [
            (
                args(&["--setting-sources", "user,project,local"]),
                "--setting-sources",
            ),
            (
                args(&["--setting-sources=local"]),
                "--setting-sources=local",
            ),
            (args(&["--setting-sources", "user"]), "--setting-sources"),
        ] {
            assert_eq!(
                sandbox.refused(&list, None),
                Some(("args", value)),
                "{list:?}"
            );
        }
        let accepted = [
            args(&["--model", "opus"]),
            args(&["--dangerously-skip-permissionsX"]),
            args(&["--permission-mode", "plan"]),
            args(&["--strict-mcp-config"]),
            args(&["--mcp-config", "/etc/bdm/mcp.json"]),
        ];
        for list in &accepted {
            assert_eq!(sandbox.refused(list, None), None, "{list:?}");
        }
    }

    #[test]
    fn the_codex_sandbox_refuses_what_turns_off_or_widens_it() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let sandbox = def.sandbox.unwrap();
        let args = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for mode in ["danger-full-access", "workspace-write", "read-only"] {
            assert_eq!(
                sandbox.refused(&[], Some(mode)),
                Some(("permission_mode", mode))
            );
        }
        // Each list and the argument that the sandbox refuses.
        let refused = [
            (args(&["--dangerously-bypass-approvals-and-sandbox"]), 0),
            (args(&["--yolo"]), 0),
            (args(&["--approve-for-me"]), 0),
            (args(&["-m", "o3", "--sandbox", "danger-full-access"]), 2),
            (args(&["--sandbox=read-only"]), 0),
            (args(&["-sworkspace-write"]), 0),
            (args(&["-a", "on-request"]), 0),
            (args(&["-aon-request"]), 0),
            (args(&["--ask-for-approval=on-request"]), 0),
            (args(&["--add-dir", "/etc"]), 0),
            (args(&["-C/tmp"]), 0),
            (args(&["--remote", "ws://h:1"]), 0),
            (args(&["-c", "sandbox_mode=\"danger-full-access\""]), 1),
            (
                args(&["-c", " default_permissions = \":danger-no-sandbox\""]),
                1,
            ),
            (
                args(&["-c", "permissions.beadmux.filesystem.\"/\"=\"write\""]),
                1,
            ),
            (args(&["--config=projects={}"]), 0),
            (args(&["-capproval_policy=on-request"]), 0),
            (
                args(&["-c", "sandbox_workspace_write.network_access=true"]),
                1,
            ),
        ];
        for (list, index) in &refused {
            assert_eq!(
                sandbox.refused(list, None),
                Some(("args", list[*index].as_str())),
                "{list:?}"
            );
        }
        let accepted = [
            args(&["-m", "o3"]),
            args(&["-c", "model=\"o3\""]),
            args(&["-c", "model_reasoning_effort=high"]),
            args(&["-c", "permissions_hint=1"]),
            args(&["--search"]),
            args(&["--remote-auth-token-env", "X"]),
            args(&["--no-alt-screen"]),
        ];
        for list in &accepted {
            assert_eq!(sandbox.refused(list, None), None, "{list:?}");
        }
    }

    #[test]
    fn the_codex_sandbox_refuses_the_network_proxy_feature() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let sandbox = def.sandbox.unwrap();
        let args = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Each list and the argument that the sandbox refuses. Codex 0.170
        // turns the feature on with each of these forms.
        let refused = [
            (args(&["--enable", "network_proxy"]), 1),
            (args(&["--enable=network_proxy"]), 0),
            (
                args(&["--enable", "fast_mode", "--enable", "network_proxy"]),
                3,
            ),
            (args(&["-c", "features.network_proxy=true"]), 1),
            (args(&["--config", "features.network_proxy = true"]), 1),
            (args(&["-c", " features.network_proxy=true"]), 1),
            (args(&["--config=features.network_proxy=true"]), 0),
            (args(&["-cfeatures.network_proxy=true"]), 0),
            (args(&["-c=features.network_proxy=true"]), 0),
            // The table above the key can contain the key.
            (args(&["-c", "features={network_proxy=true}"]), 1),
            (args(&["-c", "features = { network_proxy = true }"]), 1),
            (args(&["-c", "features={fast_mode=false}"]), 1),
            // `-c=` before the key counts for each refused key.
            (args(&["-c=sandbox_mode=\"danger-full-access\""]), 0),
        ];
        for (list, index) in &refused {
            assert_eq!(
                sandbox.refused(list, None),
                Some(("args", list[*index].as_str())),
                "{list:?}"
            );
        }
        // Codex 0.170 does not turn the feature on with these forms, or
        // `--disable` turns it off.
        let accepted = [
            args(&["--enable", "fast_mode"]),
            args(&["--enable=network_proxy_x"]),
            args(&["--disable", "network_proxy"]),
            args(&["--enable"]),
            args(&["-c", "features.fast_mode=false"]),
            args(&["-c", "features.network_proxyx=true"]),
            args(&["-c", "features . network_proxy=true"]),
            args(&["-c", "features_x={network_proxy=true}"]),
        ];
        for list in &accepted {
            assert_eq!(sandbox.refused(list, None), None, "{list:?}");
        }
    }

    #[test]
    fn a_config_flag_gives_its_value_to_the_refused_keys() {
        let text = SANDBOXED.replace(
            "[sandbox]\n",
            "[sandbox]\nrefused_config = [\"a.b\"]\nconfig_flags = { \"--on\" = \"a.{value}=1\", \"-o\" = \"a.{value}=1\" }\n",
        );
        let sandbox = AgentDef::from_toml(&text).unwrap().sandbox.unwrap();
        let args = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for (list, index) in [
            (args(&["--on", "b"]), 1),
            (args(&["--on=b"]), 0),
            (args(&["--on", "b.c"]), 1),
            (args(&["-o", "b"]), 1),
            (args(&["-ob"]), 0),
            (args(&["-o=b"]), 0),
        ] {
            assert_eq!(
                sandbox.refused(&list, None),
                Some(("args", list[index].as_str())),
                "{list:?}"
            );
        }
        for list in [
            args(&["--on", "c"]),
            args(&["--onb"]),
            args(&["--on"]),
            args(&["-oc"]),
            args(&["--off", "b"]),
        ] {
            assert_eq!(sandbox.refused(&list, None), None, "{list:?}");
        }

        let cases = [
            (
                "\"on\" = \"a.{value}=1\"",
                "sandbox.config_flags has \"on\", which is not a flag",
            ),
            (
                "\"-\" = \"a.{value}=1\"",
                "sandbox.config_flags has \"-\", which is not a flag",
            ),
            ("\"--o n\" = \"a.{value}=1\"", "which is not a flag"),
            (
                "\"--on\" = \"a.b=1\"",
                "sandbox.config_flags.--on needs {value} and =",
            ),
            (
                "\"--on\" = \"a.{value}\"",
                "sandbox.config_flags.--on needs {value} and =",
            ),
        ];
        for (flags, expected) in cases {
            let text = SANDBOXED.replace(
                "[sandbox]\n",
                &format!("[sandbox]\nconfig_flags = {{ {flags} }}\n"),
            );
            match AgentDef::from_toml(&text) {
                Err(CoreError::InvalidAgentDef { reason, .. }) => {
                    assert!(reason.contains(expected), "{flags}: {reason}");
                }
                other => panic!("{flags}: {other:?}"),
            }
        }
    }

    #[test]
    fn user_file_replaces_builtin_and_bad_files_warn() {
        let dir = tempfile::tempdir().unwrap();
        let custom = claude_text().replace("command = \"claude\"", "command = \"my-claude\"");
        std::fs::write(dir.path().join("claude.toml"), custom).unwrap();
        std::fs::write(dir.path().join("broken.toml"), "id = ").unwrap();
        let mismatch = claude_text().replace("id = \"claude\"", "id = \"other\"");
        std::fs::write(dir.path().join("wrong-name.toml"), mismatch).unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();

        let (registry, warnings) = AgentRegistry::load_dir(dir.path()).unwrap();
        assert_eq!(registry.require("claude").unwrap().command, "my-claude");
        assert_eq!(
            registry.ids().collect::<Vec<_>>(),
            vec!["claude", "codex", "opencode"]
        );
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].path.ends_with("broken.toml"));
        assert!(
            warnings[1]
                .to_string()
                .contains("not equal to the file name")
        );
        assert!(matches!(
            registry.require("nope"),
            Err(CoreError::UnknownAgent(_))
        ));
    }

    #[test]
    fn missing_user_dir_gives_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let (registry, warnings) = AgentRegistry::load_dir(&dir.path().join("none")).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(registry, AgentRegistry::builtin().unwrap());
        let paths = Paths::new(dir.path(), dir.path());
        assert!(AgentRegistry::load(&paths).is_ok());
    }
}
