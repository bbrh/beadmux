//! `bdd doctor`: checks the tools and shows the paths of `bdd`. The exit
//! code is 1 when a tool or the workspace is missing.
//!
//! The command does not need a workspace, so it also works when `bd` is
//! missing.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bdd_beads::{BdCli, BdCliConfig};
use bdd_core::{AgentRegistry, Config, Paths, tmux_conf};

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
    let warnings = config_warnings
        .iter()
        .map(ToString::to_string)
        .chain(agent_warnings.iter().map(ToString::to_string))
        .collect();
    let report = Report {
        tools: ToolReport::check(&bd, &config, &agents).await,
        agent: config.agent.default.clone(),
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

struct Report {
    tools: ToolReport,
    /// The id of the default agent.
    agent: String,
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
        tools.iter().all(|tool| tool.is_ok()) && self.workspace.is_ok()
    }

    fn render(&self) -> String {
        let mut lines: Vec<(String, String)> = vec![
            ("bd".to_owned(), tool(&self.tools.bd)),
            ("tmux".to_owned(), tool(&self.tools.tmux)),
            (self.agent.clone(), tool(&self.tools.claude)),
        ];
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

    fn report(claude: ToolState, workspace: Result<(PathBuf, PathBuf), String>) -> Report {
        Report {
            tools: ToolReport {
                bd: ToolState::Ok("1.0.5".into()),
                tmux: ToolState::Ok("3.8".into()),
                claude,
            },
            agent: "claude".into(),
            workspace,
            paths: Paths::new("/nonexistent/c", "/nonexistent/d"),
            socket: "bdd".into(),
            tmux_conf: Some(PathBuf::from("/nonexistent/d/tmux.conf")),
            control_mode: true,
            warnings: vec!["a warning".into()],
        }
    }

    #[test]
    fn a_healthy_report_lists_tools_and_paths() {
        let report = report(
            ToolState::Ok("2.1.0 (Claude Code)".into()),
            Ok((PathBuf::from("/repo/.beads"), PathBuf::from("/repo"))),
        );
        assert!(report.is_healthy());
        let expected = "\
bd            ok       1.0.5
tmux          ok       3.8
claude        ok       2.1.0 (Claude Code)
workspace     /repo/.beads
project root  /repo
config file   /nonexistent/c/config.toml (not found)
data dir      /nonexistent/d
log file      /nonexistent/d/logs/bdd.log
tmux socket   bdd
tmux config   /nonexistent/d/tmux.conf, read only when the tmux server starts
agent view    tmux control mode
warning: a warning
";
        assert_eq!(report.render(), expected);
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
            "claude",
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

    fn has_line(text: &str, key: &str, value: &str) -> bool {
        text.lines().any(|line| {
            line.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start() == value)
        })
    }
}
