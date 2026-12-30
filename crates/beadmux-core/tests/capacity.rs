//! The recorder of the usage limits (ARCHITECTURE 8.35) in the settings file
//! of a session that the runtime starts. A fake `tmux` keeps the session, so
//! no agent runs. Also the access of a sandboxed session to the limits.

use std::path::{Path, PathBuf};
use std::time::Duration;

use beadmux_core::agent::root_lock::LockProgram;
use beadmux_core::runtime::{Runtime, RuntimeOptions};
use beadmux_core::{AgentRegistry, Config, Paths};
use serde_json::Value;

/// The files of a session that started.
struct Started {
    _dir: tempfile::TempDir,
    paths: Paths,
    name: String,
}

impl Started {
    fn json(&self, file: PathBuf) -> Value {
        serde_json::from_slice(&std::fs::read(file).expect("file")).expect("JSON")
    }

    fn settings(&self) -> Value {
        self.json(self.paths.session_settings_file(&self.name))
    }
}

/// Starts `agent` on a bead and returns the settings file of the session.
/// `project_settings` is the content of `.claude/settings.json`.
async fn settings(agent: &str, project_settings: &str) -> Value {
    start(agent, project_settings, false).await.settings()
}

async fn start(agent: &str, project_settings: &str, sandbox: bool) -> Started {
    let dir = tempfile::tempdir().expect("temporary directory");
    let base = std::fs::canonicalize(dir.path()).expect("canonical path");
    let root = base.join("project");
    for name in [".beads", ".claude"] {
        std::fs::create_dir_all(root.join(name)).expect("directory");
    }
    std::fs::write(root.join(".claude/settings.json"), project_settings).expect("settings");
    let mut config = Config::default();
    config.agent.sandbox = sandbox;
    config.agent.default = agent.to_owned();
    if !sandbox {
        // The test must not depend on the settings of the user. A sandboxed
        // start refuses this argument.
        config.agents.entry("claude".to_owned()).or_default().args =
            vec!["--setting-sources=project".to_owned()];
    }
    let socket = "bdm-test-capacity".to_owned();
    let tmux =
        beadmux_tmux::Tmux::new(socket.clone()).with_binary(beadmux_testutil::fake_tmux(&base));
    let options = RuntimeOptions {
        tmux_socket: socket,
        bd: None,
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
    Started {
        _dir: dir,
        name: view.session.name,
        paths,
    }
}

/// The rules of the two agents open the directory with the limits for reads
/// only. Both directories exist before the start: bubblewrap cannot bind an
/// absent one, and Codex on Linux denies only what exists.
#[tokio::test]
async fn a_sandboxed_session_reads_only_the_directory_with_the_limits() {
    let text = |path: &Path| path.display().to_string();
    let closed = |paths: &Paths| {
        let data = paths.data_dir();
        [
            data.to_owned(),
            paths.capacity_work_dir(),
            paths.slots_dir(),
        ]
    };
    let started = start("claude", "{}", true).await;
    let capacity = started.paths.capacity_dir();
    assert!(capacity.is_dir() && started.paths.capacity_work_dir().is_dir());
    let filesystem = &started.settings()["sandbox"]["filesystem"];
    let has = |list: &str, path: &Path| {
        let list = filesystem[list].as_array().expect("a list");
        list.contains(&Value::from(text(path)))
    };
    assert!(has("allowRead", &capacity), "{filesystem}");
    assert!(!has("allowWrite", &capacity), "{filesystem}");
    for path in closed(&started.paths) {
        assert!(!has("allowRead", &path) && !has("allowWrite", &path));
    }

    let started = start("codex", "{}", true).await;
    let capacity = started.paths.capacity_dir();
    assert!(capacity.is_dir() && started.paths.capacity_work_dir().is_dir());
    let plan = started.json(started.paths.session_plan_file(&started.name));
    let argv = plan["argv"].as_array().expect("argv");
    let profile = argv
        .iter()
        .filter_map(Value::as_str)
        .find(|arg| arg.starts_with("permissions="))
        .expect("the permission profile");
    let profile: toml::Table = toml::from_str(profile).expect("TOML");
    let filesystem = &profile["permissions"]["beadmux"]["filesystem"];
    let access = |path: &Path| filesystem.get(text(path)).and_then(|v| v.as_str());
    assert_eq!(access(&capacity), Some("read"), "{filesystem}");
    for path in closed(&started.paths) {
        let access = access(&path);
        assert!(!matches!(access, Some("read" | "write")), "{filesystem}");
    }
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
