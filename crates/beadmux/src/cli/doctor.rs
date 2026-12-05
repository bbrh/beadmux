//! `bdm doctor`: checks the tools and shows the paths of `bdm`. The exit
//! code is 1 when `bd`, tmux, the CLI of the default agent or the workspace
//! is missing. The command shows the CLI of each agent definition, but only
//! the default agent changes the exit code.
//!
//! With the sandbox on, the command also checks the sandbox program:
//! `sandbox-exec` on macOS, `bwrap` and `socat` on Linux. A missing program
//! gives the exit code 1. An agent without a sandbox gets `(no sandbox)`,
//! and a setting that a sandboxed start refuses gives a warning. A
//! workspace in the `bd` server mode also gives a warning: the sandbox
//! blocks the connection of `bd` to the Dolt server on a local port.
//!
//! The command does not need a workspace, so it also works when `bd` is
//! missing.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use beadmux_beads::{BdCli, BdCliConfig};
use beadmux_core::agent::launch::check_sandbox;
use beadmux_core::{AgentRegistry, Config, CoreError, Paths, tmux_conf};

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
    if config.agent.sandbox {
        for def in agents.defs() {
            match check_sandbox(def, &config.agent_config(&def.id)) {
                Ok(_) => {}
                Err(CoreError::NoSandbox { .. }) => unsandboxed.push(def.id.clone()),
                Err(err) => warnings.push(err.to_string()),
            }
        }
        if unsandboxed.contains(&config.agent.default) {
            warnings.push(format!(
                "the default agent {} has no sandbox, so a bead start needs --no-sandbox \
                 or agent.sandbox = false",
                config.agent.default
            ));
        }
        if let Ok((workspace, _)) = &workspace
            && uses_server_mode(workspace)
        {
            warnings.push(
                "the workspace uses the bd server mode, and the sandbox blocks the connection \
                 of bd to the Dolt server on a local port. Start with --no-sandbox, or allow \
                 the local ports (README, \"The sandbox of the bead agents\")"
                    .to_owned(),
            );
        }
    }
    let (tools, agent_clis) = ToolReport::check_all(&bd, &config, &agents).await;
    let report = Report {
        tools,
        sandbox: SandboxState::check(config.agent.sandbox),
        unsandboxed,
        agents: agent_clis,
        default_agent: config.agent.default.clone(),
        workspace,
        tmux_conf: tmux_conf::config_file(&paths, &config),
        paths,
        socket: config.tmux.socket.clone(),
        control_mode: config.tmux.control_mode,
        warnings,
    };
    print!("{}", report.render());
    Ok(if report.is_healthy() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// True when `metadata.json` of the workspace sets `"dolt_mode": "server"`.
fn uses_server_mode(workspace: &Path) -> bool {
    std::fs::read(workspace.join("metadata.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|meta| meta["dolt_mode"] == "server")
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
}

impl Report {
    fn is_healthy(&self) -> bool {
        let tools = [&self.tools.bd, &self.tools.tmux, &self.tools.claude];
        tools.iter().all(|tool| tool.is_ok())
            && self.workspace.is_ok()
            && !matches!(self.sandbox, SandboxState::Missing(_))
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
        match &self.workspace {
            Ok((workspace, root)) => {
                lines.push(("workspace".to_owned(), path(workspace)));
                lines.push(("project root".to_owned(), path(root)));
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
            unsandboxed: vec!["opencode".into()],
            default_agent: "claude".into(),
            workspace,
            paths: Paths::new("/nonexistent/c", "/nonexistent/d"),
            socket: "bdm".into(),
            tmux_conf: Some(PathBuf::from("/nonexistent/d/tmux.conf")),
            control_mode: true,
            warnings: vec!["a warning".into()],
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
workspace       /repo/.beads
project root    /repo
config file     /nonexistent/c/config.toml (not found)
data dir        /nonexistent/d
log file        /nonexistent/d/logs/bdm.log
tmux socket     bdm
tmux config     /nonexistent/d/tmux.conf, read only when the tmux server starts
agent view      tmux control mode
warning: a warning
";
        assert_eq!(report.render(), expected);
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
    fn the_server_mode_comes_from_the_metadata_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!uses_server_mode(dir.path()));
        let meta = dir.path().join("metadata.json");
        std::fs::write(&meta, r#"{"backend": "dolt", "dolt_mode": "embedded"}"#).unwrap();
        assert!(!uses_server_mode(dir.path()));
        std::fs::write(&meta, r#"{"backend": "dolt", "dolt_mode": "server"}"#).unwrap();
        assert!(uses_server_mode(dir.path()));
        std::fs::write(&meta, "not json").unwrap();
        assert!(!uses_server_mode(dir.path()));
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
