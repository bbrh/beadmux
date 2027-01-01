//! The shared context of the CLI and the TUI.
//!
//! WAVE 2 CONTRACT. The public fields are the interface between the CLI
//! owner and the TUI owner. Do not change them without an agreement.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use beadmux_beads::{
    BdCli, BdCliConfig, BeadsClient, BeadsError, HttpClient, HttpConfig, WhereInfo, bd_actor,
};
use beadmux_core::runtime::{DEFAULT_MONITOR_INTERVAL, Runtime, RuntimeOptions, StartOptions};
use beadmux_core::usage::Recorder;
use beadmux_core::{AgentRegistry, BeadsBackend, Config, ConfigOverrides, Paths};
use beadmux_tmux::{Tmux, TmuxError};

/// The oldest tmux version that `bdm` supports.
const TMUX_MIN: (u32, u32) = (3, 2);
const BD_VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const TMUX_VERSION_TIMEOUT: Duration = Duration::from_secs(2);
const AGENT_VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const BD_INSTALL_HINT: &str =
    "install beads (bd) 1.0 or later: https://github.com/gastownhall/beads";
const TMUX_INSTALL_HINT: &str = "install tmux 3.2 or later, for example `brew install tmux`";

/// The state of one external tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolState {
    /// The tool works. The value is its version.
    Ok(String),
    /// The tool is not installed. The value is an install hint.
    Missing(String),
    /// The tool is installed but does not work. The value is the error.
    Error(String),
}

impl ToolState {
    /// Returns true when the tool works.
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }
}

/// The state of `bd`, `tmux` and the agent CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReport {
    pub bd: ToolState,
    pub tmux: ToolState,
    pub claude: ToolState,
}

impl ToolReport {
    /// Checks the three tools at the same time, each with a short timeout.
    /// `claude` is the default agent CLI of `config`.
    pub async fn check(bd: &BdCli, config: &Config, agents: &AgentRegistry) -> ToolReport {
        let (bd, tmux, claude) = tokio::join!(
            check_bd(bd),
            check_tmux(&config.tmux.socket),
            check_agent(config, agents)
        );
        ToolReport { bd, tmux, claude }
    }

    /// Checks `bd`, `tmux` and the CLI of each agent definition at the same
    /// time. Also gives the state of each agent CLI, in the order of the ids.
    pub async fn check_all(
        bd: &BdCli,
        config: &Config,
        agents: &AgentRegistry,
    ) -> (ToolReport, Vec<(String, ToolState)>) {
        let clis = AgentCli::all(config, agents);
        let (bd, tmux, states) = tokio::join!(
            check_bd(bd),
            check_tmux(&config.tmux.socket),
            futures::future::join_all(clis.iter().map(AgentCli::check))
        );
        let states: Vec<(String, ToolState)> =
            clis.into_iter().map(|cli| cli.id).zip(states).collect();
        let default = &config.agent.default;
        let claude = states
            .iter()
            .find(|(id, _)| id == default)
            .map_or_else(|| unknown_agent(default), |(_, state)| state.clone());
        (ToolReport { bd, tmux, claude }, states)
    }
}

/// The CLI of one agent definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCli {
    /// The id of the agent definition, for example `codex`.
    pub id: String,
    /// The display name, for example `Codex`.
    pub name: String,
    /// The program: the setting `agents.<id>.command`, else the command of
    /// the definition.
    pub command: String,
    /// The text that tells the user how to install the CLI.
    pub install_hint: String,
}

impl AgentCli {
    /// The CLI of the agent definition `id`, or `None` when no definition
    /// has this id.
    pub fn of(config: &Config, agents: &AgentRegistry, id: &str) -> Option<AgentCli> {
        let def = agents.get(id)?;
        let command = config
            .agent_config(id)
            .command
            .unwrap_or_else(|| def.command.clone());
        let install_hint = def
            .install_hint
            .clone()
            .unwrap_or_else(|| format!("install {} and put `{command}` on the PATH", def.name));
        Some(AgentCli {
            id: def.id.clone(),
            name: def.name.clone(),
            command,
            install_hint,
        })
    }

    /// The CLIs of all agent definitions, in the order of their ids.
    pub fn all(config: &Config, agents: &AgentRegistry) -> Vec<AgentCli> {
        agents
            .ids()
            .filter_map(|id| AgentCli::of(config, agents, id))
            .collect()
    }

    /// Runs `<command> --version` with a short timeout.
    pub async fn check(&self) -> ToolState {
        let command = &self.command;
        let mut child = tokio::process::Command::new(command);
        child
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match tokio::time::timeout(AGENT_VERSION_TIMEOUT, child.output()).await {
            Err(_) => ToolState::Error(format!(
                "`{command} --version` did not finish in {}s",
                AGENT_VERSION_TIMEOUT.as_secs()
            )),
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                ToolState::Missing(self.install_hint.clone())
            }
            Ok(Err(err)) => ToolState::Error(format!("cannot run `{command}`: {err}")),
            Ok(Ok(output)) if output.status.success() => {
                ToolState::Ok(first_line(&output.stdout).unwrap_or_else(|| "unknown".to_owned()))
            }
            Ok(Ok(output)) => ToolState::Error(format!(
                "`{command} --version` failed: {}",
                first_line(&output.stderr).unwrap_or_else(|| output.status.to_string())
            )),
        }
    }

    /// The error of a start when `state`, the state of this CLI, is not ok.
    pub fn start_error(&self, state: &ToolState) -> Option<String> {
        match state {
            ToolState::Ok(_) => None,
            ToolState::Missing(hint) => {
                Some(format!("the {} CLI is not installed: {hint}", self.name))
            }
            ToolState::Error(err) => Some(format!("the {} CLI does not work: {err}", self.name)),
        }
    }

    /// Checks the CLI before a start. Returns the error of the start when
    /// the CLI is missing or does not work.
    pub async fn check_start(&self) -> Result<(), String> {
        match self.start_error(&self.check().await) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// The checks before the start of a bead session or of a review session
/// (ARCHITECTURE 8.3 and 8.17): the CLI of the agent with `--version`, then
/// [`Runtime::check_bead_start`] for the agent, the model, the effort and
/// the sandbox of `options`. `cli` is the CLI of the agent of `options`, or
/// the error for an agent id without a definition. The TUI and `bdm review`
/// call it. `Err` is the error of the start.
pub async fn check_agent_start(
    runtime: &Runtime,
    cli: Result<AgentCli, String>,
    options: &StartOptions,
) -> Result<(), String> {
    cli?.check_start().await?;
    runtime
        .check_bead_start(
            options.agent.as_deref(),
            options.model.as_ref(),
            options.effort.as_ref(),
        )
        .map_err(|err| err.to_string())
}

/// Everything that the TUI and the CLI commands need.
pub struct AppContext {
    pub paths: Paths,
    pub config: Config,
    /// Configuration and agent definition warnings, for the status bar.
    pub warnings: Vec<String>,
    pub workspace: WhereInfo,
    /// The directory that contains the workspace.
    pub project_root: PathBuf,
    pub beads: Arc<dyn BeadsClient>,
    /// The beads backend that `beads` uses, for example `bd CLI`.
    pub backend: String,
    /// `None` when tmux does not work. Then the TUI shows beads only.
    pub runtime: Option<Runtime>,
    pub tools: ToolReport,
    /// Counts the use of this command ([`LoadOptions::usage`]).
    pub usage: Recorder,
}

/// The command-line values that [`AppContext::load`] uses.
#[derive(Clone, Default)]
pub struct LoadOptions {
    /// The directory where the workspace discovery starts.
    pub dir: PathBuf,
    /// Overrides `tmux.socket`: `--socket`, else `BDM_SOCKET`.
    pub socket: Option<String>,
    /// Overrides `beads.bd_path`: `--bd`, else `BDM_BD`.
    pub bd: Option<String>,
    /// Overrides `agent.default`, for `bdm start --agent`.
    pub agent: Option<String>,
    /// The profile whose agent overrides `agent.default`, for `bdm start
    /// --profile`. A name that the project cannot use fails the load.
    pub profile: Option<String>,
    /// Sets `agent.sandbox = false` (`--no-sandbox`).
    pub no_sandbox: bool,
    /// The command changes nothing, so the runtime writes no record.
    pub only_reads: bool,
    /// Counts the use of a command (ARCHITECTURE 8.34). The TUI has its own
    /// recorder.
    pub usage: Recorder,
}

impl LoadOptions {
    /// The configuration overrides of these options.
    pub fn overrides(&self) -> ConfigOverrides {
        ConfigOverrides {
            bd_path: self.bd.clone(),
            tmux_socket: self.socket.clone(),
            default_agent: self.agent.clone(),
            sandbox: self.no_sandbox.then_some(false),
            ..ConfigOverrides::default()
        }
    }
}

impl AppContext {
    /// Loads the configuration, finds the workspace, checks the tools and
    /// opens the agent runtime when tmux works (ARCHITECTURE 10.2, steps 1
    /// to 6).
    pub async fn load(options: &LoadOptions) -> anyhow::Result<AppContext> {
        let paths = Paths::from_env()?;
        let overrides = options.overrides();
        // Only the global file can set `bd_path`, so the global
        // configuration is enough for the discovery.
        let (global, _) = Config::load(&paths, None, &overrides)?;
        let (bd, workspace) = discover(&global, &options.dir).await?;
        let project_root = project_root_of(&workspace.path);
        let (mut config, config_warnings) = Config::load(&paths, Some(&project_root), &overrides)?;
        if let Some(name) = &options.profile {
            let agent = config.routing.resolve(name)?.agent.clone();
            config.agent.default = agent;
        }
        let (agents, agent_warnings) = AgentRegistry::load(&paths)?;
        let mut warnings: Vec<String> = config_warnings
            .iter()
            .map(ToString::to_string)
            .chain(agent_warnings.iter().map(ToString::to_string))
            .collect();
        let tools = ToolReport::check(&bd, &config, &agents).await;
        let cli = format!("bd CLI ({})", config.beads.bd_path);
        let (beads, backend): (Arc<dyn BeadsClient>, String) = match config.beads.backend {
            BeadsBackend::Cli => (Arc::new(bd), cli),
            BeadsBackend::Http => match http_client(&config, &workspace, &project_root).await {
                Ok(client) => {
                    let addr = client.config().addr;
                    tracing::info!(%addr, "the beads backend is bd serve");
                    (Arc::new(client), format!("bd serve at {addr}"))
                }
                Err(err) => {
                    tracing::warn!(%err, "cannot use bd serve");
                    warnings.push(format!("cannot use bd serve, bdm runs bd instead: {err}"));
                    (Arc::new(bd), cli)
                }
            },
        };
        let only_reads = options.only_reads;
        let runtime = if tools.tmux.is_ok() {
            let options = RuntimeOptions {
                tmux_socket: config.tmux.socket.clone(),
                bd: options
                    .bd
                    .as_deref()
                    .map(|bd| bd_for_agents(bd, &options.dir)),
                bdm_exe: bdm_exe(&mut warnings),
                project_root: project_root.clone(),
                workspace: workspace.path.clone(),
                monitor_interval: DEFAULT_MONITOR_INTERVAL,
                gh: PathBuf::from("gh"),
                lock_program: None,
            };
            let (paths, config) = (paths.clone(), config.clone());
            let runtime = match only_reads {
                true => Runtime::open_to_read(paths, config, agents, options).await,
                false => Runtime::open(paths, config, agents, options).await,
            };
            match runtime {
                Ok(runtime) => Some(runtime),
                Err(err) => {
                    tracing::warn!(%err, "cannot open the agent runtime");
                    warnings.push(format!("the agent runtime is not available: {err}"));
                    None
                }
            }
        } else {
            None
        };
        tracing::info!(
            workspace = %workspace.path.display(),
            runtime = runtime.is_some(),
            "context loaded"
        );
        Ok(AppContext {
            paths,
            config,
            warnings,
            workspace,
            project_root,
            beads,
            backend,
            runtime,
            tools,
            usage: options.usage.clone(),
        })
    }

    /// The runtime, or an error that names the tmux problem.
    pub fn require_runtime(&self) -> anyhow::Result<&Runtime> {
        self.runtime.as_ref().ok_or_else(|| {
            let reason = match &self.tools.tmux {
                ToolState::Ok(_) => self
                    .warnings
                    .iter()
                    .find(|w| w.starts_with("the agent runtime"))
                    .cloned()
                    .unwrap_or_else(|| "the agent runtime is not available".to_owned()),
                ToolState::Missing(hint) => format!("tmux is not installed: {hint}"),
                ToolState::Error(err) => format!("tmux does not work: {err}"),
            };
            anyhow::anyhow!(reason)
        })
    }
}

/// The option `--bd` for the agents, which run in other directories. `bd` runs
/// in `dir`, so a relative path starts there. A name on the `PATH` stays.
fn bd_for_agents(bd: &str, dir: &Path) -> String {
    if !bd.contains('/') {
        return bd.to_owned();
    }
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.join(bd).to_string_lossy().into_owned()
}

/// The `bd` settings for a discovery from `dir`.
pub fn bd_config(config: &Config, dir: &Path) -> BdCliConfig {
    BdCliConfig {
        program: PathBuf::from(&config.beads.bd_path),
        working_dir: Some(dir.to_path_buf()),
        timeout: Duration::from_secs(config.beads.command_timeout_secs.max(1)),
        ..BdCliConfig::default()
    }
}

/// A `bd` CLI client for the workspace `workspace`, for the bead comment of
/// a pull request. It runs `bd` also when the beads backend is `bd serve`.
pub fn workspace_bd(config: &Config, workspace: &Path) -> BdCli {
    BdCli::new(BdCliConfig {
        beads_dir: Some(workspace.to_path_buf()),
        ..bd_config(config, &project_root_of(workspace))
    })
}

/// Runs `bd where` from `dir`. Returns a client for the workspace.
pub async fn discover(config: &Config, dir: &Path) -> anyhow::Result<(BdCli, WhereInfo)> {
    let dir = std::fs::canonicalize(dir)
        .with_context(|| format!("cannot open the directory {}", dir.display()))?;
    BdCli::discover(bd_config(config, &dir))
        .await
        .with_context(|| format!("cannot find a beads workspace from {}", dir.display()))
}

/// Makes the client of `bd serve` for `beads.backend = "http"`, and checks
/// that the server serves `workspace` (ARCHITECTURE 7.6).
async fn http_client(
    config: &Config,
    workspace: &WhereInfo,
    project_root: &Path,
) -> anyhow::Result<HttpClient> {
    let addr = config.beads.http_addr.ok_or_else(|| {
        anyhow::anyhow!("the global configuration file does not set `beads.http_addr`")
    })?;
    let token = match &config.beads.http_token_file {
        Some(path) => Some(read_token(path).await?),
        None => None,
    };
    let client = HttpClient::new(HttpConfig {
        addr,
        token,
        actor: bd_actor(project_root).await,
        timeout: Duration::from_secs(config.beads.command_timeout_secs.max(1)),
    });
    client.check(&workspace.path).await?;
    Ok(client)
}

/// Reads the first line of the token file of `bd serve`.
async fn read_token(path: &Path) -> anyhow::Result<String> {
    let text = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("cannot read the token file {}", path.display()))?;
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("the token file {} is empty", path.display()))
}

/// The directory that contains the workspace.
pub fn project_root_of(workspace: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    canonical
        .parent()
        .map_or_else(|| canonical.clone(), Path::to_path_buf)
}

fn bdm_exe(warnings: &mut Vec<String>) -> PathBuf {
    match std::env::current_exe().and_then(std::fs::canonicalize) {
        Ok(path) => path,
        Err(err) => {
            warnings.push(format!(
                "cannot find the path of bdm ({err}); hooks use `bdm` from the PATH"
            ));
            PathBuf::from("bdm")
        }
    }
}

async fn check_bd(bd: &BdCli) -> ToolState {
    match tokio::time::timeout(BD_VERSION_TIMEOUT, bd.version()).await {
        Err(_) => ToolState::Error(format!(
            "`bd version` did not finish in {}s",
            BD_VERSION_TIMEOUT.as_secs()
        )),
        Ok(Ok(info)) => match info.semver() {
            Some((major, _, _)) if major < 1 => ToolState::Error(format!(
                "bd {} is too old: bdm needs 1.0 or later",
                info.version
            )),
            _ => ToolState::Ok(info.version),
        },
        Ok(Err(BeadsError::NotInstalled { .. })) => ToolState::Missing(BD_INSTALL_HINT.to_owned()),
        Ok(Err(err)) => ToolState::Error(err.to_string()),
    }
}

async fn check_tmux(socket: &str) -> ToolState {
    let tmux = Tmux::new(socket).with_timeout(TMUX_VERSION_TIMEOUT);
    match tmux.version().await {
        Ok(version) if version.at_least(TMUX_MIN.0, TMUX_MIN.1) => ToolState::Ok(version.raw),
        Ok(version) => ToolState::Error(format!(
            "tmux {version} is too old: bdm needs {}.{} or later",
            TMUX_MIN.0, TMUX_MIN.1
        )),
        Err(TmuxError::NotInstalled) => ToolState::Missing(TMUX_INSTALL_HINT.to_owned()),
        Err(err) => ToolState::Error(err.to_string()),
    }
}

/// Runs `<command> --version` of the default agent.
async fn check_agent(config: &Config, agents: &AgentRegistry) -> ToolState {
    let id = &config.agent.default;
    match AgentCli::of(config, agents, id) {
        Some(cli) => cli.check().await,
        None => unknown_agent(id),
    }
}

fn unknown_agent(id: &str) -> ToolState {
    ToolState::Error(format!("unknown agent {id:?}"))
}

fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_root_is_the_parent_of_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo/.beads");
        std::fs::create_dir_all(&ws).unwrap();
        let root = project_root_of(&ws);
        assert_eq!(
            root,
            std::fs::canonicalize(dir.path().join("repo")).unwrap()
        );
    }

    #[test]
    fn first_line_skips_empty_lines() {
        assert_eq!(
            first_line(b"\n  2.1.0 (Claude Code)\nx"),
            Some("2.1.0 (Claude Code)".into())
        );
        assert_eq!(first_line(b" \n"), None);
    }

    #[test]
    fn overrides_carry_socket_bd_and_agent() {
        let options = LoadOptions {
            dir: PathBuf::from("."),
            socket: Some("s".into()),
            bd: Some("/x/bd".into()),
            agent: Some("codex".into()),
            profile: None,
            no_sandbox: false,
            only_reads: false,
            usage: Recorder::default(),
        };
        let overrides = options.overrides();
        assert_eq!(overrides.tmux_socket.as_deref(), Some("s"));
        assert_eq!(overrides.bd_path.as_deref(), Some("/x/bd"));
        assert_eq!(overrides.default_agent.as_deref(), Some("codex"));
        assert_eq!(overrides.sandbox, None);
        let no_sandbox = LoadOptions {
            no_sandbox: true,
            ..options
        };
        assert_eq!(no_sandbox.overrides().sandbox, Some(false));
    }

    #[test]
    fn agents_get_an_absolute_path_of_bd() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let of = |bd: &str| bd_for_agents(bd, dir.path());
        assert_eq!(of("bd"), "bd");
        assert_eq!(of("/opt/bd"), "/opt/bd");
        assert_eq!(of("bin/bd"), base.join("bin/bd").display().to_string());
    }

    #[tokio::test]
    async fn a_missing_agent_command_is_missing_with_the_install_hint() {
        let mut config = Config::default();
        config.agents.get_mut("claude").unwrap().command =
            Some("/nonexistent/bdm-test-agent".into());
        let agents = AgentRegistry::builtin().unwrap();
        match check_agent(&config, &agents).await {
            ToolState::Missing(hint) => assert!(hint.contains("claude-code"), "{hint}"),
            other => panic!("{other:?}"),
        }
    }

    /// Sets the command of agent `id` in `config`.
    fn set_command(config: &mut Config, id: &str, command: &Path) {
        config.agents.entry(id.to_owned()).or_default().command =
            Some(command.display().to_string());
    }

    fn write_script(path: &Path, body: &str) {
        beadmux_testutil::write_executable(path, &format!("#!/bin/sh\n{body}\n"));
    }

    #[test]
    fn agent_clis_take_the_command_of_the_configuration() {
        let mut config = Config::default();
        set_command(&mut config, "codex", Path::new("/opt/codex"));
        let agents = AgentRegistry::builtin().unwrap();
        let clis = AgentCli::all(&config, &agents);
        let ids: Vec<&str> = clis.iter().map(|cli| cli.id.as_str()).collect();
        assert_eq!(ids, ["claude", "codex", "opencode"]);
        assert_eq!(clis[0].command, "claude");
        assert_eq!(clis[1].command, "/opt/codex");
        assert_eq!(clis[1].name, "Codex");
        assert!(clis[1].install_hint.contains("@openai/codex"));
        assert_eq!(AgentCli::of(&config, &agents, "nope"), None);
    }

    #[test]
    fn a_start_error_names_the_agent() {
        let config = Config::default();
        let agents = AgentRegistry::builtin().unwrap();
        let cli = AgentCli::of(&config, &agents, "codex").unwrap();
        assert_eq!(cli.start_error(&ToolState::Ok("1".into())), None);
        assert_eq!(
            cli.start_error(&ToolState::Missing("brew install codex".into()))
                .as_deref(),
            Some("the Codex CLI is not installed: brew install codex")
        );
        assert_eq!(
            cli.start_error(&ToolState::Error("no login".into()))
                .as_deref(),
            Some("the Codex CLI does not work: no login")
        );
    }

    #[tokio::test]
    async fn check_all_gives_the_state_of_each_agent_cli() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("ok.sh");
        write_script(&ok, "echo '9.9.9 (Fake)'");
        let broken = dir.path().join("broken.sh");
        write_script(&broken, "echo 'no login' >&2\nexit 3");
        let mut config = Config::default();
        config.tmux.socket = format!("bdm-test-{}-context", std::process::id());
        set_command(&mut config, "claude", &dir.path().join("missing"));
        set_command(&mut config, "codex", &ok);
        set_command(&mut config, "opencode", &broken);
        config.agent.default = "codex".to_owned();
        let agents = AgentRegistry::builtin().unwrap();
        let bd = BdCli::new(BdCliConfig {
            program: dir.path().join("no-bd"),
            ..BdCliConfig::default()
        });

        let (tools, states) = ToolReport::check_all(&bd, &config, &agents).await;
        assert_eq!(tools.claude, ToolState::Ok("9.9.9 (Fake)".into()));
        assert!(matches!(tools.bd, ToolState::Missing(_)), "{:?}", tools.bd);
        assert_eq!(states.len(), 3);
        assert_eq!(states[0].0, "claude");
        assert!(matches!(&states[0].1, ToolState::Missing(hint) if hint.contains("claude-code")));
        assert_eq!(states[1], ("codex".into(), tools.claude.clone()));
        let expected = format!("`{} --version` failed: no login", broken.display());
        assert_eq!(
            states[2],
            ("opencode".into(), ToolState::Error(expected.clone()))
        );
        let cli = AgentCli::of(&config, &agents, "opencode").unwrap();
        assert_eq!(
            cli.check_start().await,
            Err(format!("the OpenCode CLI does not work: {expected}"))
        );
        let cli = AgentCli::of(&config, &agents, "codex").unwrap();
        assert_eq!(cli.check_start().await, Ok(()));

        config.agent.default = "nope".to_owned();
        let (tools, states) = ToolReport::check_all(&bd, &config, &agents).await;
        assert_eq!(
            tools.claude,
            ToolState::Error("unknown agent \"nope\"".into())
        );
        assert_eq!(states.len(), 3);
    }
}
