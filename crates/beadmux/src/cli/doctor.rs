//! `bdm doctor`: checks the tools and shows the paths of `bdm`. The exit
//! code is 1 when `bd`, tmux, the CLI of the default agent or the workspace
//! is missing. The command shows the CLI of each agent definition, but only
//! the default agent changes the exit code.
//!
//! With the sandbox on, the command also checks the sandbox program:
//! `sandbox-exec` on macOS, `bwrap` and `socat` on Linux. A missing program
//! gives the exit code 1. An agent without a sandbox gets `(no sandbox)`,
//! and a setting that a sandboxed start refuses gives a warning. In a
//! workspace in the `bd` server mode, an agent whose sandbox cannot reach
//! the Dolt server gives a warning. `agent.sandbox_local_ports` also gives
//! a warning when it opens all local ports for an agent. A sandboxed agent
//! gives a note that names the files of its `sandbox.ignored_files` that
//! exist in the project root, for example `.claude/settings.json`.
//!
//! The command shows the version of `limactl` and the state of the VM of
//! `vm.name` (ARCHITECTURE 8.15). A missing `limactl` gives a warning, but
//! does not change the exit code.
//!
//! In a workspace in the `bd` server mode, the command connects to the Dolt
//! server on this machine (ARCHITECTURE 8.17). A server that does not
//! answer gives an error with the start command, and the exit code 1. When
//! `vm.dolt_ports` has the port, a server that accepts `root` without a
//! password, or a failed check, also gives an error and the exit code 1.
//!
//! The command does not need a workspace, so it also works when `bd` is
//! missing.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use beadmux_beads::{BdCli, BdCliConfig};
use beadmux_core::agent::launch::{check_bd_server, check_sandbox};
use beadmux_core::agent::sandbox::{BdServer, home_dir, socket_paths};
use beadmux_core::vm::{HostDolt, Limactl, VmError, VmState, check_root_login};
use beadmux_core::{AgentDef, AgentRegistry, Config, CoreError, Paths, tmux_conf};

use crate::context::{LoadOptions, ToolReport, ToolState, bd_config, discover, project_root_of};

/// Runs the command.
pub async fn run(options: &LoadOptions) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let overrides = options.overrides();
    let (global, _) = Config::load(&paths, None, &overrides)?;
    let (bd, workspace) = match discover(&global, &options.dir).await {
        Ok((bd, info)) => {
            let root = project_root_of(&info.path);
            (bd, Ok((info.path, root)))
        }
        Err(err) => {
            // Without a directory, a `bd` start error would look like a
            // missing `bd`.
            let config = BdCliConfig {
                working_dir: None,
                ..bd_config(&global, &options.dir)
            };
            (BdCli::new(config), Err(format!("{err:#}")))
        }
    };
    let root = workspace.as_ref().ok().map(|(_, root)| root.as_path());
    let (config, config_warnings) = Config::load(&paths, root, &overrides)?;
    let (agents, agent_warnings) = AgentRegistry::load(&paths)?;
    let mut warnings: Vec<String> = config_warnings
        .iter()
        .map(ToString::to_string)
        .chain(agent_warnings.iter().map(ToString::to_string))
        .collect();
    let mut unsandboxed = Vec::new();
    let mut notes = Vec::new();
    if config.agent.sandbox {
        let mut sandboxed = Vec::new();
        for def in agents.defs() {
            match check_sandbox(def, &config.agent_config(&def.id)) {
                Ok(_) => sandboxed.push(def),
                Err(CoreError::NoSandbox { .. }) => unsandboxed.push(def.id.clone()),
                Err(err) => warnings.push(err.to_string()),
            }
        }
        if let Some(root) = root {
            notes.extend(
                sandboxed
                    .iter()
                    .filter_map(|def| ignored_files_note(def, root)),
            );
        }
        if unsandboxed.contains(&config.agent.default) {
            warnings.push(format!(
                "the default agent {} has no sandbox, so a bead start needs --no-sandbox \
                 or agent.sandbox = false",
                config.agent.default
            ));
        }
        if let Ok((workspace, _)) = &workspace
            && let Some(server) = BdServer::of_workspace(workspace)
        {
            let sockets =
                socket_paths(&config.agent, home_dir().as_deref()).unwrap_or_else(|err| {
                    warnings.push(err.to_string());
                    Vec::new()
                });
            let allowed = server.allowed(&sockets, config.agent.sandbox_local_ports);
            warnings.extend(server_warnings(&sandboxed, &server, allowed));
        }
    }
    let dolt = match &workspace {
        Ok((workspace, _)) => match HostDolt::of_workspace(workspace) {
            Some(host) => {
                let running = host.check_running().await;
                let root = match (&running, host.vm_port()) {
                    (Ok(Some(_)), Some(port)) if config.vm.dolt_ports.contains(&port) => {
                        Some(check_root_login(port).await)
                    }
                    _ => None,
                };
                dolt_state(running, root)
            }
            None => None,
        },
        Err(_) => None,
    };
    let limactl = Limactl::default();
    let ((tools, agent_clis), version, vm_state) = tokio::join!(
        ToolReport::check_all(&bd, &config, &agents),
        limactl.version(),
        limactl.state(&config.vm.name)
    );
    let limactl = limactl_state(version);
    if let ToolState::Missing(hint) = &limactl {
        warnings.push(format!(
            "limactl is not installed, so the VM of the agents (bdm vm) does not work: {hint}"
        ));
    }
    if let VmState::Exists(instance) = &vm_state {
        warnings.extend(instance.problems());
    }
    let report = Report {
        tools,
        sandbox: SandboxState::check(config.agent.sandbox),
        limactl,
        vm: format!("{} · {}", config.vm.name, vm_state.line()),
        dolt,
        unsandboxed,
        agents: agent_clis,
        default_agent: config.agent.default.clone(),
        workspace,
        tmux_conf: tmux_conf::config_file(&paths, &config),
        paths,
        socket: config.tmux.socket.clone(),
        control_mode: config.tmux.control_mode,
        warnings,
        notes,
    };
    print!("{}", report.render());
    Ok(if report.is_healthy() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The state of `limactl` from the result of `limactl --version`.
fn limactl_state(version: Result<String, VmError>) -> ToolState {
    match version {
        Ok(version) => ToolState::Ok(version),
        Err(VmError::LimactlMissing) => {
            ToolState::Missing("install Lima 1.0 or later, for example `brew install lima`".into())
        }
        Err(err) => ToolState::Error(err.to_string()),
    }
}

/// The line of the Dolt server from the result of
/// [`HostDolt::check_running`] and, for a port of `vm.dolt_ports`, of
/// [`check_root_login`]. `None`: `bdm` does not check the server.
fn dolt_state(
    running: Result<Option<String>, VmError>,
    root: Option<Result<(), VmError>>,
) -> Option<ToolState> {
    match (running, root) {
        (Ok(Some(_)), Some(Err(err))) | (Err(err), _) => Some(ToolState::Error(err.to_string())),
        (Ok(Some(address)), Some(Ok(()))) => Some(ToolState::Ok(format!(
            "runs at {address}, refuses root without a password"
        ))),
        (Ok(Some(address)), None) => Some(ToolState::Ok(format!("runs at {address}"))),
        (Ok(None), _) => None,
    }
}

/// The warnings about the Dolt server of the `bd` server mode for the
/// sandboxed agents `defs`. `allowed` is [`BdServer::allowed`] for the
/// global settings.
fn server_warnings(defs: &[&AgentDef], server: &BdServer, allowed: bool) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut open = Vec::new();
    for def in defs {
        match check_bd_server(def, Some(server), allowed) {
            Err(err) => warnings.push(err.to_string()),
            // Only the local port settings let a sandbox reach a local port.
            Ok(()) if server.is_local_port() => open.push(def.name.as_str()),
            Ok(()) => {}
        }
    }
    if !open.is_empty() {
        warnings.push(format!(
            "agent.sandbox_local_ports = true: the workspace uses the bd server mode with \
             {server}, so the sandbox of {} lets the commands connect to all local ports",
            open.join(", ")
        ));
    }
    warnings
}

/// The note that names the files of `sandbox.ignored_files` of `def` that
/// exist in the project root `root`, or `None` when no file exists.
fn ignored_files_note(def: &AgentDef, root: &Path) -> Option<String> {
    let files: Vec<&str> = def
        .sandbox
        .iter()
        .flat_map(|sandbox| &sandbox.ignored_files)
        .filter(|file| root.join(file).exists())
        .map(String::as_str)
        .collect();
    (!files.is_empty()).then(|| {
        format!(
            "a sandboxed bead session of {} does not load these files of the project: {}",
            def.name,
            files.join(", ")
        )
    })
}

/// The state of the sandbox program of this system.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SandboxState {
    /// `agent.sandbox = false` or `--no-sandbox`.
    Off,
    /// The program is there. The value names it.
    Ok(&'static str),
    /// A program is missing. The value is the install hint.
    Missing(String),
}

impl SandboxState {
    /// Looks for the sandbox program of the agents: `sandbox-exec` on
    /// macOS, `bwrap` and `socat` on Linux.
    fn check(on: bool) -> Self {
        if !on {
            return Self::Off;
        }
        if cfg!(target_os = "macos") {
            if Path::new("/usr/bin/sandbox-exec").exists() {
                Self::Ok("Seatbelt (sandbox-exec)")
            } else {
                Self::Missing("/usr/bin/sandbox-exec is missing".to_owned())
            }
        } else {
            let missing: Vec<&str> = ["bwrap", "socat"]
                .into_iter()
                .filter(|program| !on_path(program))
                .collect();
            if missing.is_empty() {
                Self::Ok("bubblewrap (bwrap, socat)")
            } else {
                Self::Missing(format!(
                    "{} not on the PATH: install bubblewrap and socat, \
                     for example `sudo apt-get install bubblewrap socat`",
                    missing.join(" and ")
                ))
            }
        }
    }
}

/// True when a file `name` is in a directory of the `PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
}

struct Report {
    tools: ToolReport,
    /// The sandbox program.
    sandbox: SandboxState,
    /// `limactl`, the program of the VM of the agents.
    limactl: ToolState,
    /// The name and the state of the VM of the agents.
    vm: String,
    /// The Dolt server of a workspace in the `bd` server mode, when `bdm`
    /// checks it.
    dolt: Option<ToolState>,
    /// The ids of the agents without a sandbox, when the sandbox is on.
    unsandboxed: Vec<String>,
    /// The id and the CLI state of each agent definition.
    agents: Vec<(String, ToolState)>,
    /// The id of the default agent.
    default_agent: String,
    /// The workspace and the project root, or the discovery error.
    workspace: Result<(PathBuf, PathBuf), String>,
    paths: Paths,
    socket: String,
    /// The configuration file of the tmux server, or `None` for the
    /// configuration of the user.
    tmux_conf: Option<PathBuf>,
    /// The setting `tmux.control_mode`.
    control_mode: bool,
    warnings: Vec<String>,
    /// Facts for the operator that do not change the exit code.
    notes: Vec<String>,
}

impl Report {
    fn is_healthy(&self) -> bool {
        let tools = [&self.tools.bd, &self.tools.tmux, &self.tools.claude];
        tools.iter().all(|tool| tool.is_ok())
            && self.workspace.is_ok()
            && !matches!(self.sandbox, SandboxState::Missing(_))
            && !matches!(self.dolt, Some(ToolState::Error(_)))
    }

    fn render(&self) -> String {
        let mut lines: Vec<(String, String)> = vec![
            ("bd".to_owned(), tool(&self.tools.bd)),
            ("tmux".to_owned(), tool(&self.tools.tmux)),
        ];
        lines.extend(self.agents.iter().map(|(id, state)| {
            let mut text = tool(state);
            if self.unsandboxed.contains(id) {
                text.push_str("  (no sandbox)");
            }
            (format!("agent {id}"), text)
        }));
        lines.push(("default agent".to_owned(), self.default_agent_text()));
        lines.push(("sandbox".to_owned(), self.sandbox_text()));
        lines.push(("limactl".to_owned(), tool(&self.limactl)));
        lines.push(("vm".to_owned(), self.vm.clone()));
        match &self.workspace {
            Ok((workspace, root)) => {
                lines.push(("workspace".to_owned(), path(workspace)));
                lines.push(("project root".to_owned(), path(root)));
                if let Some(dolt) = &self.dolt {
                    lines.push(("dolt server".to_owned(), tool(dolt)));
                }
            }
            Err(err) => lines.push(("workspace".to_owned(), format!("missing  {err}"))),
        }
        let config_file = self.paths.config_file();
        let config_state = if config_file.exists() {
            ""
        } else {
            " (not found)"
        };
        lines.extend([
            (
                "config file".to_owned(),
                format!("{}{config_state}", path(&config_file)),
            ),
            ("data dir".to_owned(), path(self.paths.data_dir())),
            ("log file".to_owned(), path(&self.paths.log_file())),
            ("tmux socket".to_owned(), self.socket.clone()),
            ("tmux config".to_owned(), self.tmux_conf_text()),
            ("agent view".to_owned(), self.agent_view_text().to_owned()),
        ]);
        let width = lines
            .iter()
            .map(|(key, _)| key.chars().count())
            .max()
            .unwrap_or(0);
        let mut out = String::new();
        for (key, value) in lines {
            out.push_str(&format!("{key:<width$}  {value}\n"));
        }
        for warning in &self.warnings {
            out.push_str(&format!("warning: {warning}\n"));
        }
        for note in &self.notes {
            out.push_str(&format!("note: {note}\n"));
        }
        out
    }
}

impl Report {
    /// The id of the default agent, or the error when no agent definition
    /// has this id.
    fn default_agent_text(&self) -> String {
        let id = &self.default_agent;
        if self.agents.iter().any(|(agent, _)| agent == id) {
            id.clone()
        } else {
            tool(&self.tools.claude)
        }
    }

    fn sandbox_text(&self) -> String {
        match &self.sandbox {
            SandboxState::Off => "off      agent.sandbox = false or --no-sandbox".to_owned(),
            SandboxState::Ok(program) => format!("ok       {program}"),
            SandboxState::Missing(hint) => format!("missing  {hint}"),
        }
    }

    fn agent_view_text(&self) -> &'static str {
        if self.control_mode {
            "tmux control mode"
        } else {
            "capture-pane at each interval (tmux.control_mode = false)"
        }
    }

    fn tmux_conf_text(&self) -> String {
        let file = self
            .tmux_conf
            .as_deref()
            .map_or_else(|| "~/.tmux.conf (tmux.user_config)".to_owned(), path);
        format!("{file}, read only when the tmux server starts")
    }
}

fn tool(state: &ToolState) -> String {
    match state {
        ToolState::Ok(version) => format!("ok       {version}"),
        ToolState::Missing(hint) => format!("missing  {hint}"),
        ToolState::Error(err) => format!("error    {err}"),
    }
}

fn path(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A report with three agents. `claude` is the state of the default
    /// agent `claude`. The CLI of `codex` is missing.
    fn report(claude: ToolState, workspace: Result<(PathBuf, PathBuf), String>) -> Report {
        Report {
            agents: vec![
                ("claude".into(), claude.clone()),
                (
                    "codex".into(),
                    ToolState::Missing("brew install codex".into()),
                ),
                ("opencode".into(), ToolState::Ok("1.18.3".into())),
            ],
            tools: ToolReport {
                bd: ToolState::Ok("1.0.5".into()),
                tmux: ToolState::Ok("3.8".into()),
                claude,
            },
            sandbox: SandboxState::Ok("Seatbelt (sandbox-exec)"),
            limactl: ToolState::Ok("limactl version 1.2.1".into()),
            vm: "bdm · Running · ssh 127.0.0.1:60022".into(),
            dolt: None,
            unsandboxed: vec!["opencode".into()],
            default_agent: "claude".into(),
            workspace,
            paths: Paths::new("/nonexistent/c", "/nonexistent/d"),
            socket: "bdm".into(),
            tmux_conf: Some(PathBuf::from("/nonexistent/d/tmux.conf")),
            control_mode: true,
            warnings: vec!["a warning".into()],
            notes: vec!["a note".into()],
        }
    }

    #[test]
    fn a_healthy_report_lists_tools_agents_and_paths() {
        let report = report(
            ToolState::Ok("2.1.0 (Claude Code)".into()),
            Ok((PathBuf::from("/repo/.beads"), PathBuf::from("/repo"))),
        );
        // A missing CLI of an agent that is not the default is healthy.
        assert!(report.is_healthy());
        let expected = "\
bd              ok       1.0.5
tmux            ok       3.8
agent claude    ok       2.1.0 (Claude Code)
agent codex     missing  brew install codex
agent opencode  ok       1.18.3  (no sandbox)
default agent   claude
sandbox         ok       Seatbelt (sandbox-exec)
limactl         ok       limactl version 1.2.1
vm              bdm · Running · ssh 127.0.0.1:60022
workspace       /repo/.beads
project root    /repo
config file     /nonexistent/c/config.toml (not found)
data dir        /nonexistent/d
log file        /nonexistent/d/logs/bdm.log
tmux socket     bdm
tmux config     /nonexistent/d/tmux.conf, read only when the tmux server starts
agent view      tmux control mode
warning: a warning
note: a note
";
        assert_eq!(report.render(), expected);
    }

    #[test]
    fn a_note_names_the_project_files_that_a_sandboxed_session_ignores() {
        let claude = AgentDef::builtin("claude").unwrap().unwrap();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let root = tempfile::tempdir().unwrap();
        assert_eq!(ignored_files_note(&claude, root.path()), None);
        std::fs::create_dir_all(root.path().join(".claude/skills")).unwrap();
        for file in [".claude/settings.json", ".mcp.json", "CLAUDE.md"] {
            std::fs::write(root.path().join(file), "{}").unwrap();
        }
        assert_eq!(
            ignored_files_note(&claude, root.path()).as_deref(),
            Some(
                "a sandboxed bead session of Claude Code does not load these files of the \
                 project: .claude/settings.json, .mcp.json, CLAUDE.md, .claude/skills"
            )
        );
        assert_eq!(ignored_files_note(&codex, root.path()), None);
    }

    #[test]
    fn a_missing_sandbox_program_is_not_healthy() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.sandbox = SandboxState::Missing("bwrap not on the PATH".into());
        assert!(!report.is_healthy());
        assert!(has_line(
            &report.render(),
            "sandbox",
            "missing  bwrap not on the PATH"
        ));
        report.sandbox = SandboxState::Off;
        assert!(report.is_healthy());
        assert!(has_line(
            &report.render(),
            "sandbox",
            "off      agent.sandbox = false or --no-sandbox"
        ));
        assert_eq!(SandboxState::check(false), SandboxState::Off);
        if cfg!(target_os = "macos") {
            assert!(matches!(SandboxState::check(true), SandboxState::Ok(_)));
        }
    }

    #[test]
    fn the_server_mode_gives_warnings_for_the_sandboxed_agents() {
        let claude = AgentDef::builtin("claude").unwrap().unwrap();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let defs = [&claude, &codex];
        let port = BdServer::Port {
            host: "127.0.0.1".to_owned(),
            port: Some(3307),
        };
        let warnings = server_warnings(&defs, &port, false);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().all(|w| w.starts_with(
            "the workspace uses the bd server mode with the port 127.0.0.1:3307, and the sandbox of "
        )));
        // The opt-in opens the local ports for Claude Code on macOS only.
        // When it opens them, it gives a warning.
        let warnings = server_warnings(&defs, &port, true);
        let refused = if cfg!(target_os = "macos") { 1 } else { 2 };
        let opened = usize::from(cfg!(target_os = "macos"));
        assert_eq!(warnings.len(), refused + opened, "{warnings:?}");
        assert!(
            warnings[refused - 1].contains("the sandbox of Codex"),
            "{warnings:?}"
        );
        if cfg!(target_os = "macos") {
            assert_eq!(
                warnings[1],
                "agent.sandbox_local_ports = true: the workspace uses the bd server mode with \
                 the port 127.0.0.1:3307, so the sandbox of Claude Code lets the commands \
                 connect to all local ports"
            );
        }
        let socket = BdServer::Socket(vec![PathBuf::from("/tmp/dolt.sock")]);
        assert_eq!(server_warnings(&defs, &socket, true).len(), refused);
        let warnings = server_warnings(&defs, &socket, false);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let remote = BdServer::Port {
            host: "db.example".to_owned(),
            port: Some(3307),
        };
        assert_eq!(server_warnings(&defs, &remote, true).len(), 2);
    }

    #[test]
    fn a_missing_limactl_is_a_warning_and_keeps_the_report_healthy() {
        let missing = limactl_state(Err(VmError::LimactlMissing));
        assert!(
            matches!(&missing, ToolState::Missing(hint) if hint.contains("brew install lima")),
            "{missing:?}"
        );
        assert_eq!(
            limactl_state(Ok("limactl version 2.0.0".into())),
            ToolState::Ok("limactl version 2.0.0".into())
        );
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.limactl = missing;
        report.vm = format!("bdm · {}", VmState::NoLimactl.line());
        assert!(report.is_healthy());
        let text = report.render();
        assert!(
            has_line(
                &text,
                "limactl",
                "missing  install Lima 1.0 or later, for example `brew install lima`"
            ),
            "{text}"
        );
        assert!(
            has_line(&text, "vm", "bdm · limactl is not installed"),
            "{text}"
        );
    }

    #[test]
    fn a_dolt_server_that_does_not_run_is_an_error() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        assert_eq!(dolt_state(Ok(None), None), None);
        report.dolt = dolt_state(Ok(Some("127.0.0.1:3307".into())), None);
        assert!(report.is_healthy());
        assert!(has_line(
            &report.render(),
            "dolt server",
            "ok       runs at 127.0.0.1:3307"
        ));
        report.dolt = dolt_state(
            Err(VmError::DoltDown {
                address: "127.0.0.1:3307".into(),
                error: "Connection refused (os error 61)".into(),
                start: "`bd dolt start` in the project".into(),
            }),
            None,
        );
        assert!(!report.is_healthy());
        let text = report.render();
        assert!(
            has_line(
                &text,
                "dolt server",
                "error    the Dolt server of the project does not run at 127.0.0.1:3307 \
                 (Connection refused (os error 61)). Start it with `bd dolt start` in the project"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_agent_view_line_names_the_capture_without_control_mode() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.control_mode = false;
        assert!(has_line(
            &report.render(),
            "agent view",
            "capture-pane at each interval (tmux.control_mode = false)"
        ));
    }

    #[test]
    fn user_config_shows_the_tmux_config_of_the_user() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.tmux_conf = None;
        assert!(has_line(
            &report.render(),
            "tmux config",
            "~/.tmux.conf (tmux.user_config), read only when the tmux server starts"
        ));
    }

    #[test]
    fn a_missing_tool_or_workspace_is_not_healthy() {
        let missing = report(
            ToolState::Missing("npm install".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        assert!(!missing.is_healthy());
        assert!(has_line(
            &missing.render(),
            "agent claude",
            "missing  npm install"
        ));
        let no_workspace = report(ToolState::Ok("1".into()), Err("no workspace".into()));
        assert!(!no_workspace.is_healthy());
        let text = no_workspace.render();
        assert!(
            has_line(&text, "workspace", "missing  no workspace"),
            "{text}"
        );
        assert!(!text.contains("project root"));
    }

    #[test]
    fn an_unknown_default_agent_is_not_healthy() {
        let mut report = report(
            ToolState::Error("unknown agent \"nope\"".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.default_agent = "nope".into();
        report.agents[0].1 = ToolState::Ok("2.1.0".into());
        assert!(!report.is_healthy());
        let text = report.render();
        assert!(
            has_line(&text, "default agent", "error    unknown agent \"nope\""),
            "{text}"
        );
        assert!(has_line(&text, "agent claude", "ok       2.1.0"), "{text}");
    }

    fn has_line(text: &str, key: &str, value: &str) -> bool {
        text.lines().any(|line| {
            line.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start() == value)
        })
    }
}
