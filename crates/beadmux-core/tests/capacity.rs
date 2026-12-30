//! The recorder of the usage limits (ARCHITECTURE 8.35) in the settings file
//! of a session that the runtime starts. A fake `tmux` keeps the session, so
//! no agent runs.

use std::path::PathBuf;
use std::time::Duration;

use beadmux_core::agent::root_lock::LockProgram;
use beadmux_core::runtime::{Runtime, RuntimeOptions};
use beadmux_core::{AgentRegistry, Config, Paths};
use serde_json::Value;

/// Starts `agent` on a bead and returns the settings file of the session.
/// `project_settings` is the content of `.claude/settings.json`.
async fn settings(agent: &str, project_settings: &str) -> Value {
    let dir = tempfile::tempdir().expect("temporary directory");
    let base = std::fs::canonicalize(dir.path()).expect("canonical path");
    let root = base.join("project");
    for name in [".beads", ".claude"] {
        std::fs::create_dir_all(root.join(name)).expect("directory");
    }
    std::fs::write(root.join(".claude/settings.json"), project_settings).expect("settings");
    let mut config = Config::default();
    config.agent.sandbox = false;
    config.agent.default = agent.to_owned();
    // The test must not depend on the settings of the user.
    config.agents.entry("claude".to_owned()).or_default().args =
        vec!["--setting-sources=project".to_owned()];
    let socket = "bdm-test-capacity".to_owned();
    let tmux =
        beadmux_tmux::Tmux::new(socket.clone()).with_binary(beadmux_testutil::fake_tmux(&base));
    let options = RuntimeOptions {
        tmux_socket: socket,
        bdm_exe: PathBuf::from("/opt/bdm"),
        project_root: root.clone(),
        workspace: root.join(".beads"),
        monitor_interval: Duration::from_secs(60),
        gh: base.join("no-gh"),
        lock_program: Some(LockProgram::Bubblewrap(beadmux_testutil::fake_bwrap(&base))),
    };
    let paths = Paths::new(base.join("config"), base.join("data"));
    let agents = AgentRegistry::builtin().expect("definitions");
    let runtime = Runtime::open_with_tmux(paths.clone(), config, agents, options, tmux)
        .await
        .expect("runtime");
    let view = runtime
        .start_agent("x-1", "Title", (80, 24))
        .await
        .expect("start");
    let file = paths.session_settings_file(&view.session.name);
    serde_json::from_slice(&std::fs::read(file).expect("settings file")).expect("JSON")
}

#[tokio::test]
async fn a_claude_session_gets_the_recorder_and_its_hooks() {
    let settings = settings("claude", "{}").await;
    assert_eq!(settings["statusLine"]["command"], "/opt/bdm status-line");
    assert!(settings["hooks"]["Stop"].is_array());
}

#[tokio::test]
async fn a_session_starts_without_the_recorder() {
    let line = r#"{"statusLine": {"type": "command", "command": "x"}}"#;
    for (agent, project) in [("claude", line), ("claude", "not json"), ("codex", "{}")] {
        let settings = settings(agent, project).await;
        assert_eq!(settings.get("statusLine"), None, "{agent} {project}");
        assert!(settings["hooks"].is_object());
    }
}
