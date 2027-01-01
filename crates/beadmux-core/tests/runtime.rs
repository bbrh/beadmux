//! Integration tests of the runtime with a real tmux. Each test uses its own
//! server on a private socket and kills it at the end. A fake agent script
//! replaces `claude`: it writes its arguments, its directory and its
//! environment to `<data>/argv/`, then echoes the lines that it reads.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beadmux_core::agent::prompt::{PROMPT_LIMIT, PromptProblem, render_prompt};
use beadmux_core::agent::root_lock::{LockProgram, LockState, RootLock};
use beadmux_core::config::{DEFAULT_PROMPT, PROJECT_SYSTEM_PROMPT};
use beadmux_core::expected::{PathState, SessionPaths};
use beadmux_core::promote::{RouteStep, SessionPromotion, Via};
use beadmux_core::runtime::{
    BranchOutcome, CaptureRequest, CursorStyle, EarlierWork, OPTION_AGENT_SESSION, OPTION_BRANCH,
    OPTION_WORKDIR, OPTION_WORKTREE, Runtime, RuntimeOptions, StartOptions, StartWarning,
};
use beadmux_core::terminal::{TerminalView, WindowMode};
use beadmux_core::worktree::default_branch;
use beadmux_core::{
    AgentConfig, AgentRegistry, AgentSession, AgentStatus, BeadBrief, BeadContent, Config,
    CoreError, EffortChoice, HookRecord, HookStatus, ModelChoice, Paths, ReviewBrief, RootState,
    SessionStore, WorktreeCounts, WorktreeState,
};
use beadmux_testutil::{until_free, until_free_async};
use beadmux_tmux::{NewSession, OPTION_AGENT, OPTION_BEAD, OPTION_PROJECT, Tmux};
use chrono::{TimeDelta, Utc};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);

/// Writes its arguments, directory and environment, then echoes input lines.
const AGENT: &str = r#"
dir="$BDM_DATA_DIR/argv"
mkdir -p "$dir"
for arg in "$@"; do printf '%s\0' "$arg"; done > "$dir/$BDM_SESSION.tmp"
pwd -P > "$dir/$BDM_SESSION.cwd"
env | grep -E '^(BDM_|BEADS_)' | sort > "$dir/$BDM_SESSION.env"
mv "$dir/$BDM_SESSION.tmp" "$dir/$BDM_SESSION"
echo "fake agent ready"
while IFS= read -r line; do echo "got: $line"; done
"#;

/// Sets the pane title to each line that it reads, with OSC 2.
const TITLE_AGENT: &str = r#"
echo "fake agent ready"
while IFS= read -r line; do printf '\033]2;%s\007' "$line"; echo "title: $line"; done
"#;

/// Asks for bracketed paste and shows each byte that it reads: ESC as `^[`
/// and CR as `^M`.
const PASTE_AGENT: &str = r"stty raw -echo; printf '\033[?2004hfake agent ready\r\n'; exec cat -uv";

/// Writes its arguments, prints a message and exits with code 3.
const FAILING_AGENT: &str = r#"
dir="$BDM_DATA_DIR/argv"
mkdir -p "$dir"
for arg in "$@"; do printf '%s\0' "$arg"; done > "$dir/$BDM_SESSION"
echo "fake agent failed"
exit 3
"#;

/// The start of a fake OpenCode, before [`AGENT`]. `session list` writes
/// the lines of the file `opencode-sessions` next to the script as a JSON
/// array. A start with `--prompt=` adds a session of its directory to the
/// file. The list command runs without the `BDM_` variables.
const OPENCODE: &str = r#"
list="$(dirname "$0")/opencode-sessions"
if [ "$1" = session ]; then
  printf '['
  sep=''
  if [ -f "$list" ]; then
    while IFS= read -r line; do printf '%s%s' "$sep" "$line"; sep=','; done < "$list"
  fi
  printf ']\n'
  exit 0
fi
case "$1" in
--prompt=*)
  created=$(perl -MTime::HiRes=time -e 'printf("%d", time() * 1000)')
  printf '{"id":"ses_fake%s","title":"t","created":%s,"directory":"%s"}\n' \
    "$$" "$created" "$(pwd -P)" >> "$list"
  ;;
esac
"#;

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);

/// A temporary project with a workspace, `bdm` directories, a fake agent
/// and a private tmux server. Drop kills the server.
struct TestEnv {
    _dir: tempfile::TempDir,
    root: PathBuf,
    workspace: PathBuf,
    paths: Paths,
    socket: String,
    tmux: Tmux,
    agent: PathBuf,
    /// The fake sandbox program of a locked project session.
    bwrap: PathBuf,
}

impl TestEnv {
    fn new(agent_body: &str) -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        let root = base.join("project");
        let workspace = root.join(".beads");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let paths = Paths::new(base.join("config"), base.join("data"));
        let agent = base.join("fake-agent.sh");
        beadmux_testutil::write_executable(&agent, &format!("#!/bin/sh\n{agent_body}"));
        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let socket = format!("bdm-test-{}-{n}", std::process::id());
        let tmux = Tmux::new(socket.clone()).with_config_file("/dev/null");
        Self {
            _dir: dir,
            root,
            workspace,
            paths,
            socket,
            tmux,
            agent,
            bwrap: beadmux_testutil::fake_bwrap(&base),
        }
    }

    /// The fake agent for Claude, without the sandbox: `bdm_exe` of
    /// [`TestEnv::options`] is not a real program.
    fn config(&self) -> Config {
        let mut config = Config::default();
        config.agent.sandbox = false;
        config.agents.insert(
            "claude".to_owned(),
            AgentConfig {
                command: Some(self.agent.display().to_string()),
                ..AgentConfig::default()
            },
        );
        config
    }

    fn options(&self, monitor_interval: Duration) -> RuntimeOptions {
        RuntimeOptions {
            tmux_socket: self.socket.clone(),
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            project_root: self.root.clone(),
            workspace: self.workspace.clone(),
            monitor_interval,
            gh: self.agent.with_file_name("no-gh"),
            lock_program: Some(LockProgram::Bubblewrap(self.bwrap.clone())),
        }
    }

    async fn open(&self) -> Runtime {
        self.open_with_interval(Duration::from_secs(1)).await
    }

    /// Opens the runtime like `bdm` does, with the tmux configuration file of
    /// `bdm`.
    async fn open_like_bdm(&self) -> Runtime {
        let agents = AgentRegistry::builtin().expect("agents");
        Runtime::open(
            self.paths.clone(),
            self.config(),
            agents,
            self.options(Duration::from_secs(1)),
        )
        .await
        .expect("open runtime")
    }

    /// Makes the project root a git repository with one commit.
    fn git_init(&self) {
        self.git_init_at(&self.root);
    }

    /// Makes `top` a git repository with one commit that has the README of
    /// the project root.
    fn git_init_at(&self, top: &Path) {
        std::fs::write(self.root.join("README.md"), "test\n").expect("write readme");
        git(top, &["init", "-q"]);
        git(&self.root, &["add", "README.md"]);
        git(
            top,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
    }

    async fn open_with_interval(&self, interval: Duration) -> Runtime {
        self.open_with(self.config(), interval).await
    }

    async fn open_with(&self, config: Config, interval: Duration) -> Runtime {
        let agents = AgentRegistry::builtin().expect("agents");
        Runtime::open_with_tmux(
            self.paths.clone(),
            config,
            agents,
            self.options(interval),
            self.tmux.clone(),
        )
        .await
        .expect("open runtime")
    }

    fn project_key(&self) -> String {
        self.workspace.display().to_string()
    }

    fn store(&self) -> SessionStore {
        SessionStore::for_workspace(&self.paths, &self.workspace)
    }

    /// The session file of the fake OpenCode ([`OPENCODE`]).
    fn opencode_sessions(&self) -> PathBuf {
        self.agent.with_file_name("opencode-sessions")
    }

    /// The id of the session that the fake OpenCode made at its start.
    fn fake_opencode_session(&self) -> String {
        let text = std::fs::read_to_string(self.opencode_sessions()).expect("session list");
        let ids: Vec<String> = text
            .lines()
            .filter_map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).ok()?;
                let id = value["id"].as_str()?;
                id.starts_with("ses_fake").then(|| id.to_owned())
            })
            .collect();
        assert_eq!(ids.len(), 1, "{text}");
        ids[0].clone()
    }

    fn argv_file(&self, session: &str) -> PathBuf {
        self.paths.data_dir().join("argv").join(session)
    }

    /// Waits until the fake agent wrote its arguments.
    async fn wait_argv(&self, session: &str) -> Vec<String> {
        let path = self.argv_file(session);
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(bytes) = std::fs::read(&path) {
                return String::from_utf8(bytes)
                    .expect("utf-8 argv")
                    .split_terminator('\0')
                    .map(str::to_owned)
                    .collect();
            }
            assert!(Instant::now() < deadline, "no argv file {}", path.display());
            tokio::time::sleep(POLL).await;
        }
    }

    /// Starts a tmux session with the user options of `bdm`, without the runtime.
    async fn raw_session(&self, name: &str, bead: &str, project: &str, extra: &[(&str, &str)]) {
        let mut user_options = vec![
            (OPTION_BEAD.to_owned(), bead.to_owned()),
            (OPTION_PROJECT.to_owned(), project.to_owned()),
            (OPTION_AGENT.to_owned(), "claude".to_owned()),
        ];
        user_options.extend(
            extra
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        self.tmux
            .new_session(&NewSession {
                name: name.to_owned(),
                cwd: self.root.clone(),
                width: 80,
                height: 24,
                env: Vec::new(),
                argv: vec!["sleep".to_owned(), "600".to_owned()],
                user_options,
            })
            .await
            .expect("raw session");
    }

    fn write_hook(&self, session: &str, status: HookStatus, at: chrono::DateTime<Utc>) {
        HookRecord {
            status,
            event: "Test".to_owned(),
            at,
            agent_session_id: None,
            background: false,
        }
        .write(&self.paths.hook_record_file(session))
        .expect("write hook record");
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::process::Command::new("tmux")
            .args(["-L", &self.socket, "kill-server"])
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Some(path) = socket_path(&self.socket) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Runs git in `dir` and returns its stdout. The test fails when git fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8")
}

/// tmux keeps its socket file after `kill-server`.
fn socket_path(socket: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("id").arg("-u").output().ok()?;
    let uid = String::from_utf8(output.stdout).ok()?;
    let dir = std::env::var_os("TMUX_TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    Some(dir.join(format!("tmux-{}", uid.trim())).join(socket))
}

fn record(name: &str, bead: &str, root: &Path) -> AgentSession {
    AgentSession {
        name: name.to_owned(),
        bead_id: bead.to_owned(),
        agent: "claude".to_owned(),
        workdir: root.to_path_buf(),
        agent_session_id: Some(Uuid::new_v4().to_string()),
        created_at: Utc::now() - TimeDelta::minutes(5),
        resumed_at: None,
        start_prompt: false,
        ended_at: None,
        exit_code: None,
        review: None,
        branch_review: None,
        validation: None,
        reading: None,
        worktree: None,
        wrapper: Some(Vec::new()),
        sandbox: None,
        model: None,
        effort: None,
        custom_name: None,
        owner: None,
        promotion: None,
        paths: None,
        start_commit: None,
        root_start: None,
        root_lock: None,
        run: None,
    }
}

fn status_of(runtime: &Runtime, name: &str) -> Option<AgentStatus> {
    runtime
        .sessions()
        .borrow()
        .iter()
        .find(|view| view.session.name == name)
        .map(|view| view.status)
}

/// On Linux, tmux can mark a pane dead at the end of its output before it
/// gets the exit status. Then the pane keeps no exit status.
fn exit_code_is(code: Option<i32>, expected: i32) -> bool {
    code == Some(expected) || (cfg!(target_os = "linux") && code.is_none())
}

/// Runs `refresh` until `check` accepts the status of the session.
async fn wait_status(runtime: &Runtime, name: &str, check: impl Fn(AgentStatus) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        runtime.refresh().await.expect("refresh");
        let status = status_of(runtime, name);
        if status.is_some_and(&check) {
            return;
        }
        assert!(Instant::now() < deadline, "{name}: last status {status:?}");
        tokio::time::sleep(POLL).await;
    }
}

/// Captures the pane until it contains `text`.
async fn wait_pane(runtime: &Runtime, name: &str, text: &str) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let pane = runtime
            .capture(name, CaptureRequest::default())
            .await
            .expect("capture");
        if pane.contains(text) {
            return pane;
        }
        assert!(Instant::now() < deadline, "{name}: no {text:?} in {pane:?}");
        tokio::time::sleep(POLL).await;
    }
}

/// Types `text` into the session, then presses `Enter`.
async fn send_line(runtime: &Runtime, name: &str, text: &str) {
    runtime
        .send_literal(name, text)
        .await
        .expect("send literal");
    runtime
        .send_keys(name, &["Enter"])
        .await
        .expect("send Enter");
}

fn arg_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let index = argv.iter().position(|arg| arg == flag)?;
    argv.get(index + 1).map(String::as_str)
}

#[tokio::test]
async fn open_reconciles_live_exited_and_adopted_sessions() {
    let env = TestEnv::new(AGENT);
    let key = env.project_key();
    let live = record("bdm-t_live", "t.live", &env.root);
    let gone = record("bdm-t_gone", "t.gone", &env.root);
    env.store()
        .update(|records| records.extend([live.clone(), gone.clone()]))
        .expect("seed store");
    let adopted_id = Uuid::new_v4().to_string();
    env.raw_session("bdm-t_live", "t.live", &key, &[]).await;
    env.raw_session(
        "bdm-t_new",
        "t.new",
        &key,
        &[(OPTION_AGENT_SESSION, &adopted_id)],
    )
    .await;
    env.raw_session("bdm-t_other", "t.other", "/elsewhere/.beads", &[])
        .await;
    env.tmux
        .new_session(&NewSession {
            name: "plain".to_owned(),
            cwd: env.root.clone(),
            width: 80,
            height: 24,
            env: Vec::new(),
            argv: vec!["sleep".to_owned(), "600".to_owned()],
            user_options: Vec::new(),
        })
        .await
        .expect("plain session");

    let runtime = env.open().await;
    let sessions = runtime.sessions().borrow().clone();
    let names: Vec<&str> = sessions.iter().map(|v| v.session.name.as_str()).collect();
    assert_eq!(names, ["bdm-t_live", "bdm-t_gone", "bdm-t_new"]);
    assert!(sessions[0].is_live());
    assert_eq!(sessions[0].session.agent_session_id, live.agent_session_id);
    assert_eq!(sessions[1].status, AgentStatus::Exited { code: None });
    assert!(sessions[1].session.ended_at.is_some());
    let adopted = &sessions[2];
    assert!(adopted.is_live());
    assert_eq!(adopted.session.bead_id, "t.new");
    assert_eq!(adopted.session.workdir, env.root);
    assert_eq!(
        adopted.session.agent_session_id.as_deref(),
        Some(adopted_id.as_str())
    );
    assert!(Utc::now() - adopted.session.created_at < TimeDelta::minutes(1));

    let stored = env.store().load().expect("load store");
    assert_eq!(stored.len(), 3);
    assert!(stored[1].ended_at.is_some());
    assert_eq!(stored[2].name, "bdm-t_new");
}

#[tokio::test]
async fn start_runs_the_agent_with_the_launch_plan() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let title = "Fix \"quotes\"; $(rm -rf /) `x`";
    let view = runtime
        .start_agent("t.1", title, (100, 30))
        .await
        .expect("start");
    assert_eq!(view.session.name, "bdm-t_1");
    assert_eq!(view.session.bead_id, "t.1");
    assert_eq!(view.status, AgentStatus::Starting);
    let uuid = view.session.agent_session_id.expect("agent session id");

    let argv = env.wait_argv("bdm-t_1").await;
    assert_eq!(argv[..2], ["--session-id".to_owned(), uuid.to_string()]);
    let settings = arg_after(&argv, "--settings").expect("--settings");
    assert_eq!(
        Path::new(settings),
        env.paths.session_settings_file("bdm-t_1")
    );
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(settings).expect("settings file")).expect("json");
    assert!(settings["hooks"]["Notification"].is_array());
    assert!(arg_after(&argv, "--append-system-prompt").is_some_and(|s| s.contains("t.1")));
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.contains(&format!("bead t.1: \"{title}\"")),
        "{prompt}"
    );

    let data = env.paths.data_dir().join("argv");
    let cwd = std::fs::read_to_string(data.join("bdm-t_1.cwd")).expect("cwd file");
    assert_eq!(Path::new(cwd.trim()), env.root);
    let vars = std::fs::read_to_string(data.join("bdm-t_1.env")).expect("env file");
    assert!(vars.contains("BDM_SESSION=bdm-t_1\n"), "{vars}");
    assert!(
        vars.contains(&format!("BDM_SOCKET={}\n", env.socket)),
        "{vars}"
    );
    assert!(
        vars.contains(&format!("BEADS_DIR={}\n", env.workspace.display())),
        "{vars}"
    );
    assert!(
        vars.contains(&format!(
            "BDM_DATA_DIR={}\n",
            env.paths.data_dir().display()
        )),
        "{vars}"
    );

    let panes = env.tmux.list_panes().await.expect("list panes");
    let pane = panes
        .iter()
        .find(|p| p.session_name == "bdm-t_1")
        .expect("pane");
    assert_eq!(pane.bead.as_deref(), Some("t.1"));
    assert_eq!(pane.project.as_deref(), Some(env.project_key().as_str()));
    assert_eq!(pane.agent.as_deref(), Some("claude"));
    assert_eq!((pane.width, pane.height), (100, 30));

    let stored = env.store().load().expect("load store");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].agent_session_id, Some(uuid));
}

#[tokio::test]
async fn second_start_on_a_live_bead_is_refused() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let err = runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect_err("second start");
    assert!(
        matches!(&err, CoreError::SessionLive { name, bead_id } if name == "bdm-t_1" && bead_id == "t.1"),
        "{err:?}"
    );
    assert_eq!(runtime.sessions().borrow().len(), 1);
}

#[tokio::test]
async fn stop_keeps_the_record_and_resume_starts_it_again() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let view = runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let uuid = view.session.agent_session_id.expect("uuid");
    env.wait_argv("bdm-t_1").await;

    runtime.stop_agent("bdm-t_1").await.expect("stop");
    assert_eq!(
        status_of(&runtime, "bdm-t_1"),
        Some(AgentStatus::Exited { code: None })
    );
    assert!(!env.tmux.has_session("bdm-t_1").await.expect("has-session"));
    let stored = env.store().load().expect("load store");
    assert!(stored[0].ended_at.is_some());
    runtime.stop_agent("bdm-t_1").await.expect("second stop");
    runtime
        .resize("bdm-t_1", 100, 30)
        .await
        .expect("resize of an exited session does nothing");
    assert!(matches!(
        runtime.send_literal("bdm-t_1", "hi").await,
        Err(CoreError::SessionNotLive(_))
    ));

    std::fs::remove_file(env.argv_file("bdm-t_1")).expect("remove argv");
    let resumed = runtime
        .resume_agent("bdm-t_1", (90, 20), None)
        .await
        .expect("resume");
    assert!(resumed.is_live());
    assert!(resumed.session.resumed_at.is_some());
    assert_eq!(resumed.session.ended_at, None);
    assert_eq!(
        resumed.session.agent_session_id.as_deref(),
        Some(uuid.as_str())
    );
    let argv = env.wait_argv("bdm-t_1").await;
    assert_eq!(arg_after(&argv, "--resume"), Some(uuid.as_str()));
    assert!(!argv.iter().any(|arg| arg == "--session-id"));
    // The prompt is only for a start.
    assert!(!argv.iter().any(|arg| arg.contains("--claim")), "{argv:?}");

    let stored = env.store().load().expect("load store");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].resumed_at.is_some());
    assert_eq!(stored[0].ended_at, None);
    assert!(matches!(
        runtime.resume_agent("bdm-t_1", (80, 24), None).await,
        Err(CoreError::SessionLive { .. })
    ));
}

#[tokio::test]
async fn forget_removes_the_record_the_hook_record_and_the_settings() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    assert!(matches!(
        runtime.forget_session("bdm-t_1").await,
        Err(CoreError::SessionLive { .. })
    ));
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    env.write_hook("bdm-t_1", HookStatus::Idle, Utc::now());
    assert!(env.paths.session_settings_file("bdm-t_1").exists());

    runtime.forget_session("bdm-t_1").await.expect("forget");
    assert!(runtime.sessions().borrow().is_empty());
    assert!(env.store().load().expect("load store").is_empty());
    assert!(!env.paths.hook_record_file("bdm-t_1").exists());
    assert!(!env.paths.session_dir("bdm-t_1").exists());
    assert!(matches!(
        runtime.forget_session("bdm-t_1").await,
        Err(CoreError::UnknownSession(_))
    ));
    assert!(matches!(
        runtime.forget_session("../hooks").await,
        Err(CoreError::InvalidSessionName(_))
    ));
}

#[tokio::test]
async fn a_custom_name_stays_after_a_stop_a_resume_and_a_new_runtime() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let title_of = |runtime: &Runtime| {
        let view = runtime.find_session("bdm-t_1").expect("session");
        view.title().map(str::to_owned)
    };
    runtime
        .rename_session("bdm-t_1", Some(" Web\tserver "))
        .await
        .expect("rename");
    assert_eq!(title_of(&runtime).as_deref(), Some("Web server"));
    let stored = env.store().load().expect("load store");
    assert_eq!(stored[0].custom_name.as_deref(), Some("Web server"));

    runtime.stop_agent("bdm-t_1").await.expect("stop");
    runtime
        .resume_agent("bdm-t_1", (80, 24), None)
        .await
        .expect("resume");
    // A new runtime is a new start of bdm.
    let again = env.open().await;
    assert_eq!(title_of(&again).as_deref(), Some("Web server"));

    again.rename_session("bdm-t_1", None).await.expect("reset");
    assert_eq!(env.store().load().expect("load")[0].custom_name, None);
    again
        .rename_session("bdm-t_1", Some("x"))
        .await
        .expect("rename");
    again
        .rename_session("bdm-t_1", Some(" \t"))
        .await
        .expect("an empty name resets");
    assert_eq!(env.store().load().expect("load")[0].custom_name, None);
    assert!(matches!(
        again.rename_session("bdm-none", Some("x")).await,
        Err(CoreError::UnknownSession(_))
    ));

    let terminal = runtime
        .start_terminal(&env.root, (70, 20))
        .await
        .expect("start terminal");
    runtime
        .rename_terminal(&terminal.name, Some("Logs"))
        .await
        .expect("rename terminal");
    let label_of = |runtime: &Runtime| {
        terminals(runtime)
            .into_iter()
            .find(|t| t.name == terminal.name)
            .map(|t| t.label().to_owned())
    };
    assert_eq!(label_of(&runtime).as_deref(), Some("Logs"));
    assert_eq!(label_of(&env.open().await).as_deref(), Some("Logs"));
    runtime
        .rename_terminal(&terminal.name, None)
        .await
        .expect("reset terminal");
    let view = terminals(&runtime)
        .into_iter()
        .find(|t| t.name == terminal.name)
        .expect("terminal");
    assert_eq!(view.custom_name, None);
    assert!(matches!(
        runtime.rename_terminal("bdmsh-none", Some("x")).await,
        Err(CoreError::UnknownSession(_))
    ));
}

fn pane_title_of(runtime: &Runtime, name: &str) -> Option<String> {
    runtime
        .sessions()
        .borrow()
        .iter()
        .find(|view| view.session.name == name)
        .and_then(|view| view.pane_title.clone())
}

/// Sets the pane title through the agent and waits for the label.
async fn wait_pane_title(runtime: &Runtime, name: &str, title: &str, label: Option<&str>) {
    send_line(runtime, name, title).await;
    wait_pane(runtime, name, &format!("title: {title}")).await;
    let deadline = Instant::now() + WAIT;
    loop {
        runtime.refresh().await.expect("refresh");
        let current = pane_title_of(runtime, name);
        if current.as_deref() == label {
            return;
        }
        assert!(Instant::now() < deadline, "{name}: last title {current:?}");
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::test]
async fn a_session_shows_the_pane_title_that_its_agent_sets() {
    let env = TestEnv::new(TITLE_AGENT);
    let runtime = env.open().await;
    let view = runtime
        .start_project_session((80, 24), false)
        .await
        .expect("start");
    let name = view.session.name;
    wait_pane(&runtime, &name, "fake agent ready").await;
    // tmux gives a new pane the host name as its title.
    assert_eq!(pane_title_of(&runtime, &name), None);
    wait_pane_title(&runtime, &name, "⠐ Fix a|~|b", Some("Fix a|~|b")).await;
    // Only the name of the agent or of its program is no label.
    wait_pane_title(&runtime, &name, "✳ fake-agent.sh", None).await;
    wait_pane_title(&runtime, &name, "Two  words", Some("Two words")).await;
    wait_pane_title(&runtime, &name, "Claude Code", None).await;

    // Outside a git repository, the project root has no git state.
    runtime.refresh_worktrees().await;
    assert_eq!(*runtime.root_state().borrow(), None);
    let view = runtime.find_session(&name).expect("session");
    assert_eq!((view.session.root_start, view.root_changes), (None, None));
}

#[tokio::test]
async fn keys_literal_text_and_paste_reach_a_live_agent_only() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    wait_pane(&runtime, "bdm-t_1", "fake agent ready").await;
    runtime
        .send_literal("bdm-t_1", "abc;")
        .await
        .expect("send literal");
    runtime
        .send_keys("bdm-t_1", &["BSpace", "Enter"])
        .await
        .expect("send keys");
    wait_pane(&runtime, "bdm-t_1", "got: abc\n").await;
    // The fake agent reads lines, and the paste ends with a line break.
    runtime
        .paste("bdm-t_1", "pasted; text\n")
        .await
        .expect("paste");
    wait_pane(&runtime, "bdm-t_1", "got: pasted; text").await;
    let (pane, state) = runtime
        .capture_with_state("bdm-t_1", CaptureRequest::default())
        .await
        .expect("capture with state");
    assert!(pane.contains("got: pasted; text"), "{pane}");
    let cursor = state.cursor;
    assert!(cursor.visible && cursor.x == 0, "{cursor:?}");
    assert!(!state.alternate, "{state:?}");

    for result in [
        runtime.send_literal("bdm-nothing", "x").await,
        runtime.send_keys("bdm-nothing", &["Enter"]).await,
        runtime.paste("bdm-nothing", "x").await,
    ] {
        assert!(
            matches!(result, Err(CoreError::UnknownSession(_))),
            "{result:?}"
        );
    }
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    for result in [
        runtime.send_literal("bdm-t_1", "x").await,
        runtime.send_keys("bdm-t_1", &["Enter"]).await,
        runtime.paste("bdm-t_1", "x").await,
    ] {
        assert!(
            matches!(result, Err(CoreError::SessionNotLive(_))),
            "{result:?}"
        );
    }
}

/// The last line of the pane of `name` that is not empty, without the
/// spaces at its end.
async fn last_pane_line(runtime: &Runtime, name: &str) -> String {
    let pane = runtime
        .capture(name, CaptureRequest::default())
        .await
        .expect("capture");
    let last = pane.lines().rev().find(|line| !line.trim().is_empty());
    last.unwrap_or_default().trim_end().to_owned()
}

#[tokio::test]
async fn send_prompt_pastes_the_text_and_one_enter_into_an_idle_session() {
    let env = TestEnv::new(PASTE_AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    wait_pane(&runtime, "bdm-t_1", "fake agent ready").await;
    env.write_hook("bdm-t_1", HookStatus::Idle, Utc::now());
    runtime
        .send_prompt("bdm-t_1", "one\ntwo; 'x' $HOME\n\n")
        .await
        .expect("send prompt");
    // One paste without the line breaks at the end, then one Enter. No key
    // follows later.
    let sent = "^[[200~one^Mtwo; 'x' $HOME^[[201~^M";
    wait_pane(&runtime, "bdm-t_1", sent).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(last_pane_line(&runtime, "bdm-t_1").await, sent);
}

#[tokio::test]
async fn send_prompt_sends_no_key_to_a_session_that_is_not_idle() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let name = "bdm-t_1";
    wait_pane(&runtime, name, "fake agent ready").await;
    let not_idle = |result: Result<(), CoreError>, expected: AgentStatus| match result {
        Err(CoreError::SessionNotIdle { name: got, status }) => {
            assert_eq!((got.as_str(), status), (name, expected));
        }
        other => panic!("{expected:?}: {other:?}"),
    };

    // A text that bdm refuses fails before the status check.
    for text in ["", " \n", "a\u{1b}[201~y"] {
        let result = runtime.send_prompt(name, text).await;
        assert!(
            matches!(result, Err(CoreError::InvalidPrompt(_))),
            "{text:?}: {result:?}"
        );
    }
    // No hook record and no pane rule: the agent starts.
    let before = last_pane_line(&runtime, name).await;
    not_idle(runtime.send_prompt(name, "hi").await, AgentStatus::Starting);
    env.write_hook(name, HookStatus::Running, Utc::now());
    not_idle(runtime.send_prompt(name, "hi").await, AgentStatus::Running);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(last_pane_line(&runtime, name).await, before);

    // Idle passes. The fake agent reads lines, and Enter ends the line.
    env.write_hook(name, HookStatus::Idle, Utc::now());
    runtime
        .send_prompt(name, "hello; $HOME")
        .await
        .expect("send prompt");
    wait_pane(&runtime, name, "got: hello; $HOME").await;

    // A pane that matches a Waiting rule of Claude Code gives Waiting also
    // with the hook status Running: the hook of a dialog comes late
    // (ARCHITECTURE 8.6). The pane gets no key.
    send_line(&runtime, name, "Do you want to proceed?").await;
    wait_pane(&runtime, name, "got: Do you want to proceed?").await;
    env.write_hook(name, HookStatus::Running, Utc::now());
    wait_status(&runtime, name, |status| status == AgentStatus::Waiting).await;
    let before = runtime
        .capture(name, CaptureRequest::default())
        .await
        .expect("capture");
    not_idle(runtime.send_prompt(name, "1\n").await, AgentStatus::Waiting);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = runtime
        .capture(name, CaptureRequest::default())
        .await
        .expect("capture");
    assert_eq!(after, before);

    let result = runtime.send_prompt("bdm-nothing", "hi").await;
    assert!(
        matches!(&result, Err(CoreError::UnknownSession(got)) if got == "bdm-nothing"),
        "{result:?}"
    );
    runtime.stop_agent(name).await.expect("stop");
    let result = runtime.send_prompt(name, "hi").await;
    assert!(
        matches!(
            &result,
            Err(CoreError::SessionNotIdle {
                status: AgentStatus::Exited { .. },
                ..
            })
        ),
        "{result:?}"
    );
}

/// Shows an idle input line of Claude Code below a question of its answer.
const QUESTION_AGENT: &str = r#"
printf 'Would you like to proceed?\n\n  ? for shortcuts\n'
while IFS= read -r line; do echo "got: $line"; done
"#;

/// A menu of Claude Code that sends no hook.
const MENU_AGENT: &str = r#"
printf 'Select model\n\n 1. Default\n 2. Other\n\n Enter to confirm, Esc to exit\n'
while IFS= read -r line; do echo "got: $line"; done
"#;

#[tokio::test]
async fn send_prompt_sends_no_key_to_a_dialog_behind_an_idle_hook() {
    const PERMISSION_AGENT: &str = r#"
printf 'Do you want to proceed?\n 1. Yes\n 2. No\n\n Esc to cancel\n'
while IFS= read -r line; do echo "got: $line"; done
"#;
    for (body, last) in [
        (PERMISSION_AGENT, "Esc to cancel"),
        (MENU_AGENT, "Esc to exit"),
    ] {
        let env = TestEnv::new(body);
        let runtime = env.open().await;
        runtime
            .start_agent("t.1", "One", (80, 24))
            .await
            .expect("start");
        let name = "bdm-t_1";
        let before = wait_pane(&runtime, name, last).await;
        env.write_hook(name, HookStatus::Idle, Utc::now());
        // The hook alone gives Idle.
        wait_status(&runtime, name, |status| status == AgentStatus::Idle).await;
        let result = runtime.send_prompt(name, "1").await;
        assert!(
            matches!(
                &result,
                Err(CoreError::SessionNotIdle {
                    status: AgentStatus::Waiting,
                    ..
                })
            ),
            "{result:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        let after = runtime
            .capture(name, CaptureRequest::default())
            .await
            .expect("capture");
        assert_eq!(after, before);
    }
}

#[tokio::test]
async fn send_prompt_answers_a_question_above_the_input_line() {
    let env = TestEnv::new(QUESTION_AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    wait_pane(&runtime, "bdm-t_1", "? for shortcuts").await;
    env.write_hook("bdm-t_1", HookStatus::Idle, Utc::now());
    runtime
        .send_prompt("bdm-t_1", "yes")
        .await
        .expect("send prompt");
    wait_pane(&runtime, "bdm-t_1", "got: yes").await;
}

#[tokio::test]
async fn only_one_of_two_sends_at_the_same_time_gets_to_the_agent() {
    let env = TestEnv::new(AGENT);
    // Two runtimes with the same directories, as two `bdm send` processes.
    let first = env.open().await;
    first
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let name = "bdm-t_1";
    wait_pane(&first, name, "fake agent ready").await;
    env.write_hook(name, HookStatus::Idle, Utc::now());
    let second = env.open().await;
    // The hook of the agent writes `running` after it got the prompt.
    let hook = async {
        wait_pane(&first, name, "got: ").await;
        env.write_hook(name, HookStatus::Running, Utc::now());
    };
    let (one, two, ()) = tokio::join!(
        first.send_prompt(name, "prompt one"),
        second.send_prompt(name, "prompt two"),
        hook,
    );
    let (sent, refused) = match (one, two) {
        (Ok(()), Err(err)) => ("prompt one", err),
        (Err(err), Ok(())) => ("prompt two", err),
        other => panic!("one send must pass: {other:?}"),
    };
    assert!(
        matches!(
            refused,
            CoreError::SessionNotIdle {
                status: AgentStatus::Running,
                ..
            }
        ),
        "{refused:?}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let pane = first
        .capture(name, CaptureRequest::default())
        .await
        .expect("capture");
    assert_eq!(pane.matches("got: ").count(), 1, "{pane}");
    assert!(pane.contains(&format!("got: {sent}")), "{pane}");
}

#[tokio::test]
async fn capture_and_resize_work_on_a_live_session() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    wait_pane(&runtime, "bdm-t_1", "fake agent ready").await;
    let with_history = runtime
        .capture(
            "bdm-t_1",
            CaptureRequest {
                ansi: true,
                scrollback: 100,
            },
        )
        .await
        .expect("capture with history");
    assert!(with_history.contains("fake agent ready"));

    runtime.resize("bdm-t_1", 120, 40).await.expect("resize");
    let panes = env.tmux.list_panes().await.expect("list panes");
    let pane = panes
        .iter()
        .find(|p| p.session_name == "bdm-t_1")
        .expect("pane");
    assert_eq!((pane.width, pane.height), (120, 40));

    let attach = runtime.attach_command("bdm-t_1");
    let args: Vec<_> = attach.get_args().map(|a| a.to_string_lossy()).collect();
    assert!(args.contains(&env.socket.as_str().into()), "{args:?}");
    assert!(args.contains(&"=bdm-t_1".into()), "{args:?}");
}

#[tokio::test]
async fn hook_records_of_the_current_run_set_the_status() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let before = Utc::now() - TimeDelta::seconds(5);
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");

    let last_activity = || {
        runtime
            .find_session("bdm-t_1")
            .map(|view| view.last_activity)
    };
    // A record of an old run is ignored.
    env.write_hook("bdm-t_1", HookStatus::Waiting, before);
    runtime.refresh().await.expect("refresh");
    assert_eq!(status_of(&runtime, "bdm-t_1"), Some(AgentStatus::Starting));
    let started = runtime.find_session("bdm-t_1").expect("session");
    assert_eq!(started.last_activity, started.session.created_at);

    for (hook, status) in [
        (HookStatus::Waiting, AgentStatus::Waiting),
        (HookStatus::Running, AgentStatus::Running),
        (HookStatus::Idle, AgentStatus::Idle),
    ] {
        let at = Utc::now();
        env.write_hook("bdm-t_1", hook, at);
        runtime.refresh().await.expect("refresh");
        assert_eq!(status_of(&runtime, "bdm-t_1"), Some(status), "{hook:?}");
        assert_eq!(last_activity(), Some(at), "{hook:?}");
    }
}

#[tokio::test]
async fn the_hook_watcher_publishes_a_waiting_status_in_one_second() {
    let env = TestEnv::new(AGENT);
    // The timer alone cannot meet the limit with this interval.
    let runtime = env.open_with_interval(Duration::from_secs(60)).await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let mut sessions = runtime.sessions();
    let monitor = runtime.spawn_monitor();
    // Let the watcher start and the first timer tick pass.
    tokio::time::sleep(Duration::from_millis(500)).await;
    sessions.mark_unchanged();

    let written = Instant::now();
    env.write_hook("bdm-t_1", HookStatus::Waiting, Utc::now());
    let result = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            sessions.changed().await.expect("sessions channel");
            if status_of(&runtime, "bdm-t_1") == Some(AgentStatus::Waiting) {
                break;
            }
        }
    })
    .await;
    monitor.abort();
    assert!(
        result.is_ok(),
        "no Waiting after {:?}: {:?}",
        written.elapsed(),
        status_of(&runtime, "bdm-t_1")
    );
}

#[tokio::test]
async fn a_kill_outside_bdm_shows_exited_in_two_seconds() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let mut sessions = runtime.sessions();
    let monitor = runtime.spawn_monitor();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let killed = Instant::now();
    env.tmux.kill_session("bdm-t_1").await.expect("kill");
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if status_of(&runtime, "bdm-t_1").is_some_and(|s| !s.is_live()) {
                break;
            }
            sessions.changed().await.expect("sessions channel");
        }
    })
    .await;
    monitor.abort();
    assert!(result.is_ok(), "no Exited after {:?}", killed.elapsed());
    let stored = env.store().load().expect("load store");
    assert!(stored[0].ended_at.is_some());
}

#[tokio::test]
async fn a_process_that_exits_at_once_shows_exited_with_its_code() {
    let env = TestEnv::new(FAILING_AGENT);
    let runtime = env.open().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    wait_status(
        &runtime,
        "bdm-t_1",
        |s| matches!(s, AgentStatus::Exited { code } if exit_code_is(code, 3)),
    )
    .await;
    let stored = env.store().load().expect("load store");
    assert!(exit_code_is(stored[0].exit_code, 3), "{stored:?}");
    assert!(stored[0].ended_at.is_some());
    // The dead pane stays, so the output is still visible.
    let pane = runtime
        .capture(
            "bdm-t_1",
            CaptureRequest {
                ansi: false,
                scrollback: 200,
            },
        )
        .await
        .expect("capture dead pane");
    assert!(pane.contains("fake agent failed"), "{pane}");
    // A new start replaces the dead session.
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start again");
}

#[tokio::test]
async fn a_second_process_sees_sessions_that_the_first_starts_and_stops() {
    let env = TestEnv::new(AGENT);
    let first = env.open().await;
    let second = env.open().await;
    let view = first
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");

    second.refresh().await.expect("refresh");
    let seen = second
        .find_session("t.1")
        .expect("session in second runtime");
    assert!(seen.is_live());
    assert_eq!(seen.session.agent_session_id, view.session.agent_session_id);
    assert!(matches!(
        second.start_agent("t.1", "One", (80, 24)).await,
        Err(CoreError::SessionLive { .. })
    ));

    first.stop_agent("bdm-t_1").await.expect("stop");
    second.refresh().await.expect("refresh");
    let seen = second.find_session("bdm-t_1").expect("session");
    assert!(!seen.is_live());
    assert!(seen.session.ended_at.is_some());
}

/// The bead content in the prompt has a size limit, so that the tmux
/// command stays below the limit of tmux, also with the longer epic prompt.
#[tokio::test]
async fn a_start_with_the_largest_bead_content_gives_the_prompt_unchanged() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let section = "Line with \"quotes\", `code`, $(x) and ü;\n".repeat(150);
    let claude = AgentRegistry::builtin().expect("registry");
    let epic_prompt = claude
        .require("claude")
        .expect("claude")
        .epic_prompt
        .clone()
        .expect("epic prompt");
    for (id, issue_type, template) in [
        ("t.1", "task", DEFAULT_PROMPT),
        ("e.1", "epic", epic_prompt.as_str()),
    ] {
        let bead = BeadBrief {
            title: "T".repeat(500),
            issue_type: issue_type.to_owned(),
            content: Some(BeadContent {
                description: section.clone(),
                design: section.clone(),
                acceptance_criteria: section.clone(),
                notes: format!("{section};"),
                comment_count: 3,
            }),
            claimed: true,
            earlier_work: false,
            note: None,
        };
        let started = runtime
            .start_agent_with(id, &bead, options(None, false))
            .await
            .expect("start");
        let argv = env.wait_argv(&started.view.session.name).await;
        let prompt = argv.last().expect("prompt");
        let branch = match &started.view.session.worktree {
            Some(tree) => tree.branch.clone(),
            None => default_branch(id),
        };
        let text = render_prompt(template, id, &branch, &bead);
        assert_eq!(without_heavy_note(prompt), text);
        assert!(prompt.contains("bdm claimed the bead for you."), "{prompt}");
        assert!(prompt.contains("\n\n## Design\n\nLine with"), "{prompt}");
        assert!(
            prompt.contains(&format!("Run `bd show {id}` to read all of it.")),
            "{prompt}"
        );
    }
}

fn brief(title: &str) -> BeadBrief {
    BeadBrief::title_only(title)
}

fn options(worktree: Option<bool>, allow_more: bool) -> StartOptions {
    StartOptions {
        size: (80, 24),
        worktree,
        allow_more,
        agent: None,
        no_wrapper: false,
        ..StartOptions::default()
    }
}

/// The configuration of [`TestEnv::config`], with the fake agent also for
/// Codex and OpenCode.
/// The system prompt of a project session without an owner, with the
/// `bdm_exe` of [`TestEnv::options`].
fn project_system_prompt() -> String {
    PROJECT_SYSTEM_PROMPT.replace("{bdm}", "/usr/local/bin/bdm")
}

fn config_with_all_agents(env: &TestEnv) -> Config {
    let mut config = env.config();
    for id in ["codex", "opencode"] {
        config.agents.insert(
            id.to_owned(),
            AgentConfig {
                command: Some(env.agent.display().to_string()),
                ..AgentConfig::default()
            },
        );
    }
    config
}

#[tokio::test]
async fn a_codex_start_has_no_session_id_and_resumes_the_last_session() {
    let env = TestEnv::new(AGENT);
    let runtime = env
        .open_with(config_with_all_agents(&env), Duration::from_secs(1))
        .await;
    let start = StartOptions {
        agent: Some("codex".to_owned()),
        ..options(Some(false), false)
    };
    let started = runtime
        .start_agent_with("t.1", &brief("One"), start)
        .await
        .expect("start");
    assert_eq!(started.view.session.agent, "codex");
    assert_eq!(started.view.session.agent_session_id, None);
    let argv = env.wait_argv("bdm-t_1").await;
    let prompt = render_prompt(DEFAULT_PROMPT, "t.1", "bead/t.1", &brief("One"));
    let last = argv.last().expect("prompt");
    assert_eq!(without_heavy_note(last), prompt);
    assert_eq!(argv[argv.len() - 2], "--");
    assert_eq!(argv[0], "-c");
    assert!(argv[1].starts_with("developer_instructions=\"You run as an agent under bdm"));
    assert!(!argv.iter().any(|arg| arg == "--session-id"));
    let panes = env.tmux.list_panes().await.expect("list panes");
    let pane = panes
        .iter()
        .find(|p| p.session_name == "bdm-t_1")
        .expect("pane");
    assert_eq!(pane.agent.as_deref(), Some("codex"));
    let stored = env.store().load().expect("load store");
    assert_eq!(stored[0].agent, "codex");
    assert_eq!(stored[0].agent_session_id, None);

    runtime.stop_agent("bdm-t_1").await.expect("stop");
    std::fs::remove_file(env.argv_file("bdm-t_1")).expect("remove argv");
    runtime
        .resume_agent("bdm-t_1", (80, 24), None)
        .await
        .expect("resume");
    let argv = env.wait_argv("bdm-t_1").await;
    assert_eq!(&argv[..2], ["resume", "--last"]);
    assert!(!argv.iter().any(|arg| arg == &prompt));
}

/// The idle screen of Codex before it submits the start prompt. A line of the
/// test starts the turn, and a second line ends it.
const SLOW_CODEX: &str = r#"
input='› Ask Codex to do anything'
printf '  >_ OpenAI Codex (v0.180.0)\n\n%s\n' "$input"
IFS= read -r line
printf '\033[H\033[2J'
printf '› Work on it.\n\n• Working (1s • esc to interrupt)\n\n%s\n' "$input"
IFS= read -r line
printf '\033[H\033[2J'
printf '› Work on it.\n\n• Done.\n\n%s\n' "$input"
while IFS= read -r line; do echo "got: $line"; done
"#;

#[tokio::test]
async fn a_codex_session_is_starting_until_its_first_turn() {
    let env = TestEnv::new(SLOW_CODEX);
    let config = config_with_all_agents(&env);
    let interval = Duration::from_secs(1);
    let runtime = env.open_with(config.clone(), interval).await;
    let start = StartOptions {
        agent: Some("codex".to_owned()),
        ..options(Some(false), false)
    };
    let name = "bdm-t_1";
    runtime
        .start_agent_with("t.1", &brief("One"), start.clone())
        .await
        .expect("start");
    assert!(env.store().load().expect("load store")[0].start_prompt);
    wait_pane(&runtime, name, "Ask Codex").await;
    // Another process sees the same status, and sends no prompt.
    let second = env.open_with(config, interval).await;
    for runtime in [&runtime, &second] {
        runtime.refresh().await.expect("refresh");
        assert_eq!(status_of(runtime, name), Some(AgentStatus::Starting));
        let result = runtime.send_prompt(name, "hi").await;
        assert!(
            matches!(
                &result,
                Err(CoreError::SessionNotIdle {
                    status: AgentStatus::Starting,
                    ..
                })
            ),
            "{result:?}"
        );
    }
    send_line(&runtime, name, "").await;
    wait_status(&runtime, name, |status| status == AgentStatus::Running).await;
    send_line(&runtime, name, "").await;
    wait_status(&runtime, name, |status| status == AgentStatus::Idle).await;

    // Without a prompt, the same screen is idle.
    let no_prompt = StartOptions {
        no_prompt: true,
        ..start
    };
    runtime
        .start_agent_with("t.2", &brief("Two"), no_prompt)
        .await
        .expect("start without a prompt");
    let record = env.store().load().expect("load store");
    let record = record.iter().find(|r| r.bead_id == "t.2").expect("record");
    assert!(!record.start_prompt);
    let name = record.name.clone();
    wait_status(&runtime, &name, |status| status == AgentStatus::Idle).await;
}

#[tokio::test]
async fn an_opencode_resume_finds_the_session_id_and_opens_that_session() {
    let env = TestEnv::new(&format!("{OPENCODE}{AGENT}"));
    let root = env.root.display();
    // An older session in the same directory and a session of a different
    // worktree are not the session of the start.
    std::fs::write(
        env.opencode_sessions(),
        format!(
            "{{\"id\":\"ses_old\",\"created\":1000,\"directory\":\"{root}\"}}\n\
             {{\"id\":\"ses_elsewhere\",\"created\":{},\"directory\":\"/elsewhere\"}}\n",
            Utc::now().timestamp_millis() + 60_000
        ),
    )
    .expect("seed the session list");
    let runtime = env
        .open_with(config_with_all_agents(&env), Duration::from_secs(1))
        .await;
    let start = StartOptions {
        agent: Some("opencode".to_owned()),
        ..options(Some(false), false)
    };
    let started = runtime
        .start_agent_with("t.1", &brief("One"), start)
        .await
        .expect("start");
    assert_eq!(started.view.session.agent_session_id, None);
    let argv = env.wait_argv("bdm-t_1").await;
    let prompt = render_prompt(DEFAULT_PROMPT, "t.1", "bead/t.1", &brief("One"));
    assert_eq!(argv.len(), 1, "{argv:?}");
    assert_eq!(without_heavy_note(&argv[0]), format!("--prompt={prompt}"));
    let id = env.fake_opencode_session();

    runtime.stop_agent("bdm-t_1").await.expect("stop");
    std::fs::remove_file(env.argv_file("bdm-t_1")).expect("remove argv");
    let resumed = runtime
        .resume_agent("bdm-t_1", (80, 24), None)
        .await
        .expect("resume");
    assert_eq!(
        resumed.session.agent_session_id.as_deref(),
        Some(id.as_str())
    );
    let argv = env.wait_argv("bdm-t_1").await;
    assert_eq!(argv, ["--session", id.as_str()]);
    let stored = env.store().load().expect("load store");
    assert_eq!(stored[0].agent_session_id.as_deref(), Some(id.as_str()));
    let option = env
        .tmux
        .display("bdm-t_1", &format!("#{{{OPTION_AGENT_SESSION}}}"))
        .await
        .expect("display");
    assert_eq!(option, id);
}

#[tokio::test]
async fn the_monitor_finds_the_opencode_session_id_of_a_live_session() {
    let env = TestEnv::new(&format!("{OPENCODE}{AGENT}"));
    let runtime = env
        .open_with(config_with_all_agents(&env), Duration::from_millis(100))
        .await;
    let monitor = runtime.spawn_monitor();
    let start = StartOptions {
        agent: Some("opencode".to_owned()),
        ..options(Some(false), false)
    };
    runtime
        .start_agent_with("t.1", &brief("One"), start)
        .await
        .expect("start");
    env.wait_argv("bdm-t_1").await;
    let id = env.fake_opencode_session();

    // The first search comes 2 seconds after the start.
    let deadline = Instant::now() + Duration::from_secs(10);
    let found = loop {
        let view = runtime.find_session("bdm-t_1").expect("session");
        if let Some(found) = view.session.agent_session_id {
            break found;
        }
        assert!(Instant::now() < deadline, "no agent session id");
        tokio::time::sleep(POLL).await;
    };
    assert_eq!(found, id);
    let stored = env.store().load().expect("load store");
    assert_eq!(stored[0].agent_session_id.as_deref(), Some(id.as_str()));
    // The monitor sets the option after it saves the record.
    loop {
        let option = env
            .tmux
            .display("bdm-t_1", &format!("#{{{OPTION_AGENT_SESSION}}}"))
            .await
            .expect("display");
        if option == id {
            break;
        }
        assert!(Instant::now() < deadline, "option: {option:?}");
        tokio::time::sleep(POLL).await;
    }
    monitor.abort();
}

#[tokio::test]
async fn an_opencode_resume_without_a_session_fails_and_keeps_the_last_output() {
    // The session list is empty: OpenCode exited before it got a prompt.
    let env = TestEnv::new(&format!(
        "if [ \"$1\" = session ]; then exit 0; fi\n{FAILING_AGENT}"
    ));
    let runtime = env
        .open_with(config_with_all_agents(&env), Duration::from_secs(1))
        .await;
    let start = StartOptions {
        agent: Some("opencode".to_owned()),
        ..options(Some(false), false)
    };
    runtime
        .start_agent_with("t.1", &brief("One"), start)
        .await
        .expect("start");
    wait_status(&runtime, "bdm-t_1", |s| {
        matches!(s, AgentStatus::Exited { .. })
    })
    .await;

    match runtime.resume_agent("bdm-t_1", (80, 24), None).await {
        Err(CoreError::SessionIdNotFound {
            name,
            agent,
            reason,
        }) => {
            assert_eq!((name.as_str(), agent.as_str()), ("bdm-t_1", "OpenCode"));
            assert!(reason.contains("no new session"), "{reason}");
        }
        other => panic!("unexpected result {other:?}"),
    }
    // The dead pane stays, with the last output of the agent.
    let pane = runtime
        .capture(
            "bdm-t_1",
            CaptureRequest {
                ansi: false,
                scrollback: 200,
            },
        )
        .await
        .expect("capture dead pane");
    assert!(pane.contains("fake agent failed"), "{pane}");
}

#[tokio::test]
async fn a_failed_session_list_gives_its_error() {
    let env = TestEnv::new(&format!(
        "if [ \"$1\" = session ]; then echo 'Error: no database' >&2; exit 2; fi\n{FAILING_AGENT}"
    ));
    let runtime = env
        .open_with(config_with_all_agents(&env), Duration::from_secs(1))
        .await;
    let start = StartOptions {
        agent: Some("opencode".to_owned()),
        ..options(Some(false), false)
    };
    runtime
        .start_agent_with("t.1", &brief("One"), start)
        .await
        .expect("start");
    wait_status(&runtime, "bdm-t_1", |s| {
        matches!(s, AgentStatus::Exited { .. })
    })
    .await;
    match runtime.resume_agent("bdm-t_1", (80, 24), None).await {
        Err(CoreError::SessionIdNotFound { reason, .. }) => {
            assert!(
                reason.ends_with("session list --format json: Error: no database"),
                "{reason}"
            );
        }
        other => panic!("unexpected result {other:?}"),
    }
}

#[tokio::test]
async fn a_start_with_an_unknown_agent_fails_before_it_takes_a_name() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let start = StartOptions {
        agent: Some("nope".to_owned()),
        ..options(None, false)
    };
    assert!(matches!(
        runtime.start_agent_with("t.1", &brief("One"), start).await,
        Err(CoreError::UnknownAgent(id)) if id == "nope"
    ));
    assert!(env.store().load().expect("load store").is_empty());
    assert!(!env.root.join(".bdm").exists());
    let project = StartOptions {
        agent: Some("nope".to_owned()),
        ..options(None, false)
    };
    assert!(matches!(
        runtime.start_project_session_with(project).await,
        Err(CoreError::UnknownAgent(_))
    ));
}

#[tokio::test]
async fn a_start_with_an_unknown_effort_fails_before_it_takes_a_name() {
    let env = TestEnv::new(AGENT);
    let mut config = config_with_all_agents(&env);
    if let Some(opencode) = config.agents.get_mut("opencode") {
        opencode.effort = Some("high".to_owned());
    }
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let huge = EffortChoice::Level("huge".to_owned());
    let refused = |result: Result<(), CoreError>, agent: &str| {
        assert!(
            matches!(&result, Err(CoreError::InvalidEffort { agent: name, .. }) if name == agent),
            "{result:?}"
        );
    };
    let review = ReviewBrief {
        number: 7,
        ..ReviewBrief::default()
    };
    // A level that the agent does not have, and a setting for an agent
    // without effort levels.
    for (agent, name, effort) in [
        ("claude", "Claude Code", Some(huge)),
        ("opencode", "OpenCode", None),
    ] {
        let start = StartOptions {
            agent: Some(agent.to_owned()),
            effort: effort.clone(),
            ..options(None, false)
        };
        refused(
            runtime.check_bead_start(Some(agent), None, effort.as_ref()),
            name,
        );
        let bead = runtime
            .start_agent_with("t.1", &brief("One"), start.clone())
            .await;
        refused(bead.map(|_| ()), name);
        let reviewed = runtime.start_review("t.1", &review, start.clone()).await;
        refused(reviewed.map(|_| ()), name);
        let project = runtime.start_project_session_with(start).await;
        refused(project.map(|_| ()), name);
    }
    assert!(env.store().load().expect("load store").is_empty());
    assert!(!env.root.join(".bdm").exists());
    let no_flag = Some(&EffortChoice::NoFlag);
    assert!(
        runtime
            .check_bead_start(Some("opencode"), None, no_flag)
            .is_ok()
    );
}

#[tokio::test]
async fn a_start_with_a_model_that_is_not_valid_fails_before_it_takes_a_name() {
    let env = TestEnv::new(AGENT);
    let mut config = config_with_all_agents(&env);
    if let Some(opencode) = config.agents.get_mut("opencode") {
        opencode.model = Some(String::new());
    }
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let refused = |result: Result<(), CoreError>| {
        assert!(
            matches!(&result, Err(CoreError::InvalidModel { .. })),
            "{result:?}"
        );
    };
    let review = ReviewBrief {
        number: 7,
        ..ReviewBrief::default()
    };
    let flag = ModelChoice::Model("--dangerous".to_owned());
    for (agent, model) in [("claude", Some(flag)), ("opencode", None)] {
        let start = StartOptions {
            agent: Some(agent.to_owned()),
            model: model.clone(),
            ..options(None, false)
        };
        refused(runtime.check_bead_start(Some(agent), model.as_ref(), None));
        let bead = runtime
            .start_agent_with("t.1", &brief("One"), start.clone())
            .await;
        refused(bead.map(|_| ()));
        let reviewed = runtime.start_review("t.1", &review, start.clone()).await;
        refused(reviewed.map(|_| ()));
        let project = runtime.start_project_session_with(start).await;
        refused(project.map(|_| ()));
    }
    assert!(env.store().load().expect("load store").is_empty());
    assert!(!env.root.join(".bdm").exists());
    let no_flag = Some(&ModelChoice::NoFlag);
    assert!(
        runtime
            .check_bead_start(Some("opencode"), no_flag, None)
            .is_ok()
    );
}

#[tokio::test]
async fn a_resume_gives_the_model_of_the_start_again() {
    let env = TestEnv::new(AGENT);
    let mut config = env.config();
    if let Some(claude) = config.agents.get_mut("claude") {
        claude.model = Some("model-a".to_owned());
    }
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let cases = [
        ("t.1", "bdm-t_1", None, Some("model-a")),
        (
            "t.2",
            "bdm-t_2",
            Some(ModelChoice::Model("model-b".to_owned())),
            Some("model-b"),
        ),
        ("t.3", "bdm-t_3", Some(ModelChoice::NoFlag), None),
    ];
    for (bead, name, model, expected) in cases {
        let start = StartOptions {
            model,
            ..options(Some(false), false)
        };
        let started = runtime
            .start_agent_with(bead, &brief("One"), start)
            .await
            .expect("start");
        assert_eq!(started.view.session.model.as_deref(), expected);
        let argv = env.wait_argv(name).await;
        assert_eq!(arg_after(&argv, "--model"), expected, "{argv:?}");

        runtime.stop_agent(name).await.expect("stop");
        std::fs::remove_file(env.argv_file(name)).expect("remove argv");
        let resumed = runtime
            .resume_agent(name, (80, 24), None)
            .await
            .expect("resume");
        assert_eq!(resumed.session.model.as_deref(), expected);
        let argv = env.wait_argv(name).await;
        assert_eq!(arg_after(&argv, "--model"), expected, "{argv:?}");
    }
}

#[tokio::test]
async fn a_resume_gives_the_effort_of_the_start_again() {
    let env = TestEnv::new(AGENT);
    let mut config = env.config();
    if let Some(claude) = config.agents.get_mut("claude") {
        claude.effort = Some("low".to_owned());
    }
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let cases = [
        ("t.1", "bdm-t_1", None, Some("low")),
        (
            "t.2",
            "bdm-t_2",
            Some(EffortChoice::Level("max".to_owned())),
            Some("max"),
        ),
        ("t.3", "bdm-t_3", Some(EffortChoice::NoFlag), None),
    ];
    for (bead, name, effort, expected) in cases {
        let start = StartOptions {
            effort,
            ..options(Some(false), false)
        };
        let started = runtime
            .start_agent_with(bead, &brief("One"), start)
            .await
            .expect("start");
        assert_eq!(started.view.session.effort.as_deref(), expected);
        let argv = env.wait_argv(name).await;
        assert_eq!(arg_after(&argv, "--effort"), expected, "{argv:?}");

        runtime.stop_agent(name).await.expect("stop");
        std::fs::remove_file(env.argv_file(name)).expect("remove argv");
        let resumed = runtime
            .resume_agent(name, (80, 24), None)
            .await
            .expect("resume");
        assert_eq!(resumed.session.effort.as_deref(), expected);
        let argv = env.wait_argv(name).await;
        assert_eq!(arg_after(&argv, "--effort"), expected, "{argv:?}");
    }
}

#[tokio::test]
async fn more_sessions_on_one_bead_get_numbered_names() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let first = runtime
        .start_agent_with("t.1", &brief("One"), options(None, false))
        .await
        .expect("first start")
        .view;
    assert_eq!(first.session.name, "bdm-t_1");
    let err = runtime
        .start_agent_with("t.1", &brief("One"), options(None, false))
        .await
        .expect_err("a start without allow_more");
    assert!(matches!(err, CoreError::SessionLive { .. }), "{err:?}");
    for expected in ["bdm-t_1-2", "bdm-t_1-3"] {
        let view = runtime
            .start_agent_with("t.1", &brief("One"), options(None, true))
            .await
            .expect("start with allow_more")
            .view;
        assert_eq!(view.session.name, expected);
        assert_eq!(view.session.bead_id, "t.1");
        assert_eq!(view.session.worktree, None);
    }

    // A bead id with the same session name gets the next free name.
    let other = runtime
        .start_agent_with("t_1", &brief("Other"), options(None, false))
        .await
        .expect("start of t_1")
        .view;
    assert_eq!(other.session.name, "bdm-t_1-4");
    let panes = env.tmux.list_panes().await.expect("list panes");
    let bead_of = |name: &str| {
        panes
            .iter()
            .find(|pane| pane.session_name == name)
            .and_then(|pane| pane.bead.clone())
    };
    assert_eq!(bead_of("bdm-t_1-4").as_deref(), Some("t_1"));
    assert_eq!(bead_of("bdm-t_1-2").as_deref(), Some("t.1"));

    // A bead id finds its session only when the bead has one live session.
    assert_eq!(runtime.bead_sessions("t.1").len(), 3);
    match runtime.resolve_session("t.1") {
        Err(CoreError::AmbiguousSession { bead_id, mut names }) => {
            names.sort();
            assert_eq!(bead_id, "t.1");
            assert_eq!(names, vec!["bdm-t_1", "bdm-t_1-2", "bdm-t_1-3"]);
        }
        other => panic!("{other:?}"),
    }
    assert!(runtime.find_session("t.1").is_none());
    assert_eq!(
        runtime.find_session("t_1").map(|view| view.session.name),
        Some("bdm-t_1-4".to_owned())
    );
    assert_eq!(
        runtime
            .find_session("bdm-t_1-2")
            .map(|view| view.session.name),
        Some("bdm-t_1-2".to_owned())
    );
    assert!(matches!(
        runtime.resolve_session("nothing"),
        Err(CoreError::UnknownSession(_))
    ));

    // An exited session of the same bead gives its name to a new session.
    runtime.stop_agent("bdm-t_1-2").await.expect("stop");
    runtime.stop_agent("bdm-t_1-3").await.expect("stop");
    assert_eq!(
        runtime.find_session("t.1").map(|view| view.session.name),
        Some("bdm-t_1".to_owned())
    );
    let again = runtime
        .start_agent_with("t.1", &brief("One"), options(None, true))
        .await
        .expect("start again")
        .view;
    assert_eq!(again.session.name, "bdm-t_1-2");
    let names: Vec<String> = env
        .store()
        .load()
        .expect("load")
        .into_iter()
        .map(|record| record.name)
        .collect();
    assert_eq!(names.iter().filter(|n| *n == "bdm-t_1-2").count(), 1);
}

/// The system prompt of a locked project session.
fn locked_system_prompt() -> String {
    let note = RootLock::note("/usr/local/bin/bdm", false);
    format!("{}\n\n{note}", project_system_prompt())
}

/// The system prompt has the note of the lock only in a locked run.
fn has_lock_note(argv: &[String]) -> bool {
    arg_after(argv, "--append-system-prompt")
        .is_some_and(|text| text.contains("This session is locked"))
}

#[tokio::test]
async fn an_unlock_holds_for_one_run_of_a_project_session() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let view = runtime
        .start_project_session((80, 24), false)
        .await
        .expect("start");
    let name = view.session.name.clone();
    assert_eq!(view.session.root_lock, Some(LockState::Locked));
    assert!(has_lock_note(&env.wait_argv(&name).await));

    // The agent has `BDM_SESSION`. The session continues.
    let err = runtime
        .unlock_session(&name, (80, 24), Some(&name))
        .await
        .expect_err("an unlock by the agent");
    assert!(matches!(err, CoreError::OperatorOnly { .. }), "{err}");
    assert!(runtime.find_session(&name).expect("session").is_live());

    // The operator unlocks the live session: the same conversation resumes.
    std::fs::remove_file(env.argv_file(&name)).expect("remove argv");
    let unlocked = runtime
        .unlock_session(&name, (80, 24), None)
        .await
        .expect("unlock");
    assert_eq!(unlocked.session.root_lock, Some(LockState::Unlocked));
    let argv = env.wait_argv(&name).await;
    let id = view.session.agent_session_id.expect("uuid").to_string();
    assert_eq!(arg_after(&argv, "--resume"), Some(id.as_str()));
    assert!(!has_lock_note(&argv));

    // An ordinary resume locks the session again.
    runtime.stop_agent(&name).await.expect("stop");
    std::fs::remove_file(env.argv_file(&name)).expect("remove argv");
    let locked = runtime
        .resume_agent(&name, (80, 24), None)
        .await
        .expect("resume");
    assert_eq!(locked.session.root_lock, Some(LockState::Locked));
    assert!(has_lock_note(&env.wait_argv(&name).await));
}

#[tokio::test]
async fn a_project_session_does_not_start_without_a_working_lock() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    beadmux_testutil::write_executable(&env.bwrap, "#!/bin/sh\necho no namespace >&2\nexit 1\n");
    let start = |unlock, caller: Option<&str>| StartOptions {
        size: (80, 24),
        unlock,
        caller: caller.map(str::to_owned),
        ..StartOptions::default()
    };
    let err = runtime
        .start_project_session_with(start(false, None))
        .await
        .expect_err("a start without a lock");
    assert!(matches!(err, CoreError::RootLock { .. }), "{err}");
    let text = err.to_string();
    assert!(text.contains("no namespace"), "{text}");
    assert!(text.contains("bdm start --project --unlock"), "{text}");
    assert!(runtime.sessions().borrow().is_empty());

    let err = runtime
        .start_project_session_with(start(true, Some("bdm-root-other")))
        .await
        .expect_err("an unlocked start by an agent");
    assert!(matches!(err, CoreError::OperatorOnly { .. }), "{err}");
    let view = runtime
        .start_project_session_with(start(true, None))
        .await
        .expect("an unlocked start");
    assert_eq!(view.session.root_lock, Some(LockState::Unlocked));
}

#[tokio::test]
async fn a_project_session_runs_in_the_project_root_without_a_bead() {
    let env = TestEnv::new(AGENT);
    // The default `agent.worktree = true` and git do not give a worktree.
    env.git_init();
    let mut config = env.config();
    if let Some(claude) = config.agents.get_mut("claude") {
        claude.args = vec!["--dangerously-skip-permissions".to_owned()];
        claude.permission_mode = Some("bypassPermissions".to_owned());
        claude.actor = Some("agent-{session}".to_owned());
    }
    let open = |config: Config| {
        Runtime::open_with_tmux(
            env.paths.clone(),
            config,
            AgentRegistry::builtin().expect("agents"),
            env.options(Duration::from_secs(1)),
            env.tmux.clone(),
        )
    };
    let runtime = open(config.clone()).await.expect("open runtime");
    let view = runtime
        .start_project_session((80, 24), false)
        .await
        .expect("start");
    let name = "bdm-root-project";
    assert_eq!(view.session.name, name);
    assert!(view.session.is_project());
    assert_eq!(view.session.worktree, None);
    assert_eq!(view.session.workdir, env.root);
    assert!(!env.root.join(".bdm/worktrees").join(name).exists());

    let argv = env.wait_argv(name).await;
    let uuid = view.session.agent_session_id.expect("uuid").to_string();
    let settings = env.paths.session_settings_file(name).display().to_string();
    let plugin_dir = env.paths.session_plugin_dir(name);
    let plugin = plugin_dir.display().to_string();
    let system_prompt = locked_system_prompt();
    let expected = [
        "--session-id",
        &uuid,
        "--settings",
        &settings,
        "--append-system-prompt",
        &system_prompt,
        "--plugin-dir",
        &plugin,
        "--permission-mode",
        "default",
    ];
    assert_eq!(argv, expected);
    for file in [
        ".claude-plugin/plugin.json",
        "skills/harvest/SKILL.md",
        "skills/harvest/scripts/classify.sh",
    ] {
        assert!(plugin_dir.join(file).is_file(), "{file}");
    }
    let data = env.paths.data_dir().join("argv");
    let cwd = std::fs::read_to_string(data.join(format!("{name}.cwd"))).expect("cwd file");
    assert_eq!(Path::new(cwd.trim()), env.root);
    let vars = std::fs::read_to_string(data.join(format!("{name}.env"))).expect("env file");
    assert!(!vars.contains("BEADS_ACTOR"), "{vars}");
    assert!(vars.contains(&format!("BDM_SESSION={name}\n")), "{vars}");
    let panes = env.tmux.list_panes().await.expect("list panes");
    let pane = panes.iter().find(|p| p.session_name == name).expect("pane");
    assert_eq!(pane.bead, None);
    assert_eq!(pane.project.as_deref(), Some(env.project_key().as_str()));

    let err = runtime
        .start_project_session((80, 24), false)
        .await
        .expect_err("a second start without allow_more");
    assert_eq!(
        err.to_string(),
        format!("the project root has a running agent session ({name})")
    );
    let second = runtime
        .start_project_session((80, 24), true)
        .await
        .expect("a second start");
    assert_eq!(second.session.name, "bdm-root-project-2");
    assert_eq!(runtime.bead_sessions("").len(), 2);
    assert!(matches!(
        runtime
            .start_agent_with("", &brief(""), options(None, true))
            .await,
        Err(CoreError::EmptyBeadId)
    ));

    // A resume keeps the permission checks and the system prompt too.
    runtime.stop_agent(name).await.expect("stop");
    std::fs::remove_file(env.argv_file(name)).expect("remove argv");
    runtime
        .resume_agent(name, (80, 24), None)
        .await
        .expect("resume");
    let argv = env.wait_argv(name).await;
    assert_eq!(arg_after(&argv, "--resume"), Some(uuid.as_str()));
    assert_eq!(arg_after(&argv, "--permission-mode"), Some("default"));
    assert_eq!(
        arg_after(&argv, "--append-system-prompt"),
        Some(system_prompt.as_str())
    );
    assert!(!argv.iter().any(|a| a == "--dangerously-skip-permissions"));

    // Without a record, a session without `@bdm_bead` is a project session.
    drop(runtime);
    env.store().update(Vec::clear).expect("clear store");
    let runtime = open(config).await.expect("open again");
    let sessions = runtime.bead_sessions("");
    let mut names: Vec<&str> = sessions.iter().map(|v| v.session.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, [name, "bdm-root-project-2"]);
    assert!(
        sessions
            .iter()
            .all(|v| v.is_live() && v.session.is_project())
    );
}

#[tokio::test]
async fn a_project_session_gets_the_prompt_of_the_caller() {
    let env = TestEnv::new(AGENT);
    let runtime = env
        .open_with(config_with_all_agents(&env), Duration::from_secs(1))
        .await;
    let start = |agent: &str, prompt: &str| StartOptions {
        agent: Some(agent.to_owned()),
        project_prompt: Some(prompt.to_owned()),
        ..options(None, true)
    };

    // A refused prompt fails before the start takes a name.
    for (prompt, expected) in [
        (" \n".to_owned(), PromptProblem::Empty),
        (
            "x".repeat(PROMPT_LIMIT + 1),
            PromptProblem::TooLarge {
                limit: PROMPT_LIMIT,
            },
        ),
        ("a\0b".to_owned(), PromptProblem::Nul),
    ] {
        let result = runtime
            .start_project_session_with(start("claude", &prompt))
            .await;
        assert!(
            matches!(&result, Err(CoreError::InvalidPrompt(problem)) if *problem == expected),
            "{result:?}"
        );
    }
    assert!(env.store().load().expect("load store").is_empty());
    assert!(runtime.bead_sessions("").is_empty());

    // The largest prompt, with placeholders, shell text and a final `;`.
    // With the system prompt, the tmux command stays below its size limit.
    let line = "Review {id} on {branch}: \"$(x)\", `y` and \u{fc}.\n";
    let mut text = line.repeat(PROMPT_LIMIT / line.len());
    while text.len() < PROMPT_LIMIT - 1 {
        text.push('x');
    }
    text.push(';');
    assert_eq!(text.len(), PROMPT_LIMIT);
    let view = runtime
        .start_project_session_with(start("claude", &text))
        .await
        .expect("start");
    let name = view.session.name.clone();
    assert_eq!(name, "bdm-root-project");
    assert!(view.session.is_project());
    let argv = env.wait_argv(&name).await;
    let uuid = view.session.agent_session_id.expect("uuid").to_string();
    let settings = env.paths.session_settings_file(&name).display().to_string();
    let plugin = env.paths.session_plugin_dir(&name).display().to_string();
    let system_prompt = locked_system_prompt();
    let expected = [
        "--session-id",
        &uuid,
        "--settings",
        &settings,
        "--append-system-prompt",
        &system_prompt,
        "--plugin-dir",
        &plugin,
        "--permission-mode",
        "default",
        &text,
    ];
    assert_eq!(argv, expected);

    let codex = runtime
        .start_project_session_with(start("codex", &text))
        .await
        .expect("start codex");
    assert_eq!(codex.session.name, "bdm-root-project-2");
    let argv = env.wait_argv(&codex.session.name).await;
    assert_eq!(argv[argv.len() - 2..], ["--", text.as_str()]);
    let instructions = arg_after(&argv, "-c").expect("the system prompt of Codex");
    let value = instructions
        .strip_prefix("developer_instructions=")
        .expect("developer_instructions");
    let parsed: toml::Table = toml::from_str(&format!("x = {value}")).expect("one TOML string");
    assert_eq!(parsed["x"].as_str(), Some(system_prompt.as_str()));

    // A resume gives no prompt, but the system prompt again.
    runtime.stop_agent(&name).await.expect("stop");
    std::fs::remove_file(env.argv_file(&name)).expect("remove argv");
    runtime
        .resume_agent(&name, (80, 24), None)
        .await
        .expect("resume");
    let argv = env.wait_argv(&name).await;
    assert_eq!(arg_after(&argv, "--resume"), Some(uuid.as_str()));
    assert_eq!(
        arg_after(&argv, "--append-system-prompt"),
        Some(system_prompt.as_str())
    );
    assert_eq!(argv.last().map(String::as_str), Some("default"));
}

/// The start options of a start that the agent session `caller` asks for.
fn from_caller(caller: Option<&str>, allow_more: bool) -> StartOptions {
    StartOptions {
        caller: caller.map(str::to_owned),
        ..options(Some(false), allow_more)
    }
}

/// The owner in the record of `name` in the session store.
fn stored_owner(env: &TestEnv, name: &str) -> Option<String> {
    let records = env.store().load().expect("load store");
    let record = records.iter().find(|r| r.name == name).expect("record");
    record.owner.clone()
}

#[tokio::test]
async fn a_project_session_as_the_caller_owns_the_new_session() {
    let env = TestEnv::new(AGENT);
    let config = config_with_all_agents(&env);
    let runtime = env.open_with(config.clone(), Duration::from_secs(1)).await;
    let owner = runtime
        .start_project_session((80, 24), false)
        .await
        .expect("start the owner")
        .session;
    assert_eq!(owner.owner, None);
    let owner = owner.name;
    assert_eq!(owner, "bdm-root-project");

    // The owner is a live project session. The helper project session
    // starts without allow_more.
    let helper = runtime
        .start_project_session_with(StartOptions {
            agent: Some("codex".to_owned()),
            project_prompt: Some("Review #7.".to_owned()),
            ..from_caller(Some(&owner), false)
        })
        .await
        .expect("start the helper")
        .session;
    assert_eq!(helper.name, "bdm-root-project-2");
    assert!(helper.is_project());
    assert_eq!(helper.owner.as_deref(), Some(owner.as_str()));
    // The prompt ends with the result note. A helper session cannot start
    // sessions, so its system prompt has only the note of the lock.
    let argv = env.wait_argv(&helper.name).await;
    assert_eq!(argv[argv.len() - 2], "--");
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.starts_with("Review #7.\n\nWhen the work is complete"),
        "{prompt}"
    );
    let instructions = arg_after(&argv, "-c").expect("the system prompt");
    let note = "developer_instructions=\"This session is locked";
    assert!(instructions.starts_with(note), "{instructions}");
    // A start of the operator still needs allow_more.
    let err = runtime
        .start_project_session_with(from_caller(None, false))
        .await
        .expect_err("a start without a caller and without allow_more");
    assert!(matches!(err, CoreError::SessionLive { .. }), "{err:?}");

    // A bead session that the project session starts gets the owner too.
    let bead = runtime
        .start_agent_with("t.1", &brief("One"), from_caller(Some(&owner), false))
        .await
        .expect("start on t.1")
        .view
        .session;
    assert_eq!(bead.owner.as_deref(), Some(owner.as_str()));

    // No caller, a name that is not a session of the workspace, and a bead
    // session without an owner give no owner.
    let plain = runtime
        .start_agent_with("t.2", &brief("Two"), from_caller(None, false))
        .await
        .expect("start on t.2")
        .view
        .session;
    assert_eq!(plain.owner, None);
    for caller in [None, Some("bdm-other"), Some(plain.name.as_str())] {
        let started = runtime
            .start_agent_with("t.3", &brief("Three"), from_caller(caller, true))
            .await
            .expect("start on t.3");
        assert_eq!(started.view.session.owner, None, "{caller:?}");
    }

    // The store has the owner of the two helper sessions, and no owner
    // field for the other sessions.
    assert_eq!(stored_owner(&env, &helper.name), Some(owner.clone()));
    assert_eq!(stored_owner(&env, &bead.name), Some(owner.clone()));
    assert_eq!(stored_owner(&env, &owner), None);
    let text = std::fs::read_to_string(env.store().path()).expect("store file");
    assert_eq!(text.matches("\"owner\"").count(), 2, "{text}");

    // A resume keeps the owner.
    runtime
        .stop_agent(&helper.name)
        .await
        .expect("stop the helper");
    let resumed = runtime
        .resume_agent(&helper.name, (80, 24), None)
        .await
        .expect("resume the helper");
    assert!(resumed.session.resumed_at.is_some());
    assert_eq!(resumed.session.owner.as_deref(), Some(owner.as_str()));
    assert_eq!(stored_owner(&env, &helper.name), Some(owner.clone()));

    // A stop and a removal of the owner do not change its helper sessions.
    runtime.stop_agent(&owner).await.expect("stop the owner");
    runtime
        .forget_session(&owner)
        .await
        .expect("remove the owner");
    for name in [&helper.name, &bead.name] {
        let view = runtime.find_session(name).expect("helper session");
        assert!(view.is_live(), "{name}");
        assert_eq!(view.session.owner.as_deref(), Some(owner.as_str()));
        assert_eq!(stored_owner(&env, name), Some(owner.clone()));
    }

    // A new runtime reads the owner from the record.
    drop(runtime);
    let runtime = env.open_with(config.clone(), Duration::from_secs(1)).await;
    let view = runtime.find_session(&helper.name).expect("helper session");
    assert_eq!(view.session.owner.as_deref(), Some(owner.as_str()));
    // Without a record, tmux gives no owner.
    drop(runtime);
    env.store().update(Vec::clear).expect("clear store");
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let sessions = runtime.sessions().borrow().clone();
    assert!(sessions.iter().any(|v| v.session.name == helper.name));
    assert!(sessions.iter().all(|v| v.session.owner.is_none()));
}

#[tokio::test]
async fn a_project_session_does_not_take_the_name_of_an_exited_helper_session() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let start = |caller: Option<String>| {
        let runtime = &runtime;
        async move {
            runtime
                .start_project_session_with(from_caller(caller.as_deref(), true))
                .await
                .expect("start a project session")
                .session
                .name
        }
    };
    let owner = start(None).await;
    let helper = start(Some(owner.clone())).await;
    assert_eq!(helper, "bdm-root-project-2");
    let result = env.paths.session_result_file(&helper);
    std::fs::write(&result, "The result.").expect("write the result");
    runtime.stop_agent(&helper).await.expect("stop the helper");

    // A start of the owner and a start of the operator get new names.
    assert_eq!(start(Some(owner.clone())).await, "bdm-root-project-3");
    assert_eq!(start(None).await, "bdm-root-project-4");
    let text = std::fs::read_to_string(&result).expect("read the result");
    assert_eq!(text, "The result.");
    assert_eq!(stored_owner(&env, &helper), Some(owner));

    // The removal of the helper session makes its name free.
    runtime
        .forget_session(&helper)
        .await
        .expect("remove the helper");
    assert!(!result.exists());
    assert_eq!(start(None).await, helper);
}

#[tokio::test]
async fn a_project_session_does_not_take_the_name_of_an_owner() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let start = |caller: Option<String>| {
        let runtime = &runtime;
        async move {
            runtime
                .start_project_session_with(from_caller(caller.as_deref(), true))
                .await
                .expect("start a project session")
                .session
                .name
        }
    };
    // An exited project session without a helper session gives its name.
    let owner = start(None).await;
    runtime.stop_agent(&owner).await.expect("stop");
    assert_eq!(start(None).await, owner);

    let helper = start(Some(owner.clone())).await;
    runtime.stop_agent(&owner).await.expect("stop the owner");
    assert_eq!(start(None).await, "bdm-root-project-3");

    // The name stays taken after the removal of the owner, also when the
    // helper session exited.
    runtime
        .forget_session(&owner)
        .await
        .expect("remove the owner");
    assert_eq!(start(None).await, "bdm-root-project-4");
    runtime.stop_agent(&helper).await.expect("stop the helper");
    assert_eq!(start(None).await, "bdm-root-project-5");
    assert_eq!(stored_owner(&env, &helper), Some(owner.clone()));

    // The removal of the last helper session makes the name free.
    runtime
        .forget_session(&helper)
        .await
        .expect("remove the helper");
    assert_eq!(start(None).await, owner);
}

#[tokio::test]
async fn a_helper_session_as_the_caller_starts_nothing() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let owner = runtime
        .start_project_session((80, 24), false)
        .await
        .expect("start the owner")
        .session
        .name;
    let helper = runtime
        .start_project_session_with(from_caller(Some(&owner), false))
        .await
        .expect("start the helper")
        .session
        .name;
    let records = env.store().load().expect("load store");

    let review = ReviewBrief {
        number: 7,
        url: "https://example.test/pull/7".to_owned(),
        head_oid: "a".repeat(40),
        ..ReviewBrief::default()
    };
    let starts = [
        runtime
            .start_agent_with("t.1", &brief("One"), from_caller(Some(&helper), true))
            .await
            .map(|started| started.view),
        runtime
            .start_project_session_with(from_caller(Some(&helper), true))
            .await,
        runtime
            .start_review("t.1", &review, from_caller(Some(&helper), true))
            .await
            .map(|started| started.view),
    ];
    for result in starts {
        assert!(
            matches!(&result, Err(CoreError::HelperCaller { caller, owner: of })
                if *caller == helper && *of == owner),
            "{result:?}"
        );
    }

    let resumed = runtime.resume_agent(&owner, (80, 24), Some(&helper)).await;
    assert!(
        matches!(&resumed, Err(CoreError::HelperCaller { .. })),
        "{resumed:?}"
    );

    // No tmux session, no record, no worktree and no launch files exist
    // after the refused starts.
    runtime.refresh().await.expect("refresh");
    let mut names: Vec<String> = env
        .tmux
        .list_panes()
        .await
        .expect("list panes")
        .into_iter()
        .map(|pane| pane.session_name)
        .collect();
    names.sort_unstable();
    assert_eq!(names, [owner.clone(), helper.clone()]);
    assert_eq!(env.store().load().expect("load store"), records);
    assert_eq!(runtime.sessions().borrow().len(), 2);
    assert!(!env.root.join(".bdm").exists());
    for name in ["bdm-t_1", "bdm-root-project-3", "bdm-pr7-project"] {
        assert!(!env.paths.session_dir(name).exists(), "{name}");
    }

    // The check is also a public function for the other commands.
    assert_eq!(runtime.check_caller(None).expect("no caller"), None);
    assert_eq!(
        runtime.check_caller(Some(&owner)).expect("the owner"),
        Some(owner.clone())
    );
    assert!(matches!(
        runtime.check_caller(Some(&helper)),
        Err(CoreError::HelperCaller { .. })
    ));
}

fn terminals(runtime: &Runtime) -> Vec<TerminalView> {
    runtime.terminals().borrow().to_vec()
}

async fn wait_terminals(runtime: &Runtime, check: impl Fn(&[TerminalView]) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        runtime.refresh().await.expect("refresh");
        let list = terminals(runtime);
        if check(&list) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timeout, last terminals: {list:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::test]
async fn a_terminal_is_a_shell_session_of_the_workspace_but_not_an_agent_session() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let root = env.root.canonicalize().expect("canonical root");
    let first = runtime
        .start_terminal(&env.root, (70, 20))
        .await
        .expect("start terminal");
    assert!(first.name.starts_with("bdmsh-project-"), "{first:?}");
    assert_eq!(first.dir, root);
    assert_eq!(first.bead_id, None);
    // A second terminal in the same directory gets the next name.
    let second = runtime
        .start_terminal(&env.root, (70, 20))
        .await
        .expect("second terminal");
    assert_eq!(second.name, format!("{}-2", first.name));
    let names: Vec<String> = terminals(&runtime).into_iter().map(|t| t.name).collect();
    assert_eq!(names, [first.name.clone(), second.name.clone()]);

    let panes = env.tmux.list_panes().await.expect("list panes");
    let pane = panes
        .iter()
        .find(|p| p.session_name == first.name)
        .expect("terminal pane");
    assert_eq!(pane.project, None);
    assert!(runtime.find_session(&first.name).is_none());
    assert!(runtime.bead_sessions("").is_empty());

    // The pane operations of the Agent view work on a terminal.
    runtime
        .send_literal(&first.name, "echo term-$((40+2))")
        .await
        .expect("type");
    runtime
        .send_keys(&first.name, &["Enter"])
        .await
        .expect("enter");
    wait_pane(&runtime, &first.name, "term-42").await;
    runtime.resize(&first.name, 60, 15).await.expect("resize");
    let size = env
        .tmux
        .display(&first.name, "#{window_width}x#{window_height}")
        .await
        .expect("size");
    assert_eq!(size, "60x15");
    runtime
        .send_literal(&first.name, "sleep 30")
        .await
        .expect("type");
    runtime
        .send_keys(&first.name, &["Enter"])
        .await
        .expect("enter");
    let name = first.name.clone();
    wait_terminals(&runtime, |list| {
        list.iter()
            .any(|t| t.name == name && t.command.as_deref() == Some("sleep"))
    })
    .await;

    // A second runtime of the same workspace sees the terminals. The
    // terminals of another workspace stay out.
    let other = env
        .tmux
        .new_shell_session(&beadmux_tmux::NewShell {
            name: "bdmsh-other".to_owned(),
            cwd: env.root.clone(),
            width: 40,
            height: 10,
            user_options: vec![(
                beadmux_tmux::OPTION_TERMINAL.to_owned(),
                "0000000000000000".to_owned(),
            )],
        })
        .await;
    other.expect("terminal of another workspace");
    let again = env.open().await;
    let names: Vec<String> = terminals(&again).into_iter().map(|t| t.name).collect();
    assert_eq!(names, [first.name.clone(), second.name.clone()]);

    runtime.stop_terminal(&first.name).await.expect("stop");
    assert!(!env.tmux.has_session(&first.name).await.expect("has"));
    assert_eq!(terminals(&runtime).len(), 1);
    let err = runtime
        .stop_terminal("bdmsh-other")
        .await
        .expect_err("a terminal of another workspace");
    assert!(matches!(err, CoreError::UnknownSession(_)), "{err:?}");
    assert!(env.tmux.has_session("bdmsh-other").await.expect("has"));

    // An exit of the shell ends the terminal.
    runtime
        .send_literal(&second.name, "exit")
        .await
        .expect("type");
    runtime
        .send_keys(&second.name, &["Enter"])
        .await
        .expect("enter");
    wait_terminals(&runtime, <[TerminalView]>::is_empty).await;

    let missing = env.root.join("missing");
    let err = runtime
        .start_terminal(&missing, (70, 20))
        .await
        .expect_err("no directory");
    assert!(matches!(err, CoreError::TerminalDirMissing(_)), "{err:?}");
}

#[tokio::test]
async fn a_window_runs_the_terminal_command_in_its_directory() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let command = WindowMode::Command(vec!["true".to_owned()]);
    runtime
        .open_window(&env.root, &command)
        .await
        .expect("terminal command");
    let err = runtime
        .open_window(&env.root.join("missing"), &command)
        .await
        .expect_err("no directory");
    assert!(matches!(err, CoreError::TerminalDirMissing(_)), "{err:?}");
}

#[tokio::test]
async fn a_session_of_another_workspace_keeps_its_name() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    env.raw_session("bdm-t_1", "t.1", "/other/.beads", &[])
        .await;
    let view = runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    assert_eq!(view.session.name, "bdm-t_1-2");
}

#[tokio::test]
async fn start_with_a_worktree_runs_the_agent_in_a_new_branch() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let runtime = env.open().await;
    let view = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view;
    let tree = env.root.join(".bdm/worktrees/bdm-t_1");
    assert_eq!(view.session.workdir, tree);
    let worktree = view.session.worktree.clone().expect("worktree");
    assert_eq!(worktree.path, tree);
    assert_eq!(worktree.branch, "bead/t.1");
    assert!(tree.join("README.md").is_file());
    assert_eq!(
        std::fs::read_to_string(env.root.join(".bdm/worktrees/.gitignore")).expect("gitignore"),
        "*\n"
    );
    assert_eq!(git(&env.root, &["status", "--porcelain"]), "");
    assert_eq!(
        git(&tree, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "bead/t.1"
    );

    env.wait_argv("bdm-t_1").await;
    let data = env.paths.data_dir().join("argv");
    let cwd = std::fs::read_to_string(data.join("bdm-t_1.cwd")).expect("cwd file");
    assert_eq!(Path::new(cwd.trim()), tree);
    let vars = std::fs::read_to_string(data.join("bdm-t_1.env")).expect("env file");
    assert!(
        vars.contains(&format!("BEADS_DIR={}\n", env.workspace.display())),
        "{vars}"
    );
    let format = format!("#{{{OPTION_WORKTREE}}}|#{{{OPTION_BRANCH}}}|#{{{OPTION_WORKDIR}}}");
    let options_text = env.tmux.display("bdm-t_1", &format).await.expect("display");
    assert_eq!(
        options_text,
        format!("{}|bead/t.1|{}", tree.display(), tree.display())
    );
    let stored = env.store().load().expect("load");
    assert_eq!(stored[0].worktree.as_ref(), Some(&worktree));
    let start = git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned();
    assert_eq!(stored[0].start_commit.as_ref(), Some(&start));

    // A second session gets its own worktree and branch.
    let second = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), true))
        .await
        .expect("second start")
        .view;
    assert_eq!(second.session.name, "bdm-t_1-2");
    let second_tree = second.session.worktree.clone().expect("worktree");
    assert_eq!(second_tree.path, env.root.join(".bdm/worktrees/bdm-t_1-2"));
    assert_eq!(second_tree.branch, "bead/t.1-2");

    // Stop keeps the worktree. A new start on the name uses it again.
    std::fs::write(tree.join("work.txt"), "work").expect("write");
    git(&tree, &["add", "work.txt"]);
    let identity = ["-c", "user.email=test@example.com", "-c", "user.name=test"];
    let commit = [&identity[..], &["commit", "-q", "-m", "work"]].concat();
    git(&tree, &commit);
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    runtime.stop_agent("bdm-t_1-2").await.expect("stop");
    assert!(tree.is_dir());
    let again = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start again")
        .view;
    assert_eq!(again.session.name, "bdm-t_1");
    assert_eq!(again.session.worktree.as_ref(), Some(&worktree));
    assert_eq!(again.session.start_commit, Some(start));

    // A resume needs the old directory.
    let moved = env.root.join("moved-tree");
    std::fs::rename(&second_tree.path, &moved).expect("move the worktree");
    let err = runtime
        .resume_agent("bdm-t_1-2", (80, 24), None)
        .await
        .expect_err("resume without the directory");
    assert!(
        matches!(&err, CoreError::WorkdirMissing { name, .. } if name == "bdm-t_1-2"),
        "{err:?}"
    );
    std::fs::rename(&moved, &second_tree.path).expect("move back");
    runtime
        .resume_agent("bdm-t_1-2", (80, 24), None)
        .await
        .expect("resume in the worktree");
    let branches = git(&env.root, &["branch", "--list", "bead/*"]);
    assert!(branches.contains("bead/t.1-2"), "{branches}");

    // A session without a record gets its worktree from the tmux options.
    env.store()
        .update(|records| records.clear())
        .expect("clear");
    runtime.refresh().await.expect("refresh");
    let adopted = runtime.find_session("bdm-t_1").expect("adopted session");
    assert_eq!(adopted.session.worktree.as_ref(), Some(&worktree));
    assert_eq!(adopted.session.workdir, tree);
}

#[tokio::test]
async fn a_start_with_a_promotion_uses_and_records_the_base_branch() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let identity = ["-c", "user.email=test@example.com", "-c", "user.name=test"];
    let main = git(&env.root, &["branch", "--show-current"]);
    git(&env.root, &["checkout", "-q", "-b", "feature/a"]);
    std::fs::write(env.root.join("a.txt"), "a\n").expect("write");
    git(&env.root, &["add", "a.txt"]);
    let commit = [&identity[..], &["commit", "-q", "-m", "a"]].concat();
    git(&env.root, &commit);
    git(&env.root, &["checkout", "-q", main.trim()]);
    let runtime = env.open().await;
    let promotion = |base: &str| SessionPromotion {
        base: base.to_owned(),
        to: "review".to_owned(),
        route: vec![RouteStep {
            branch: base.to_owned(),
            via: Via::Merge,
        }],
    };
    let start = |base: &str, confirmed: bool| StartOptions {
        promotion: Some(promotion(base)),
        stage_confirmed: confirmed,
        paths: Some(SessionPaths::new(vec!["src".to_owned()])),
        ..options(Some(true), false)
    };

    // A base branch that does not exist stops the start, and bdm does not
    // make it.
    let err = runtime
        .start_agent_with("t.1", &brief("One"), start("develop", true))
        .await
        .expect_err("no base branch");
    assert!(matches!(err, CoreError::MissingBaseBranch(_)), "{err:?}");
    assert_eq!(git(&env.root, &["branch", "--list", "develop"]), "");
    // The branch of the session is not in the directory of the base.
    let chosen = StartOptions {
        branch: Some("feature/b".to_owned()),
        ..start("feature/a", true)
    };
    let err = runtime
        .start_agent_with("t.1", &brief("One"), chosen)
        .await
        .expect_err("the directory of the base");
    assert!(matches!(err, CoreError::Promotion(_)), "{err:?}");
    assert!(runtime.sessions().borrow().is_empty());

    let started = runtime
        .start_agent_with("t.1", &brief("One"), start("feature/a", true))
        .await
        .expect("start");
    assert_eq!(started.warnings, []);
    let session = started.view.session;
    assert_eq!(session.promotion, Some(promotion("feature/a")));
    let tree = session.worktree.expect("worktree");
    assert!(tree.path.join("a.txt").is_file(), "the files of the base");
    let argv = env.wait_argv("bdm-t_1").await;
    let note = "the base branch of `bead/t.1` is `feature/a`";
    assert!(argv.iter().any(|arg| arg.contains(note)), "{argv:?}");
    let note = "top directory of the repository: `src`.";
    assert!(argv.iter().any(|arg| arg.contains(note)), "{argv:?}");

    // Only the operator accepts a change outside the expected paths, and the
    // record keeps the path.
    let path_state = async || {
        runtime.refresh_worktrees().await;
        let view = runtime.resolve_session("bdm-t_1").expect("session");
        view.path_state()
    };
    assert_eq!(path_state().await, PathState::Inside);
    std::fs::write(tree.path.join("b.txt"), "b\n").expect("write");
    let outside = vec!["b.txt".to_owned()];
    assert_eq!(path_state().await, PathState::Outside(outside.clone()));
    let err = runtime
        .accept_paths("bdm-t_1", &outside, Some("bdm-t_1"))
        .await
        .expect_err("an agent session");
    assert!(matches!(err, CoreError::AcceptCaller(_)), "{err:?}");
    assert_eq!(path_state().await, PathState::Outside(outside.clone()));
    let accepted = runtime.accept_paths("bdm-t_1", &outside, None).await;
    accepted.expect("accept");
    assert_eq!(path_state().await, PathState::Inside);
    std::fs::remove_file(tree.path.join("b.txt")).expect("remove");

    // A start without a confirmation keeps only the base.
    let started = runtime
        .start_agent_with("t.2", &brief("Two"), start("feature/a", false))
        .await
        .expect("start");
    let expected = StartWarning::StageNotConfirmed("review".to_owned());
    assert_eq!(started.warnings, [expected]);
    let held = Some(promotion("feature/a").without_stage());
    assert_eq!(started.view.session.promotion, held);

    // Each worktree compares with the base in its record.
    let started = runtime
        .start_agent_with("t.3", &brief("Three"), options(Some(true), false))
        .await
        .expect("start");
    assert_eq!(started.view.session.promotion, None);
    runtime.refresh_worktrees().await;
    for (name, base) in [("bdm-t_1", "feature/a"), ("bdm-t_3", main.trim())] {
        match worktree_state_of(&runtime, name) {
            Some(WorktreeState::Known(counts)) => {
                assert_eq!((counts.base.as_str(), counts.unmerged_commits), (base, 0));
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    let commit = [&identity[..], &["commit", "-q", "--allow-empty", "-m", "b"]].concat();
    git(&tree.path, &commit);
    let review = runtime.branch_review("bead/t.1", None).await;
    assert_eq!(review.expect("review").base, "feature/a");
    let review = runtime.branch_review("bead/t.1", Some(main.trim())).await;
    assert_eq!(review.expect("review").base, main.trim());

    // A session in the project root has no promotion.
    let root = StartOptions {
        worktree: Some(false),
        ..start("develop", true)
    };
    let started = runtime
        .start_agent_with("t.4", &brief("Four"), root)
        .await
        .expect("start");
    assert_eq!(started.view.session.promotion, None);
}

#[tokio::test]
async fn a_start_on_a_chosen_branch_names_the_worktree_and_can_delete_the_branch() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let runtime = env.open().await;
    let chosen = StartOptions {
        branch: Some("bug/abc-123".to_owned()),
        no_prompt: true,
        ..options(None, false)
    };
    let view = runtime
        .start_agent_with("t.1", &brief("One"), chosen.clone())
        .await
        .expect("start")
        .view;
    assert_eq!(view.session.name, "bdm-bug-abc-123");
    let worktree = view
        .session
        .worktree
        .clone()
        .expect("a branch needs a worktree");
    assert_eq!(
        worktree.path,
        env.root.join(".bdm/worktrees/bdm-bug-abc-123")
    );
    assert_eq!(worktree.branch, "bug/abc-123");
    assert!(worktree.chosen);
    let argv = env.wait_argv("bdm-bug-abc-123").await;
    assert!(
        !argv.iter().any(|arg| arg.starts_with("You work on bead")),
        "{argv:?}"
    );
    assert!(
        argv.iter()
            .any(|arg| arg.starts_with("You run as an agent")),
        "the system prompt stays: {argv:?}"
    );

    // git checks out a branch in one worktree only.
    let more = StartOptions {
        allow_more: true,
        ..chosen
    };
    let err = runtime
        .start_agent_with("t.1", &brief("One"), more.clone())
        .await
        .expect_err("second start on the same branch");
    assert!(
        matches!(&err, CoreError::BranchCheckedOut { branch, .. } if branch == "bug/abc-123"),
        "{err:?}"
    );

    // The prompt names the chosen branch.
    let other = StartOptions {
        branch: Some("bug/abc-124".to_owned()),
        no_prompt: false,
        ..more
    };
    runtime
        .start_agent_with("t.1", &brief("One"), other)
        .await
        .expect("start on another branch");
    let argv = env.wait_argv("bdm-bug-abc-124").await;
    assert!(
        argv.iter()
            .any(|arg| arg.contains("the session branch `bug/abc-124`")),
        "{argv:?}"
    );

    // `bdm` deletes the branch that the operator chose.
    runtime.stop_agent("bdm-bug-abc-123").await.expect("stop");
    let removed = runtime
        .remove_worktree("bdm-bug-abc-123", true)
        .await
        .expect("remove");
    assert_eq!(removed.branch, BranchOutcome::Deleted);
    assert_eq!(git(&env.root, &["branch", "--list", "bug/abc-123"]), "");
}

#[tokio::test]
async fn a_new_session_goes_on_in_the_worktree_of_an_earlier_session() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let runtime = env.open().await;
    let first = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view
        .session;
    env.wait_argv("bdm-t_1").await;
    let tree = first.worktree.clone().expect("worktree");
    let start = first.start_commit.clone().expect("start commit");
    let earlier = EarlierWork {
        session: first.name.clone(),
        worktree: tree.clone(),
        head: start.clone(),
        start_commit: start,
    };
    let go_on = async |earlier: &EarlierWork| {
        runtime
            .continue_agent_with("t.1", &brief("One"), earlier, options(None, false))
            .await
    };
    // A live session on the bead stops the start.
    go_on(&earlier).await.expect_err("a live session");
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    std::fs::write(tree.path.join("notes.txt"), "notes\n").expect("write");

    let moved = EarlierWork {
        head: "0".repeat(40),
        ..earlier.clone()
    };
    let err = go_on(&moved).await.expect_err("another head");
    assert!(matches!(err, CoreError::WorktreeConflict { .. }), "{err:?}");

    let next = go_on(&earlier).await.expect("start").view.session;
    assert_eq!(next.name, first.name);
    assert!(next.created_at > first.created_at);
    assert_eq!(next.worktree, first.worktree);
    assert_eq!(next.start_commit, first.start_commit);
    let notes = std::fs::read_to_string(tree.path.join("notes.txt")).expect("read");
    assert_eq!(notes, "notes\n");
}

#[tokio::test]
async fn a_start_without_earlier_work_records_the_present_head() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let runtime = env.open().await;
    let start = async |no_earlier_work: bool| {
        let options = StartOptions {
            no_earlier_work,
            ..options(Some(true), false)
        };
        let started = runtime
            .start_agent_with("t.1", &brief("One"), options)
            .await;
        let session = started.expect("start").view.session;
        runtime.stop_agent(&session.name).await.expect("stop");
        session
    };
    let first = start(true).await;
    let tree = first.worktree.expect("worktree");
    let user = ["-c", "user.email=test@example.com", "-c", "user.name=test"];
    let commit = ["commit", "-q", "--allow-empty", "-m", "base"];
    git(&tree.path, &[&user[..], &commit[..]].concat());
    let head = git(&tree.path, &["rev-parse", "HEAD"]);
    // The commits after the first start are work of the bead.
    assert_eq!(start(false).await.start_commit, first.start_commit);
    let last = start(true).await;
    assert_eq!(last.worktree, Some(tree));
    assert_eq!(last.start_commit.as_deref(), Some(head.trim()));
}

#[tokio::test]
async fn remove_worktree_removes_a_clean_worktree_and_the_record_of_an_exited_session() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let runtime = env.open().await;
    let tree = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view
        .session
        .worktree
        .expect("worktree");
    env.wait_argv("bdm-t_1").await;

    // A live session keeps its worktree.
    let err = runtime
        .remove_worktree("bdm-t_1", false)
        .await
        .expect_err("remove of a live session");
    assert!(matches!(err, CoreError::SessionLive { .. }), "{err:?}");
    assert!(tree.path.is_dir());

    // git refuses untracked files and changes. Its message comes back, and
    // the worktree and the record stay.
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    std::fs::write(tree.path.join("notes.txt"), "notes\n").expect("write");
    let err = runtime
        .remove_worktree("bdm-t_1", true)
        .await
        .expect_err("remove of a dirty worktree");
    assert!(
        matches!(&err, CoreError::Git { message, .. } if message.contains("untracked")),
        "{err:?}"
    );
    assert!(tree.path.join("notes.txt").is_file());
    assert!(runtime.find_session("bdm-t_1").is_some());
    assert_eq!(env.store().load().expect("load").len(), 1);

    // A commit that is not merged: the worktree and the record go, and
    // `git branch -d` keeps the branch.
    std::fs::remove_file(tree.path.join("notes.txt")).expect("remove");
    std::fs::write(tree.path.join("README.md"), "work\n").expect("write");
    git(
        &tree.path,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-q",
            "-a",
            "-m",
            "work",
        ],
    );
    // A terminal in the worktree belongs to the bead, and the removal
    // stops it. A terminal in the project root stays.
    let inside = runtime
        .start_terminal(&tree.path, (70, 20))
        .await
        .expect("terminal in the worktree");
    assert_eq!(inside.bead_id.as_deref(), Some("t.1"));
    let outside = runtime
        .start_terminal(&env.root, (70, 20))
        .await
        .expect("terminal in the project root");
    let removed = runtime
        .remove_worktree("bdm-t_1", true)
        .await
        .expect("remove");
    assert_eq!(removed.worktree, tree);
    assert_eq!(removed.terminals, 1);
    assert!(!env.tmux.has_session(&inside.name).await.expect("has"));
    let names: Vec<String> = terminals(&runtime).into_iter().map(|t| t.name).collect();
    assert_eq!(names, [outside.name]);
    assert!(
        matches!(&removed.branch, BranchOutcome::NotDeleted(message) if message.contains("not fully merged")),
        "{:?}",
        removed.branch
    );
    assert!(!tree.path.exists());
    assert!(runtime.find_session("bdm-t_1").is_none());
    assert!(env.store().load().expect("load").is_empty());
    assert!(!env.paths.session_dir("bdm-t_1").exists());
    assert!(git(&env.root, &["branch", "--list", "bead/t.1"]).contains("bead/t.1"));
    assert_eq!(
        git(&env.root, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );

    // A merged branch goes. A name that another operation holds is busy.
    let merged = runtime
        .start_agent_with("t.2", &brief("Two"), options(Some(true), false))
        .await
        .expect("start")
        .view
        .session
        .worktree
        .expect("worktree");
    runtime.stop_agent("bdm-t_2").await.expect("stop");
    let lock_path = env.paths.starts_dir(&env.workspace).join("bdm-t_2.lock");
    let lock = std::fs::File::create(&lock_path).expect("name lock file");
    lock.lock().expect("name lock");
    let err = runtime
        .remove_worktree("bdm-t_2", true)
        .await
        .expect_err("remove of a busy session");
    assert!(matches!(err, CoreError::SessionBusy(_)), "{err:?}");
    assert!(merged.path.is_dir());
    // A child of another test can have a copy of the file, so a close alone
    // can release the lock too late.
    lock.unlock().expect("unlock");
    drop(lock);
    let removed = runtime
        .remove_worktree("bdm-t_2", true)
        .await
        .expect("remove");
    assert_eq!(removed.branch, BranchOutcome::Deleted);
    assert_eq!(git(&env.root, &["branch", "--list", "bead/t.2"]), "");
    assert!(!lock_path.exists());

    // A session in the project root has no worktree to remove.
    runtime
        .start_agent_with("t.3", &brief("Three"), options(Some(false), false))
        .await
        .expect("start");
    runtime.stop_agent("bdm-t_3").await.expect("stop");
    let err = runtime
        .remove_worktree("bdm-t_3", false)
        .await
        .expect_err("remove without a worktree");
    assert!(matches!(err, CoreError::NoWorktree(_)), "{err:?}");
    assert!(runtime.find_session("bdm-t_3").is_some());
    let err = runtime
        .remove_worktree("bdm-t_9", false)
        .await
        .expect_err("remove of an unknown session");
    assert!(matches!(err, CoreError::UnknownSession(_)), "{err:?}");
}

fn worktree_state_of(runtime: &Runtime, name: &str) -> Option<WorktreeState> {
    runtime
        .sessions()
        .borrow()
        .iter()
        .find(|view| view.session.name == name)
        .and_then(|view| view.worktree_state.clone())
}

/// A known worktree state with the base branch `base` and the branch head
/// commit `head`.
fn known(
    base: &str,
    head: &str,
    changed: u32,
    untracked: u32,
    unmerged: u32,
) -> Option<WorktreeState> {
    Some(WorktreeState::Known(WorktreeCounts {
        changed_files: changed,
        untracked_files: untracked,
        unmerged_commits: unmerged,
        base: base.to_owned(),
        head: Some(head.to_owned()),
        outside: None,
    }))
}

/// The commit of `HEAD` in `dir`.
fn head_of(dir: &Path) -> String {
    git(dir, &["rev-parse", "HEAD"]).trim().to_owned()
}

#[tokio::test]
async fn worktree_sessions_show_their_git_state_also_after_the_exit() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let base = git(&env.root, &["branch", "--show-current"])
        .trim()
        .to_owned();
    let runtime = env.open().await;
    let tree = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view
        .session
        .worktree
        .expect("worktree");
    let start = head_of(&tree.path);
    let root = runtime
        .start_agent_with("t.2", &brief("Two"), options(Some(false), false))
        .await
        .expect("start in the project root")
        .view;
    // No check ran yet.
    assert_eq!(worktree_state_of(&runtime, "bdm-t_1"), None);
    let root_state = |runtime: &Runtime| runtime.root_state().borrow().clone();
    assert_eq!(root_state(&runtime), None);

    runtime.refresh_worktrees().await;
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        known(&base, &start, 0, 0, 0)
    );
    assert_eq!(worktree_state_of(&runtime, &root.session.name), None);
    let clean_root = RootState {
        branch: Some(base.clone()),
        uncommitted: 0,
    };
    assert_eq!(root_state(&runtime), Some(clean_root.clone()));

    // An exited session keeps its worktree and shows its state.
    std::fs::write(tree.path.join("README.md"), "changed\n").expect("write");
    std::fs::write(tree.path.join("new.txt"), "new\n").expect("write");
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    runtime.refresh_worktrees().await;
    let view = runtime.find_session("bdm-t_1").expect("session");
    assert!(!view.is_live());
    assert_eq!(view.worktree_state, known(&base, &start, 1, 1, 0));
    assert!(view.worktree_state.expect("state").has_work());
    // The changes of a worktree are not changes of the project root.
    assert_eq!(root_state(&runtime), Some(clean_root.clone()));
    std::fs::write(env.root.join("notes.txt"), "notes\n").expect("write");
    runtime.refresh_worktrees().await;
    assert_eq!(
        root_state(&runtime),
        Some(RootState {
            uncommitted: 1,
            ..clean_root
        })
    );
    // A monitor tick keeps the state.
    runtime.refresh().await.expect("refresh");
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        known(&base, &start, 1, 1, 0)
    );

    // A missing worktree directory gives an unknown state.
    std::fs::rename(&tree.path, env.root.join("moved")).expect("move the worktree");
    runtime.refresh_worktrees().await;
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        Some(WorktreeState::Unknown)
    );

    // The setting agent.base_branch replaces the branch of the main worktree.
    let mut config = env.config();
    config.agent.base_branch = Some(tree.branch.clone());
    std::fs::rename(env.root.join("moved"), &tree.path).expect("move back");
    git(&tree.path, &["add", "-A"]);
    git(
        &tree.path,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-q",
            "-m",
            "work",
        ],
    );
    let work = head_of(&tree.path);
    assert_ne!(work, start);
    runtime.refresh_worktrees().await;
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        known(&base, &work, 0, 0, 1)
    );
    let other = env.open_with(config, Duration::from_secs(1)).await;
    other.refresh_worktrees().await;
    assert_eq!(
        worktree_state_of(&other, "bdm-t_1"),
        known(&tree.branch, &work, 0, 0, 0)
    );
}

#[tokio::test]
async fn a_project_session_shows_the_changes_of_the_project_root_since_its_start() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    std::fs::write(env.root.join("old.txt"), "old\n").expect("write");
    let changes = |runtime: &Runtime, name: &str| {
        let view = runtime.find_session(name).expect("session");
        view.root_changes.map(|changes| changes.to_string())
    };
    let runtime = env.open().await;
    let project = |allow_more: bool| runtime.start_project_session((80, 24), allow_more);
    let first = project(false).await.expect("start").session.name;
    // A bead session in the project root has no start state.
    let bead = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(false), false))
        .await
        .expect("start in the project root")
        .view
        .session;
    assert_eq!(bead.root_start, None);
    runtime.refresh_worktrees().await;
    assert_eq!(changes(&runtime, &first), None);

    std::fs::write(env.root.join("new.txt"), "new\n").expect("write");
    let second = project(true).await.expect("start").session.name;
    runtime.refresh_worktrees().await;
    let one = Some("1 file changed".to_owned());
    assert_eq!(changes(&runtime, &first), one);
    assert_eq!(changes(&runtime, &second), None);
    assert_eq!(changes(&runtime, &bead.name), None);
    // A monitor tick keeps the changes, and a new process finds them again.
    runtime.refresh().await.expect("refresh");
    assert_eq!(changes(&runtime, &first), one);
    let other = env.open().await;
    other.refresh_worktrees().await;
    assert_eq!(changes(&other, &first), one);

    // An exited session has no changes, and a resume is a new start.
    runtime.stop_agent(&first).await.expect("stop");
    assert_eq!(changes(&runtime, &first), None);
    let resumed = runtime.resume_agent(&first, (80, 24), None).await;
    assert!(resumed.expect("resume").session.root_start.is_some());
    runtime.refresh_worktrees().await;
    assert_eq!(changes(&runtime, &first), None);
    std::fs::remove_file(env.root.join("new.txt")).expect("remove");
    runtime.refresh_worktrees().await;
    assert_eq!(changes(&runtime, &first), one);
    assert_eq!(changes(&runtime, &second), one);
}

#[tokio::test]
async fn the_monitor_checks_a_worktree_when_its_agent_becomes_idle() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let base = git(&env.root, &["branch", "--show-current"])
        .trim()
        .to_owned();
    let runtime = env.open().await;
    let tree = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view
        .session
        .worktree
        .expect("worktree");
    let start = head_of(&tree.path);
    let monitor = runtime.spawn_monitor();
    let deadline = Instant::now() + WAIT;
    while worktree_state_of(&runtime, "bdm-t_1").is_none() {
        assert!(Instant::now() < deadline, "no first worktree check");
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        known(&base, &start, 0, 0, 0)
    );
    assert_ne!(status_of(&runtime, "bdm-t_1"), Some(AgentStatus::Idle));

    // Without a signal, the next check comes after the 5 second interval.
    std::fs::write(tree.path.join("new.txt"), "new\n").expect("write");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        known(&base, &start, 0, 0, 0)
    );

    let written = Instant::now();
    env.write_hook("bdm-t_1", HookStatus::Idle, Utc::now());
    while worktree_state_of(&runtime, "bdm-t_1") != known(&base, &start, 0, 1, 0) {
        assert!(
            written.elapsed() < Duration::from_secs(3),
            "no check after Idle: {:?}",
            worktree_state_of(&runtime, "bdm-t_1")
        );
        tokio::time::sleep(POLL).await;
    }
    monitor.abort();
    assert_eq!(status_of(&runtime, "bdm-t_1"), Some(AgentStatus::Idle));
}

#[tokio::test]
async fn a_worktree_needs_a_git_repository() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let err = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect_err("start without git");
    assert!(matches!(err, CoreError::NotGitRepository { .. }), "{err:?}");
    assert!(runtime.sessions().borrow().is_empty());
    assert!(!env.root.join(".bdm").exists());
    // The failed start released its name.
    let started = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(false), false))
        .await
        .expect("start without a worktree");
    assert_eq!(started.warnings, []);
    assert_eq!(started.view.session.name, "bdm-t_1");
    assert_eq!(started.view.session.workdir, env.root);
}

#[tokio::test]
async fn the_default_setting_outside_git_starts_in_the_project_root_with_a_warning() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let started = runtime
        .start_agent_with("t.1", &brief("One"), options(None, false))
        .await
        .expect("start without git");
    assert_eq!(started.warnings, [StartWarning::NotGitRepository]);
    assert!(
        started.warnings[0]
            .to_string()
            .contains("agent.worktree = false"),
    );
    assert_eq!(started.view.session.name, "bdm-t_1");
    assert_eq!(started.view.session.workdir, env.root);
    assert_eq!(started.view.session.worktree, None);
    assert!(!env.root.join(".bdm").exists());
    env.wait_argv("bdm-t_1").await;
    let cwd =
        std::fs::read_to_string(env.paths.data_dir().join("argv/bdm-t_1.cwd")).expect("cwd file");
    assert_eq!(Path::new(cwd.trim()), env.root);
    // A resume stays in the directory of the record.
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    let resumed = runtime
        .resume_agent("bdm-t_1", (80, 24), None)
        .await
        .expect("resume");
    assert_eq!(resumed.session.workdir, env.root);
    assert_eq!(resumed.session.worktree, None);
}

#[tokio::test]
async fn a_new_worktree_gets_the_copy_list_and_a_reused_one_does_not() {
    let env = TestEnv::new(AGENT);
    std::fs::write(env.root.join(".gitignore"), ".env\n.beads\n.gitignore\n").expect("ignore");
    env.git_init();
    std::fs::write(env.root.join(".env"), "main\n").expect("write");
    std::os::unix::fs::symlink(".env", env.root.join("link")).expect("link");
    let mut config = env.config();
    let entries = [".env", "missing", "link", ".gitignore"];
    config.agent.worktree_copy = entries.iter().map(PathBuf::from).collect();
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let started = runtime
        .start_agent_with("t.1", &brief("One"), options(None, false))
        .await
        .expect("start");
    // The link gives a warning, and the agent starts.
    let texts: Vec<String> = started.warnings.iter().map(ToString::to_string).collect();
    assert_eq!(
        texts,
        ["agent.worktree_copy: \"link\" is not copied: it is a symbolic link"]
    );
    env.wait_argv("bdm-t_1").await;
    let tree = started.view.session.worktree.expect("worktree").path;
    assert_eq!(std::fs::read(tree.join(".env")).expect("copy"), b"main\n");
    assert!(!tree.join("missing").exists());

    // A resume and a start in the worktree that exists copy nothing.
    std::fs::remove_file(tree.join(".env")).expect("remove");
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    let resumed = runtime.resume_agent("bdm-t_1", (80, 24), None).await;
    resumed.expect("resume");
    assert!(!tree.join(".env").exists());
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    let started = runtime
        .start_agent_with("t.1", &brief("One"), options(None, false))
        .await
        .expect("start again");
    assert_eq!(started.view.session.worktree.expect("worktree").path, tree);
    assert_eq!(started.warnings, []);
    assert!(!tree.join(".env").exists());

    // The worktree of a review gets no copy.
    let review = beadmux_core::BranchReview {
        branch: "bead/t.1".to_owned(),
        base: "main".to_owned(),
        head_oid: git(&tree, &["rev-parse", "HEAD"]).trim().to_owned(),
    };
    let started = runtime
        .start_branch_review("t.1", &review, options(None, true))
        .await
        .expect("review");
    assert_eq!(started.warnings, []);
    let tree = started.view.session.worktree.expect("worktree").path;
    assert!(tree.join("README.md").is_file());
    assert!(!tree.join(".env").exists());
}

#[tokio::test]
async fn the_default_setting_gives_each_bead_session_a_worktree() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    assert!(Config::default().agent.worktree);
    let runtime = env.open().await;
    let started = runtime
        .start_agent_with("t.1", &brief("One"), options(None, false))
        .await
        .expect("start with the default setting");
    assert_eq!(started.warnings, []);
    let tree = env.root.join(".bdm/worktrees/bdm-t_1");
    assert_eq!(started.view.session.workdir, tree);
    let worktree = started.view.session.worktree.expect("worktree");
    assert_eq!(
        (worktree.path, worktree.branch.as_str()),
        (tree, "bead/t.1")
    );
    let view = runtime
        .start_agent("t.2", "Two", (80, 24))
        .await
        .expect("start_agent with the default setting");
    assert_eq!(
        view.session.worktree.map(|tree| tree.branch).as_deref(),
        Some("bead/t.2")
    );
    // `--no-worktree` and `w` give the project root.
    let started = runtime
        .start_agent_with("t.3", &brief("Three"), options(Some(false), false))
        .await
        .expect("start in the project root");
    assert_eq!(started.view.session.workdir, env.root);
    assert_eq!(started.view.session.worktree, None);

    // `agent.worktree = false` gives the project root, `--worktree` a worktree.
    let mut config = env.config();
    config.agent.worktree = false;
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let started = runtime
        .start_agent_with("t.4", &brief("Four"), options(None, false))
        .await
        .expect("start with agent.worktree = false");
    assert_eq!(started.view.session.workdir, env.root);
    assert_eq!(started.view.session.worktree, None);
    let started = runtime
        .start_agent_with("t.5", &brief("Five"), options(Some(true), false))
        .await
        .expect("start with --worktree");
    assert_eq!(
        started
            .view
            .session
            .worktree
            .map(|tree| tree.branch)
            .as_deref(),
        Some("bead/t.5")
    );
}

#[tokio::test]
async fn the_tmux_server_reads_the_config_file_of_bdm() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open_like_bdm().await;
    runtime
        .start_agent("t.1", "One", (80, 24))
        .await
        .expect("start");
    let conf = env.paths.data_dir().join("tmux.conf");
    assert!(conf.is_file());
    let show = |args: &[&str]| {
        let output = std::process::Command::new("tmux")
            .args(["-L", &env.socket, "show-options"])
            .args(args)
            .env_remove("TMUX")
            .output()
            .expect("tmux show-options");
        String::from_utf8(output.stdout).expect("utf-8")
    };
    assert_eq!(show(&["-s", "extended-keys"]).trim(), "extended-keys on");
    assert_eq!(show(&["-s", "escape-time"]).trim(), "escape-time 10");
    assert_eq!(show(&["-g", "history-limit"]).trim(), "history-limit 10000");
    assert!(
        show(&["-s", "terminal-features"]).contains("xterm*:extkeys"),
        "{}",
        show(&["-s", "terminal-features"])
    );
}

#[tokio::test]
async fn a_project_root_below_the_git_top_level_runs_in_the_same_place() {
    let env = TestEnv::new(AGENT);
    let top = env.root.parent().expect("parent").to_path_buf();
    env.git_init_at(&top);
    let runtime = env.open().await;
    let view = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view;
    // The worktree directory is relative to the git top level.
    let tree = top.join(".bdm/worktrees/bdm-t_1");
    assert_eq!(
        view.session.worktree.map(|tree| tree.path),
        Some(tree.clone())
    );
    assert_eq!(view.session.workdir, tree.join("project"));
    assert!(tree.join("project/README.md").is_file());
    env.wait_argv("bdm-t_1").await;
    let cwd =
        std::fs::read_to_string(env.paths.data_dir().join("argv/bdm-t_1.cwd")).expect("cwd file");
    assert_eq!(Path::new(cwd.trim()), tree.join("project"));
}

#[tokio::test]
async fn the_worktree_dir_setting_selects_the_directory_of_new_worktrees() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let base = env.root.parent().expect("parent").to_path_buf();

    // An absolute directory outside the repository gets no .gitignore.
    let mut config = env.config();
    config.agent.worktree_dir = base.join("trees");
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let view = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start outside the repository")
        .view;
    let tree = base.join("trees/bdm-t_1");
    assert_eq!(view.session.workdir, tree);
    assert_eq!(view.session.worktree.map(|t| t.path), Some(tree.clone()));
    assert!(tree.join("README.md").is_file());
    assert!(!base.join("trees/.gitignore").exists());
    assert!(!env.root.join(".bdm").exists());

    // A relative directory is below the git top level and gets a .gitignore.
    let mut config = env.config();
    config.agent.worktree_dir = PathBuf::from("tmp/trees");
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let view = runtime
        .start_agent_with("t.2", &brief("Two"), options(Some(true), false))
        .await
        .expect("start in a relative directory")
        .view;
    let tree = env.root.join("tmp/trees/bdm-t_2");
    assert_eq!(view.session.workdir, tree);
    assert_eq!(
        std::fs::read_to_string(env.root.join("tmp/trees/.gitignore")).expect("gitignore"),
        "*\n"
    );
    assert_eq!(git(&env.root, &["status", "--porcelain"]), "");

    // The record of the first session keeps its path.
    let first = runtime.find_session("bdm-t_1").expect("first session");
    assert_eq!(
        first.session.worktree.map(|t| t.path),
        Some(base.join("trees/bdm-t_1"))
    );
}

#[tokio::test]
async fn worktree_starts_of_two_processes_get_their_own_names_and_branches() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    // Two runtimes have their own state, like two `bdm` processes.
    let (first, second) = (env.open().await, env.open().await);
    let one = brief("One");
    let (a, b) = tokio::join!(
        first.start_agent_with("t.1", &one, options(Some(true), true)),
        second.start_agent_with("t.1", &one, options(Some(true), true)),
    );
    let mut names = Vec::new();
    let mut branches = Vec::new();
    for started in [a, b] {
        let view = started.expect("start").view;
        let tree = view.session.worktree.expect("worktree");
        assert_eq!(view.session.workdir, tree.path);
        names.push(view.session.name);
        branches.push(tree.branch);
    }
    names.sort();
    branches.sort();
    assert_eq!(names, ["bdm-t_1", "bdm-t_1-2"]);
    assert_eq!(branches, ["bead/t.1", "bead/t.1-2"]);

    // The worktree lock is free when the start ends.
    let lock = std::fs::File::open(env.paths.worktree_lock_file(&env.workspace))
        .expect("worktree lock file");
    until_free(|| lock.try_lock().ok());
    drop(lock);
    // The name lock files go away when the records exist.
    let starts = env.paths.starts_dir(&env.workspace);
    let left: Vec<String> = std::fs::read_dir(&starts)
        .expect("starts directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.ends_with(".lock"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // Without `allow_more`, the start of the second process is refused.
    let two = brief("Two");
    let (a, b) = tokio::join!(
        first.start_agent_with("t.2", &two, options(Some(true), false)),
        second.start_agent_with("t.2", &two, options(Some(true), false)),
    );
    let err = match (a, b) {
        (Ok(started), Err(err)) | (Err(err), Ok(started)) => {
            assert_eq!(started.view.session.name, "bdm-t_2");
            err
        }
        other => panic!("one start must fail: {other:?}"),
    };
    assert!(
        matches!(&err, CoreError::SessionLive { name, .. } if name == "bdm-t_2"),
        "{err:?}"
    );
}

#[tokio::test]
async fn parallel_worktree_starts_get_their_own_names_and_branches() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let runtime = env.open().await;
    let (one, two) = (brief("One"), brief("Two"));
    let (a, b) = tokio::join!(
        runtime.start_agent_with("t.1", &one, options(Some(true), false)),
        runtime.start_agent_with("t.1", &one, options(Some(true), false)),
    );
    let (ok, err) = match (a, b) {
        (Ok(started), Err(err)) | (Err(err), Ok(started)) => (started.view, err),
        other => panic!("one start must fail: {other:?}"),
    };
    assert_eq!(ok.session.name, "bdm-t_1");
    assert!(
        matches!(&err, CoreError::SessionLive { name, .. } if name == "bdm-t_1"),
        "{err:?}"
    );

    let (a, b) = tokio::join!(
        runtime.start_agent_with("t.2", &two, options(Some(true), true)),
        runtime.start_agent_with("t.2", &two, options(Some(true), true)),
    );
    let mut pairs: Vec<(String, String)> = [a, b]
        .into_iter()
        .map(|view| {
            let view = view.expect("start").view;
            let tree = view.session.worktree.expect("worktree");
            (view.session.name, tree.branch)
        })
        .collect();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![
            ("bdm-t_2".to_owned(), "bead/t.2".to_owned()),
            ("bdm-t_2-2".to_owned(), "bead/t.2-2".to_owned()),
        ]
    );
}

/// Calls `changed` on the mirror until its screen contains `text`.
async fn wait_mirror(mirror: &mut beadmux_core::runtime::PaneMirror, text: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !mirror.screen().contents().contains(text) {
        tokio::time::timeout_at(deadline, mirror.changed())
            .await
            .unwrap_or_else(|_| panic!("no {text:?} in {:?}", mirror.screen().contents()))
            .expect("a change of the mirror");
    }
}

#[tokio::test]
async fn pane_mirror_follows_the_output_a_resize_and_the_end_of_the_session() {
    let env = TestEnv::new(AGENT);
    let runtime = env.open().await;
    let err = runtime.mirror_pane("bdm-nope").await.err();
    assert!(matches!(err, Some(CoreError::UnknownSession(_))), "{err:?}");

    let view = runtime
        .start_project_session((40, 10), false)
        .await
        .expect("start");
    let name = view.session.name.clone();
    wait_pane(&runtime, &name, "fake agent ready").await;
    let mut mirror = runtime.mirror_pane(&name).await.expect("mirror");
    assert_eq!(mirror.session(), name);
    assert!(mirror.screen().contents().contains("fake agent ready"));
    let (rows, cols) = mirror.screen().size();
    assert_eq!((rows.get(), cols.get()), (10, 40));

    send_line(&runtime, &name, "hello").await;
    wait_mirror(&mut mirror, "got: hello").await;
    // The line feed can come in a later output than the text.
    let deadline = tokio::time::Instant::now() + WAIT;
    while mirror.cursor().y != 3 {
        tokio::time::timeout_at(deadline, mirror.changed())
            .await
            .unwrap_or_else(|_| panic!("no line feed: {:?}", mirror.cursor()))
            .expect("a change of the mirror");
    }
    let cursor = mirror.cursor();
    assert_eq!((cursor.x, cursor.y, cursor.visible), (0, 3, true));
    assert!(mirror.stats().outputs > 0);

    // A check after the output finds no difference, and gives no change.
    let quiet = tokio::time::timeout(Duration::from_millis(800), mirror.changed()).await;
    assert!(
        quiet.is_err(),
        "a change without output: {quiet:?}, {:?}",
        mirror.stats()
    );
    assert!(mirror.stats().checks >= 1, "{:?}", mirror.stats());
    assert_eq!(mirror.stats().mismatches, 0);

    runtime.resize(&name, 30, 8).await.expect("resize");
    let deadline = tokio::time::Instant::now() + WAIT;
    while mirror.screen().size().1.get() != 30 {
        tokio::time::timeout_at(deadline, mirror.changed())
            .await
            .expect("a resync in time")
            .expect("a change of the mirror");
    }
    assert_eq!(mirror.screen().size().0.get(), 8);
    assert!(mirror.stats().resyncs >= 1);

    runtime.stop_agent(&name).await.expect("stop");
    let end = tokio::time::timeout(WAIT, mirror.changed())
        .await
        .expect("the end in time");
    assert!(matches!(end, Err(CoreError::Mirror { .. })), "{end:?}");
    wait_status(&runtime, &name, |s| matches!(s, AgentStatus::Exited { .. })).await;
    let err = runtime.mirror_pane(&name).await.err();
    assert!(matches!(err, Some(CoreError::SessionNotLive(_))), "{err:?}");
}

/// Writes the cursor style (DECSCUSR) of each input line.
const CURSOR_AGENT: &str = r#"
echo "fake agent ready"
while IFS= read -r line; do printf '\033[%s qstyle %s\r\n' "$line" "$line"; done
"#;

#[tokio::test]
async fn pane_mirror_keeps_the_cursor_style_after_a_check_and_a_resync() {
    let env = TestEnv::new(CURSOR_AGENT);
    let runtime = env.open().await;
    let view = runtime
        .start_project_session((40, 10), false)
        .await
        .expect("start");
    let name = view.session.name.clone();
    wait_pane(&runtime, &name, "fake agent ready").await;
    let mut mirror = runtime.mirror_pane(&name).await.expect("mirror");
    assert_eq!(mirror.cursor().style, Some(CursorStyle::Default));
    send_line(&runtime, &name, "6").await;
    wait_mirror(&mut mirror, "style 6").await;
    assert_eq!(mirror.cursor().style, Some(CursorStyle::SteadyBar));

    // The time of a check.
    let checks = mirror.stats().checks;
    while let Ok(changed) = tokio::time::timeout(Duration::from_millis(800), mirror.changed()).await
    {
        changed.expect("a change of the mirror");
    }
    assert!(mirror.stats().checks > checks);
    assert_eq!(mirror.cursor().style, Some(CursorStyle::SteadyBar));

    runtime.resize(&name, 50, 12).await.expect("resize");
    let deadline = tokio::time::Instant::now() + WAIT;
    while mirror.screen().size().1.get() != 50 {
        tokio::time::timeout_at(deadline, mirror.changed())
            .await
            .expect("a resync in time")
            .expect("a change of the mirror");
    }
    assert_eq!(mirror.cursor().style, Some(CursorStyle::SteadyBar));

    send_line(&runtime, &name, "0").await;
    wait_mirror(&mut mirror, "style 0").await;
    assert_eq!(mirror.cursor().style, Some(CursorStyle::Default));
}

/// Turns off the automatic wrap and writes past the last column for each
/// input line. tmux does not wrap the text, but the vt100 parser does.
const NO_WRAP_AGENT: &str = r#"
echo "fake agent ready"
while IFS= read -r line; do
  printf '\033[?7l%s\r\nend of %s\n' "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx" "$line"
done
"#;

#[tokio::test]
async fn pane_mirror_check_replaces_a_wrong_screen() {
    let env = TestEnv::new(NO_WRAP_AGENT);
    let runtime = env.open().await;
    let view = runtime
        .start_project_session((40, 10), false)
        .await
        .expect("start");
    let name = view.session.name.clone();
    wait_pane(&runtime, &name, "fake agent ready").await;
    let mut mirror = runtime.mirror_pane(&name).await.expect("mirror");
    send_line(&runtime, &name, "a").await;
    wait_mirror(&mut mirror, "end of a").await;
    let captured = runtime
        .capture(&name, CaptureRequest::default())
        .await
        .expect("capture");
    let row = |rows: Vec<String>, prefix: &str| {
        rows.iter()
            .position(|line| line.starts_with(prefix))
            .unwrap_or(usize::MAX)
    };
    let mirror_rows = |mirror: &beadmux_core::runtime::PaneMirror| {
        let cols = mirror.screen().size().1.get();
        mirror.screen().rows(0, cols).collect::<Vec<_>>()
    };
    let captured: Vec<String> = captured.lines().map(str::to_owned).collect();
    // The parser wrapped the 50 characters into a second row.
    assert_eq!(
        row(mirror_rows(&mirror), "end of a"),
        row(captured.clone(), "end of a") + 1
    );
    // The check after the output replaces the screen with the capture.
    let deadline = tokio::time::Instant::now() + WAIT;
    while mirror.stats().mismatches == 0 {
        tokio::time::timeout_at(deadline, mirror.changed())
            .await
            .expect("a check in time")
            .expect("a change of the mirror");
    }
    assert_eq!(
        row(mirror_rows(&mirror), "end of a"),
        row(captured, "end of a")
    );
}

/// Draws a select prompt like survey, the prompts of `gh`. The first input
/// line starts the prompt: a save of the cursor and the first draw. Each
/// next line draws the prompt again: a restore of the saved cursor, an erase
/// of the last draw, the new draw, a save and a move up.
///
/// A terminal can give one draw in more than one output, mostly at a line
/// end. The pause makes this split in each draw. The last sequence moves the
/// cursor to [`SELECT_CURSOR`], so a test can see the end of the draw.
const SELECT_AGENT: &str = r#"
stty -echo
echo "fake agent ready"
draw() {
  printf '\033\070\033[0G\033[2K'
  [ -z "$2" ] || printf '\033[1A\033[0G\033[2K\033[1A\033[0G\033[2K'
  printf '? Pick one\r\n> %s' "$1"
  sleep 0.1
  printf '\r\n\033\067\033[1A\033[3G'
}
IFS= read -r line
printf '\033\067'
draw "$line"
while IFS= read -r line; do draw "$line" again; done
"#;

/// The column and the row of the cursor at the end of a draw of
/// [`SELECT_AGENT`]. No earlier part of a draw that shows the option has
/// the cursor there.
const SELECT_CURSOR: (u16, u16) = (2, 2);

/// The lines of the screen of the mirror, without the trailing spaces and
/// the empty lines at the end. A capture keeps the trailing spaces.
fn mirror_lines(mirror: &beadmux_core::runtime::PaneMirror) -> Vec<String> {
    let mut lines: Vec<String> = mirror
        .screen()
        .contents()
        .lines()
        .map(|line| line.trim_end().to_owned())
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Selects `option` in the prompt of [`SELECT_AGENT`], and checks each
/// screen of the mirror until the end of the draw. The option alone does not
/// show the end: the rest of the draw is then a change that comes later.
async fn select_in_mirror(
    runtime: &Runtime,
    name: &str,
    mirror: &mut beadmux_core::runtime::PaneMirror,
    option: &str,
) {
    send_line(runtime, name, option).await;
    let selected = format!("> {option}");
    let deadline = tokio::time::Instant::now() + WAIT;
    let drawn = |mirror: &beadmux_core::runtime::PaneMirror| {
        let cursor = mirror.cursor();
        mirror_lines(mirror).contains(&selected) && (cursor.x, cursor.y) == SELECT_CURSOR
    };
    while !drawn(mirror) {
        tokio::time::timeout_at(deadline, mirror.changed())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "no end of the draw of {selected:?} in {:?}, {:?}",
                    mirror_lines(mirror),
                    mirror.cursor()
                )
            })
            .expect("a change of the mirror");
        let lines = mirror_lines(mirror);
        assert_eq!(
            lines.first().map(String::as_str),
            Some("fake agent ready"),
            "{lines:?}"
        );
    }
    assert_eq!(
        mirror_lines(mirror),
        ["fake agent ready", "? Pick one", &selected]
    );
}

#[tokio::test]
async fn pane_mirror_keeps_the_saved_cursor_of_a_prompt() {
    let env = TestEnv::new(SELECT_AGENT);
    let runtime = env.open().await;
    let view = runtime
        .start_project_session((40, 10), false)
        .await
        .expect("start");
    let name = view.session.name.clone();
    wait_pane(&runtime, &name, "fake agent ready").await;
    let mut mirror = runtime.mirror_pane(&name).await.expect("mirror");
    select_in_mirror(&runtime, &name, &mut mirror, "merge").await;
    // A check replaces the parser after each draw, and finds no difference.
    for option in ["squash", "rebase"] {
        let quiet = tokio::time::timeout(Duration::from_millis(800), mirror.changed()).await;
        assert!(
            quiet.is_err(),
            "a change without output: {quiet:?}, {:?}",
            mirror.stats()
        );
        select_in_mirror(&runtime, &name, &mut mirror, option).await;
    }
    let quiet = tokio::time::timeout(Duration::from_millis(800), mirror.changed()).await;
    assert!(
        quiet.is_err(),
        "a change without output: {quiet:?}, {:?}",
        mirror.stats()
    );
    assert!(mirror.stats().checks >= 2, "{:?}", mirror.stats());
    assert_eq!(mirror.stats().mismatches, 0);

    // A new mirror does not know the saved cursor. A resync gives the
    // screen after the draw.
    drop(mirror);
    let mut mirror = runtime.mirror_pane(&name).await.expect("mirror");
    select_in_mirror(&runtime, &name, &mut mirror, "squash").await;
    assert!(mirror.stats().resyncs >= 1, "{:?}", mirror.stats());
}

/// Opens a runtime with the sandbox on. `bdm_exe` is the fake agent, so the
/// pane of a sandboxed session runs the fake agent with the arguments
/// `agent-exec --plan <file>`.
async fn open_sandboxed(env: &TestEnv, config: Config) -> Runtime {
    Runtime::open_with_tmux(
        env.paths.clone(),
        config,
        AgentRegistry::builtin().expect("agents"),
        RuntimeOptions {
            bdm_exe: env.agent.clone(),
            ..env.options(Duration::from_secs(1))
        },
        env.tmux.clone(),
    )
    .await
    .expect("open runtime")
}

/// The prompt before the note about heavy commands.
fn without_heavy_note(prompt: &str) -> &str {
    let (text, note) = prompt.split_once("\n\nHeavy commands: ").expect("note");
    assert!(note.contains(" heavy -- <command>`"), "{note}");
    text
}

fn read_json(path: &Path) -> serde_json::Value {
    let bytes = std::fs::read(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    serde_json::from_slice(&bytes).expect("json")
}

fn path_text(path: &Path) -> String {
    path.display().to_string()
}

fn strings(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_owned())
        .collect()
}

#[tokio::test]
async fn a_sandboxed_worktree_session_runs_through_agent_exec_with_narrow_write_paths() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let mut config = env.config();
    config.agent.sandbox = true;
    config.agent.sandbox_env = vec!["MY_KEY".to_owned()];
    config.agent.sandbox_domains = vec!["crates.io".to_owned()];
    let runtime = open_sandboxed(&env, config.clone()).await;
    runtime
        .check_bead_start(None, None, None)
        .expect("claude has a sandbox");
    let view = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view;
    assert_eq!(view.session.sandbox, Some(true));
    let tree = view.session.worktree.expect("worktree").path;

    let session_dir = env.paths.data_dir().join("sessions/bdm-t_1");
    let plan_path = session_dir.join("plan.json");
    let argv = env.wait_argv("bdm-t_1").await;
    assert_eq!(
        argv,
        vec![
            "agent-exec".to_owned(),
            "--plan".to_owned(),
            plan_path.display().to_string(),
        ]
    );
    let plan = read_json(&plan_path);
    let agent_argv = strings(&plan["argv"]);
    assert_eq!(agent_argv[0], env.agent.display().to_string());
    assert_eq!(
        arg_after(&agent_argv, "--settings"),
        session_dir.join("settings.json").to_str()
    );
    assert_eq!(strings(&plan["pass"]), vec!["MY_KEY"]);
    let plan_env = plan["env"].as_array().expect("env");
    assert!(plan_env.contains(&serde_json::json!(["BDM_SESSION", "bdm-t_1"])));
    let dolt_root = session_dir.join("dolt");
    assert!(plan_env.contains(&serde_json::json!([
        "DOLT_ROOT_PATH",
        path_text(&dolt_root)
    ])));
    assert!(dolt_root.is_dir());

    let settings = read_json(&session_dir.join("settings.json"));
    assert!(settings["hooks"].is_object());
    assert_eq!(settings["sandbox"]["enabled"], true);
    assert_eq!(
        strings(&settings["sandbox"]["network"]["allowedDomains"]),
        vec!["crates.io"]
    );
    let common = env.root.join(".git");
    let admins: Vec<PathBuf> = std::fs::read_dir(common.join("worktrees"))
        .expect("admin dirs")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert_eq!(admins.len(), 1);
    let admin = &admins[0];
    let path = |p: &Path| p.display().to_string();
    let write = strings(&settings["sandbox"]["filesystem"]["allowWrite"]);
    assert_eq!(
        write,
        vec![
            path(&env.workspace),
            format!("{}.gate.lock", env.workspace.display()),
            path(&session_dir.join("dolt")),
            path(&common.join("objects")),
            path(&common.join("refs/heads/bead")),
            path(&common.join("logs/refs/heads/bead")),
            path(&common.join("packed-refs.lock")),
            path(admin),
        ]
    );
    let deny_write = strings(&settings["sandbox"]["filesystem"]["denyWrite"]);
    assert!(
        deny_write.contains(&path(&admin.join("commondir"))),
        "{deny_write:?}"
    );
    assert!(deny_write.contains(&path(&env.workspace.join("config.yaml"))));
    assert!(
        deny_write.contains(&path(&tree.join(".git"))),
        "{deny_write:?}"
    );
    let read = strings(&settings["sandbox"]["filesystem"]["allowRead"]);
    let pool = env.paths.pool_dir();
    assert!(pool.join("heavy-0").is_file() && pool.join("limits.json").is_file());
    if !read.is_empty() {
        assert!(read.contains(&path(&pool)), "{read:?}");
        assert!(read.contains(&path(&env.root)), "{read:?}");
        assert!(read.contains(&path(&tree)), "{read:?}");
    }

    // A resume writes the plan again and runs through `bdm agent-exec`.
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    std::fs::remove_file(&plan_path).expect("remove plan");
    std::fs::remove_file(env.argv_file("bdm-t_1")).expect("remove argv");
    let resumed = runtime
        .resume_agent("bdm-t_1", (80, 24), None)
        .await
        .expect("resume");
    assert_eq!(resumed.session.sandbox, Some(true));
    assert_eq!(env.wait_argv("bdm-t_1").await[0], "agent-exec");
    let plan = read_json(&plan_path);
    assert_eq!(strings(&plan["argv"])[1], "--resume");

    // Without the sandbox, the same name runs the agent directly and loses
    // its plan file.
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    std::fs::remove_file(env.argv_file("bdm-t_1")).expect("remove argv");
    config.agent.sandbox = false;
    let open = open_sandboxed(&env, config).await;
    let resumed = open
        .resume_agent("bdm-t_1", (80, 24), None)
        .await
        .expect("resume without the sandbox");
    // The view comes from the store: the record keeps the sandbox of the
    // last resume.
    assert_eq!(resumed.session.sandbox, Some(false));
    assert_eq!(env.wait_argv("bdm-t_1").await[0], "--resume");
    assert!(!plan_path.exists());
    let settings = read_json(&session_dir.join("settings.json"));
    assert!(settings.get("sandbox").is_none(), "{settings}");
}

#[tokio::test]
async fn a_sandboxed_session_in_the_project_root_cannot_write_the_git_config() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let mut config = env.config();
    config.agent.sandbox = true;
    let runtime = open_sandboxed(&env, config).await;
    runtime
        .start_agent_with("t.1", &brief("One"), options(Some(false), false))
        .await
        .expect("start");
    assert_eq!(env.wait_argv("bdm-t_1").await[0], "agent-exec");
    let settings = read_json(&env.paths.data_dir().join("sessions/bdm-t_1/settings.json"));
    let common = env.root.join(".git");
    let write = strings(&settings["sandbox"]["filesystem"]["allowWrite"]);
    assert_eq!(write.last(), Some(&common.display().to_string()));
    let deny_write = strings(&settings["sandbox"]["filesystem"]["denyWrite"]);
    for name in [
        "config",
        "commondir",
        "hooks",
        "worktrees",
        "modules",
        "info",
    ] {
        let denied = common.join(name).display().to_string();
        assert!(
            deny_write.contains(&denied),
            "{denied} not in {deny_write:?}"
        );
    }
    for denied in [
        env.root.join(".bdm/worktrees"),
        env.root.join(".claude"),
        env.root.join(".mcp.json"),
    ] {
        let denied = denied.display().to_string();
        assert!(
            deny_write.contains(&denied),
            "{denied} not in {deny_write:?}"
        );
    }

    // A project session has no sandbox.
    let view = runtime
        .start_project_session((80, 24), false)
        .await
        .expect("project session");
    assert_eq!(view.session.sandbox, Some(false));
    let argv = env.wait_argv(&view.session.name).await;
    assert_eq!(argv[0], "--session-id");
    let settings = read_json(
        &env.paths
            .data_dir()
            .join("sessions")
            .join(&view.session.name)
            .join("settings.json"),
    );
    assert!(settings.get("sandbox").is_none(), "{settings}");
}

#[tokio::test]
async fn a_sandboxed_session_does_not_count_the_mount_point_files_of_its_sandbox() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let base = git(&env.root, &["branch", "--show-current"])
        .trim()
        .to_owned();
    let mut config = env.config();
    config.agent.sandbox = true;
    let runtime = open_sandboxed(&env, config.clone()).await;
    let tree = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view
        .session
        .worktree
        .expect("worktree");
    let start = head_of(&tree.path);
    runtime
        .start_agent_with("t.2", &brief("Two"), options(Some(false), false))
        .await
        .expect("start in the project root");

    // The sandbox of Claude Code on Linux makes empty files such as these
    // while a command runs. `notes.txt` is not a name of the sandbox.
    for dir in [&tree.path, &env.root] {
        std::fs::create_dir(dir.join(".claude")).expect("directory");
        for name in [".mcp.json", ".bashrc", ".claude/skills", "notes.txt"] {
            std::fs::write(dir.join(name), "").expect("write");
        }
    }
    runtime.refresh_worktrees().await;
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        known(&base, &start, 0, 1, 0)
    );
    let root = runtime.root_state().borrow().clone().expect("root state");
    assert_eq!(root.uncommitted, 1);
    let summary = runtime.project_git().await.expect("summary");
    assert_eq!(summary.status.expect("status").untracked, 1);

    // A file with content is not a mount point file.
    std::fs::write(tree.path.join(".bashrc"), "export A=1\n").expect("write");
    runtime.refresh_worktrees().await;
    assert_eq!(
        worktree_state_of(&runtime, "bdm-t_1"),
        known(&base, &start, 0, 2, 0)
    );

    // After a resume without the sandbox, each file counts.
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    config.agent.sandbox = false;
    let open = open_sandboxed(&env, config).await;
    let resumed = open
        .resume_agent("bdm-t_1", (80, 24), None)
        .await
        .expect("resume without the sandbox");
    assert_eq!(resumed.session.sandbox, Some(false));
    open.refresh_worktrees().await;
    assert_eq!(
        worktree_state_of(&open, "bdm-t_1"),
        known(&base, &start, 0, 4, 0)
    );
    // The session in the project root still has its sandbox.
    let root = open.root_state().borrow().clone().expect("root state");
    assert_eq!(root.uncommitted, 1);
}

#[tokio::test]
async fn remove_worktree_deletes_the_mount_point_files_that_the_sandbox_left() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let mut config = env.config();
    config.agent.sandbox = true;
    let runtime = open_sandboxed(&env, config).await;
    let tree = runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("start")
        .view
        .session
        .worktree
        .expect("worktree");
    runtime.stop_agent("bdm-t_1").await.expect("stop");
    std::fs::create_dir(tree.path.join(".claude")).expect("directory");
    for name in [".mcp.json", ".bashrc", ".claude/skills"] {
        std::fs::write(tree.path.join(name), "").expect("write");
    }
    runtime
        .remove_worktree("bdm-t_1", false)
        .await
        .expect("remove");
    assert!(!tree.path.exists());
    assert!(runtime.find_session("bdm-t_1").is_none());
}

/// The `-c <key>=<value>` pairs of a Codex argv, with each value parsed as
/// TOML.
fn codex_config(argv: &[String]) -> toml::Table {
    let mut table = toml::Table::new();
    for pair in argv.windows(2).filter(|pair| pair[0] == "-c") {
        let (key, value) = pair[1].split_once('=').expect("key=value");
        let parsed: toml::Table = toml::from_str(&format!("x = {value}")).expect("toml");
        table.insert(key.to_owned(), parsed["x"].clone());
    }
    table
}

#[tokio::test]
async fn a_sandboxed_codex_worktree_session_gets_the_permission_profile() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let mut config = config_with_all_agents(&env);
    config.agent.sandbox = true;
    config.agent.sandbox_env = vec!["MY_KEY".to_owned()];
    let runtime = open_sandboxed(&env, config).await;
    runtime
        .check_bead_start(Some("codex"), None, None)
        .expect("codex has a sandbox");
    let start = StartOptions {
        agent: Some("codex".to_owned()),
        ..options(Some(true), false)
    };
    let view = runtime
        .start_agent_with("t.1", &brief("One"), start)
        .await
        .expect("start")
        .view;
    let workdir = view.session.workdir.clone();
    let tree = view.session.worktree.expect("worktree").path;
    assert_eq!(workdir, tree);
    assert_eq!(env.wait_argv("bdm-t_1").await[0], "agent-exec");

    let session_dir = env.paths.data_dir().join("sessions/bdm-t_1");
    let plan = read_json(&session_dir.join("plan.json"));
    let argv = strings(&plan["argv"]);
    assert!(argv.contains(&"--no-daemon".to_owned()), "{argv:?}");
    assert_eq!(arg_after(&argv, "--ask-for-approval"), Some("never"));
    assert!(!argv.contains(&"--sandbox".to_owned()), "{argv:?}");
    assert_eq!(strings(&plan["pass"]), vec!["MY_KEY", "CODEX_HOME"]);
    let settings = read_json(&session_dir.join("settings.json"));
    assert!(settings.get("sandbox").is_none(), "{settings}");

    let config = codex_config(&argv);
    assert_eq!(config["default_permissions"].as_str(), Some("beadmux"));
    let profile = &config["permissions"]["beadmux"];
    assert_eq!(profile["extends"].as_str(), Some(":workspace"));
    assert_eq!(profile["network"]["enabled"].as_bool(), Some(false));
    let common = env.root.join(".git");
    let admins: Vec<PathBuf> = std::fs::read_dir(common.join("worktrees"))
        .expect("admin dirs")
        .map(|entry| entry.expect("entry").path())
        .collect();
    let admin = &admins[0];
    let filesystem = &profile["filesystem"];
    let access = |path: &Path| filesystem.get(path_text(path)).and_then(|v| v.as_str());
    assert_eq!(access(&env.paths.pool_dir()), Some("read"), "{filesystem}");
    for path in [
        &tree,
        admin,
        &common.join("refs/heads/bead"),
        &env.workspace,
    ] {
        assert_eq!(
            access(path),
            Some("write"),
            "{} in {filesystem}",
            path.display()
        );
    }
    // The Linux sandbox of Codex accepts a file as a write path only with
    // these entries. The profile of the other systems does not have them.
    let gate = PathBuf::from(format!("{}.gate.lock", env.workspace.display()));
    for lock in [gate, common.join("packed-refs.lock")] {
        assert_eq!(access(&lock), Some("write"), "{}", lock.display());
        for name in [".git", ".agents", ".codex", ".aws"] {
            let expected = cfg!(target_os = "linux").then_some("write");
            assert_eq!(access(&lock.join(name)), expected, "{}", lock.display());
        }
    }
    // Codex on Linux cannot open the lock when it does not exist, and the
    // system prompt tells this to the agent.
    let instructions = config["developer_instructions"].as_str().expect("text");
    assert_eq!(
        instructions.contains("packed-refs.lock"),
        cfg!(target_os = "linux"),
        "{instructions}"
    );
    // `git commit` writes the admin directory, but the files that tell git
    // where its configuration is stay read-only.
    for path in [
        tree.join(".git"),
        admin.join("commondir"),
        admin.join("gitdir"),
        env.workspace.join("config.yaml"),
    ] {
        assert_eq!(
            access(&path),
            Some("read"),
            "{} in {filesystem}",
            path.display()
        );
    }
    assert_eq!(
        config["projects"][path_text(&tree).as_str()]["trust_level"].as_str(),
        Some("untrusted")
    );
}

#[tokio::test]
async fn an_agent_without_a_sandbox_fails_before_it_takes_a_name() {
    let env = TestEnv::new(AGENT);
    let mut config = config_with_all_agents(&env);
    config.agent.sandbox = true;
    let runtime = open_sandboxed(&env, config).await;
    assert!(matches!(
        runtime.check_bead_start(Some("opencode"), None, None),
        Err(CoreError::NoSandbox { .. })
    ));
    let start = StartOptions {
        agent: Some("opencode".to_owned()),
        ..options(Some(false), false)
    };
    assert!(matches!(
        runtime.start_agent_with("t.1", &brief("One"), start).await,
        Err(CoreError::NoSandbox { .. })
    ));
    assert!(env.store().load().expect("load store").is_empty());
    assert!(!env.root.join(".bdm").exists());
    // A project session of an agent without a sandbox starts.
    let project = StartOptions {
        agent: Some("codex".to_owned()),
        ..options(None, false)
    };
    runtime
        .start_project_session_with(project)
        .await
        .expect("project session");
}

#[tokio::test]
async fn a_server_mode_workspace_refuses_a_sandbox_without_a_rule_for_its_server() {
    let env = TestEnv::new(AGENT);
    std::fs::write(
        env.workspace.join("metadata.json"),
        r#"{"backend": "dolt", "dolt_mode": "server", "dolt_server_port": 3307}"#,
    )
    .expect("write metadata");
    let mut config = config_with_all_agents(&env);
    config.agent.sandbox = true;
    let runtime = open_sandboxed(&env, config.clone()).await;
    for agent in ["claude", "codex"] {
        assert!(matches!(
            runtime.check_bead_start(Some(agent), None, None),
            Err(CoreError::SandboxBdServer { .. })
        ));
    }
    let start = StartOptions {
        agent: Some("claude".to_owned()),
        ..options(Some(false), false)
    };
    assert!(matches!(
        runtime.start_agent_with("t.1", &brief("One"), start).await,
        Err(CoreError::SandboxBdServer { .. })
    ));
    assert!(env.store().load().expect("load store").is_empty());

    // The global opt-in opens the local ports for Claude Code on macOS.
    config.agent.sandbox_local_ports = true;
    let runtime = open_sandboxed(&env, config.clone()).await;
    assert_eq!(
        runtime.check_bead_start(Some("claude"), None, None).is_ok(),
        cfg!(target_os = "macos")
    );
    assert!(matches!(
        runtime.check_bead_start(Some("codex"), None, None),
        Err(CoreError::SandboxBdServer { .. })
    ));

    // The repository selects the socket in metadata.json, so only a socket
    // of agent.sandbox_sockets in the global file passes.
    let socket = env.root.join("dolt.sock");
    std::fs::write(
        env.workspace.join("metadata.json"),
        format!(
            r#"{{"dolt_mode": "server", "dolt_server_socket": "{}"}}"#,
            socket.display()
        ),
    )
    .expect("write metadata");
    config.agent.sandbox_local_ports = false;
    let runtime = open_sandboxed(&env, config.clone()).await;
    assert!(matches!(
        runtime.check_bead_start(Some("claude"), None, None),
        Err(CoreError::SandboxBdServer { .. })
    ));
    config.agent.sandbox_sockets = vec![socket];
    let runtime = open_sandboxed(&env, config).await;
    assert_eq!(
        runtime.check_bead_start(Some("claude"), None, None).is_ok(),
        cfg!(target_os = "macos")
    );
    assert!(matches!(
        runtime.check_bead_start(Some("codex"), None, None),
        Err(CoreError::SandboxBdServer { .. })
    ));
}

#[tokio::test]
async fn a_review_runs_in_a_detached_worktree_and_each_review_gets_its_own() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let runtime = env.open().await;
    // A live agent on the bead does not stop a review.
    runtime
        .start_agent_with("t.1", &brief("One"), options(None, false))
        .await
        .expect("bead start");
    let head = git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned();
    let review = ReviewBrief {
        number: 7,
        title: "One".to_owned(),
        url: "https://example.test/pull/7".to_owned(),
        head: "bead/t.1".to_owned(),
        base: "main".to_owned(),
        head_oid: head.clone(),
    };
    let view = runtime
        .start_review("t.1", &review, options(None, false))
        .await
        .expect("review start")
        .view;
    assert_eq!(view.session.name, "bdm-pr7-project");
    assert_eq!(view.session.bead_id, "t.1");
    assert_eq!(view.session.review.as_ref().map(|r| r.number), Some(7));
    let tree = view.session.worktree.clone().expect("worktree");
    assert_eq!(tree.path, env.root.join(".bdm/worktrees/bdm-pr7-project"));
    assert_eq!(tree.branch, "");
    assert_eq!(view.session.workdir, tree.path);
    assert_eq!(git(&tree.path, &["rev-parse", "HEAD"]).trim(), head);
    // The review is not a session of the bead.
    assert_eq!(runtime.bead_sessions("t.1").len(), 1);
    let stored = env.store().load().expect("load");
    let record = stored.iter().find(|r| r.name == "bdm-pr7-project");
    assert_eq!(
        record.and_then(|r| r.review.as_ref()).map(|r| r.number),
        Some(7)
    );

    // A second review gets a new name and a new worktree, also when the
    // first one exited, and also without a bead.
    runtime.stop_agent("bdm-pr7-project").await.expect("stop");
    let second = runtime
        .start_review("", &review, options(None, false))
        .await
        .expect("second review")
        .view;
    assert_eq!(second.session.name, "bdm-pr7-project-2");
    assert!(!second.session.is_project());
    let second_tree = second.session.worktree.clone().expect("worktree");
    assert_ne!(second_tree.path, tree.path);

    // The worktree of a review has no branch to delete.
    let removed = runtime
        .remove_worktree("bdm-pr7-project", true)
        .await
        .expect("remove");
    assert_eq!(removed.branch, BranchOutcome::Kept);
    assert!(!tree.path.exists());
}

#[tokio::test]
async fn a_review_that_tmux_does_not_start_leaves_no_worktree() {
    let mut env = TestEnv::new(AGENT);
    env.git_init();
    // `new-session` fails: before the session exists with the file `before`,
    // and after it with the file `after`.
    let script = env.agent.with_file_name("fake-tmux.sh");
    beadmux_testutil::write_executable(
        &script,
        r#"#!/bin/sh
dir="$(dirname "$0")"
case " $* " in
  *" new-session "*)
    if [ -f "$dir/before" ]; then echo "fake failure" >&2; exit 1; fi
    if [ -f "$dir/after" ]; then tmux "$@"; echo "fake failure" >&2; exit 1; fi
    ;;
esac
exec tmux "$@"
"#,
    );
    let (before, after) = (
        script.with_file_name("before"),
        script.with_file_name("after"),
    );
    env.tmux = env.tmux.clone().with_binary(&script);
    let runtime = env.open().await;
    let review = ReviewBrief {
        number: 7,
        title: "One".to_owned(),
        url: "https://example.test/pull/7".to_owned(),
        head: "feature".to_owned(),
        base: "main".to_owned(),
        head_oid: git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned(),
    };
    let start = || runtime.start_review("", &review, options(None, false));
    let trees = env.root.join(".bdm/worktrees");

    std::fs::write(&before, "").expect("before");
    for _ in 0..2 {
        let err = start().await.map(|_| ()).expect_err("no session");
        assert!(err.to_string().contains("fake failure"), "{err}");
        assert!(!trees.join("bdm-pr7-project").exists());
    }
    std::fs::remove_file(&before).expect("remove before");
    let view = start().await.expect("retry").view;
    assert_eq!(view.session.name, "bdm-pr7-project");

    // The agent runs in the worktree, so the worktree stays.
    std::fs::write(&after, "").expect("after");
    let err = start().await.map(|_| ()).expect_err("a late failure");
    assert!(err.to_string().contains("fake failure"), "{err}");
    assert!(trees.join("bdm-pr7-project-2").is_dir());
    assert!(trees.join("bdm-pr7-project").is_dir());
}

/// A fake wrapper: writes its path and its arguments like [`AGENT`], then
/// echoes input lines. It does not run the command after it.
const WRAPPER: &str = r#"
dir="$BDM_DATA_DIR/argv"
mkdir -p "$dir"
{ printf '%s\0' "$0"; for arg in "$@"; do printf '%s\0' "$arg"; done; } > "$dir/$BDM_SESSION.tmp"
mv "$dir/$BDM_SESSION.tmp" "$dir/$BDM_SESSION"
echo "fake wrapper ready"
while IFS= read -r line; do echo "got: $line"; done
"#;

#[tokio::test]
async fn review_start_without_bead_runs_in_wrapper() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let script = env.agent.with_file_name("fake-wrapper.sh");
    beadmux_testutil::write_executable(&script, &format!("#!/bin/sh\n{WRAPPER}"));
    let wrapper = vec![script.display().to_string(), "--vm".to_owned()];
    let mut config = env.config();
    config.agent.wrapper = wrapper.clone();
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    let review = ReviewBrief {
        number: 7,
        title: "One".to_owned(),
        url: "https://example.test/pull/7".to_owned(),
        head: "feature".to_owned(),
        base: "main".to_owned(),
        head_oid: git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned(),
    };
    let view = runtime
        .start_review("", &review, options(None, false))
        .await
        .expect("review start")
        .view;
    let name = view.session.name.clone();
    assert!(!view.session.is_project());
    assert_eq!(view.session.wrapper.as_ref(), Some(&wrapper));

    // The pane runs the wrapper, then `bdm agent-exec` with the plan file.
    let plan = env.paths.session_plan_file(&name);
    let mut expected = wrapper.clone();
    expected.extend([
        "/usr/local/bin/bdm".to_owned(),
        "agent-exec".to_owned(),
        "--plan".to_owned(),
        plan.display().to_string(),
    ]);
    assert_eq!(env.wait_argv(&name).await, expected);
    assert!(plan.is_file());

    // The record keeps the wrapper for a resume.
    let stored = env.store().load().expect("load");
    let record = stored.iter().find(|r| r.name == name).expect("record");
    assert_eq!(record.wrapper.as_ref(), Some(&wrapper));
}

#[tokio::test]
async fn a_branch_review_is_no_session_of_its_bead_and_no_project_session() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    git(&env.root, &["branch", "bug/parser"]);
    let head = git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned();
    let runtime = env.open().await;
    runtime
        .start_agent_with("t.1", &brief("One"), options(Some(false), false))
        .await
        .expect("bead start");
    let review = runtime
        .branch_review("bug/parser", None)
        .await
        .expect("branch check");
    assert_eq!(review.head_oid, head);
    let view = runtime
        .start_branch_review("t.1", &review, options(None, false))
        .await
        .expect("branch review start")
        .view;
    let name = view.session.name.clone();
    assert_eq!(name, "bdm-review-bug-parser");
    assert_eq!(view.session.bead_id, "t.1");
    assert!(view.session.is_branch_review() && !view.session.is_project());
    let tree = view.session.worktree.clone().expect("worktree");
    assert_eq!(tree.path, env.root.join(".bdm/worktrees").join(&name));
    assert_eq!(tree.branch, "");
    assert_eq!(view.session.workdir, tree.path);
    assert_eq!(git(&tree.path, &["rev-parse", "HEAD"]).trim(), head);
    let stored = env.store().load().expect("load");
    let record = stored.iter().find(|r| r.name == name).expect("record");
    assert_eq!(record.branch_review.as_ref(), Some(&review));
    assert_eq!(record.review, None);

    // The review is not a session of the bead, and a bead start does not
    // see it as a live agent of the bead.
    let bead: Vec<String> = runtime
        .bead_sessions("t.1")
        .into_iter()
        .map(|view| view.session.name)
        .collect();
    assert_eq!(bead, ["bdm-t_1"]);
    runtime
        .stop_agent("bdm-t_1")
        .await
        .expect("stop the bead agent");
    runtime
        .start_agent_with("t.1", &brief("One"), options(Some(false), false))
        .await
        .expect("a bead start next to a live branch review");

    // A live branch review is not a live project session.
    let project = runtime
        .start_project_session((80, 24), false)
        .await
        .expect("project start next to a live branch review");
    assert!(project.session.is_project());

    // A second review of the branch gets a new name and a new worktree.
    let second = runtime
        .start_branch_review("", &review, options(None, false))
        .await
        .expect("second branch review")
        .view;
    assert_eq!(second.session.name, "bdm-review-bug-parser-2");
    assert!(!second.session.is_project());

    // A resume keeps the branch review.
    runtime.stop_agent(&name).await.expect("stop");
    let resumed = runtime
        .resume_agent(&name, (80, 24), None)
        .await
        .expect("resume");
    assert_eq!(resumed.session.branch_review.as_ref(), Some(&review));
    assert_eq!(resumed.session.workdir, tree.path);

    // The worktree of a branch review has no branch to delete.
    runtime.stop_agent(&name).await.expect("stop again");
    let removed = runtime.remove_worktree(&name, true).await.expect("remove");
    assert_eq!(removed.branch, BranchOutcome::Kept);
    assert!(!tree.path.exists());
    assert!(git(&env.root, &["branch", "--list", "bug/parser"]).contains("bug/parser"));
}

#[tokio::test]
async fn a_validation_session_has_its_own_worktree_the_check_list_and_a_sandbox() {
    let env = TestEnv::new(AGENT);
    env.git_init();
    let head = git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned();
    let check = beadmux_core::CheckConfig {
        name: "test".to_owned(),
        command: vec!["touch".to_owned(), "made".to_owned()],
        required: true,
        timeout_secs: 60,
        project: None,
    };
    let brief = beadmux_core::ChecksBrief {
        run: "run-0000000b".to_owned(),
        head_oid: head.clone(),
        checks: vec![check],
        voyage: false,
    };
    // With the sandbox off, the start makes no session and no worktree.
    let mut off = env.config();
    off.agent.sandbox = false;
    let runtime = env.open_with(off, Duration::from_secs(1)).await;
    let refused = runtime
        .start_validation(&brief, options(None, false))
        .await
        .expect_err("a validation without a sandbox");
    assert!(
        matches!(refused, CoreError::ValidationSandbox { .. }),
        "{refused:?}"
    );
    assert!(runtime.sessions().borrow().is_empty());
    assert!(!env.root.join(".bdm/worktrees").exists());

    let mut on = env.config();
    on.agent.sandbox = true;
    let runtime = open_sandboxed(&env, on).await;
    let view = runtime
        .start_validation(&brief, options(None, false))
        .await
        .expect("validation start")
        .view;
    let session = &view.session;
    assert_eq!(session.name, "bdm-checks-run-0000000b");
    assert!(session.is_validation() && !session.is_project() && !session.is_review());
    assert_eq!(session.sandbox, Some(true));
    let tree = session.worktree.clone().expect("worktree");
    assert_eq!(tree.branch, "");
    assert_eq!(git(&tree.path, &["rev-parse", "HEAD"]).trim(), head);
    let state = runtime.worktree_head(&session.name).await.expect("state");
    assert_eq!(state, (head, 0));
    let dir = env.paths.session_result_dir(&session.name);
    let request = beadmux_core::delegate::deliver::CheckRequest::read(&dir)
        .expect("read")
        .expect("request");
    assert_eq!(request.checks, brief.checks);
    assert_eq!(request.worktree, tree.path);
    assert!(!tree.path.join("made").exists());
}

/// An agent that is silent for the quiet time is finished. A line that it
/// writes later, after an idle moment, gives the slot back to it. The count
/// also has an agent of another project.
#[tokio::test]
async fn an_agent_uses_its_slot_until_its_pane_is_silent() {
    let env = TestEnv::new(AGENT);
    let mut config = env.config();
    config.queue.quiet_secs = 4;
    config.queue.need_mib = 0;
    config.queue.max_agents = 1;
    let runtime = env.open_with(config, Duration::from_secs(1)).await;
    assert_eq!(runtime.room(0).await.unwrap().used(), 0);
    let slot = runtime.try_slot(0).await.unwrap();
    let start = StartOptions {
        slot: Some(slot.clone()),
        ..options(Some(false), false)
    };
    let started = runtime.start_agent_with("x-1", &brief("One"), start).await;
    let name = started.expect("start").view.session.name;
    drop(slot);
    wait_pane(&runtime, &name, "fake agent ready").await;
    assert!(runtime.try_slot(0).await.is_err());
    // An idle moment is shorter than the quiet time.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(runtime.try_slot(0).await.is_err());
    send_line(&runtime, &name, "more work").await;
    wait_pane(&runtime, &name, "got: more work").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(runtime.try_slot(0).await.is_err());
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(runtime.room(0).await.unwrap().agents, []);
    until_free_async(async || runtime.try_slot(0).await.ok()).await;

    env.raw_session("bdm-y-1", "y-1", "/other/.beads", &[])
        .await;
    let room = until_free_async(async || {
        let room = runtime.room(0).await.unwrap();
        (room.starting == 0).then_some(room)
    })
    .await;
    assert_eq!((room.used(), room.project_used()), (1, 0));
}

#[tokio::test]
async fn a_reader_session_gets_one_bead_and_only_its_worktree_and_result_directory() {
    // The test reads the files of the start, so no agent has to run.
    let mut env = TestEnv::new(AGENT);
    env.tmux = Tmux::new(env.socket.clone()).with_binary(beadmux_testutil::fake_tmux(
        env.root.parent().expect("base"),
    ));
    // A repository can track all issues.
    std::fs::write(env.workspace.join("issues.jsonl"), "other issues\n").expect("issues");
    git(&env.root, &["init", "-q", "-b", "main"]);
    git(&env.root, &["add", ".beads/issues.jsonl"]);
    env.git_init_at(&env.root);
    let head = git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned();
    let task = beadmux_core::ReadingBrief {
        operation: Uuid::new_v4(),
        head_oid: head.clone(),
        task: beadmux_core::ReadingTask::Bead,
        prompt: "Read this: {path}".to_owned(),
        diff: None,
    };
    let runtime = env.open_with(env.config(), Duration::from_secs(1)).await;
    let refused = runtime
        .start_reading("t.1", &task, options(None, false))
        .await
        .expect_err("a reader without a sandbox");
    assert!(
        matches!(refused, CoreError::ReadingSandbox { .. }),
        "{refused:?}"
    );
    assert!(runtime.sessions().borrow().is_empty());

    let mut config = env.config();
    config.agent.sandbox = true;
    config.agent.sandbox_env = vec!["LINEAR_API_KEY".to_owned(), "MY_KEY".to_owned()];
    config.agent.sandbox_domains = vec!["api.linear.app".to_owned()];
    let runtime = open_sandboxed(&env, config).await;
    assert_eq!(runtime.reading_commit().await.expect("commit"), head);
    let view = runtime
        .start_reading("t.1", &task, options(None, false))
        .await
        .expect("start")
        .view;
    let session = &view.session;
    assert_eq!(session.name, "bdm-read-t_1");
    assert_eq!(
        session.reading.as_ref().map(|reading| reading.operation),
        Some(task.operation)
    );
    assert!(session.is_reading() && !session.is_project());
    let tree = session.worktree.clone().expect("worktree");
    assert_eq!(tree.branch, "");
    assert!(tree.path.join("README.md").exists());
    assert!(!tree.path.join(".beads").exists());
    assert_eq!(git(&tree.path, &["status", "--porcelain"]), "");

    let dir = env.paths.data_dir().join("sessions/bdm-read-t_1");
    let plan = read_json(&dir.join("plan.json"));
    assert_eq!(strings(&plan["pass"]), ["MY_KEY"]);
    let names: Vec<_> = plan["env"]
        .as_array()
        .expect("env")
        .iter()
        .map(|item| item[0].as_str().expect("name").to_owned())
        .collect();
    assert!(
        !names
            .iter()
            .any(|name| name == "BEADS_DIR" || name == "DOLT_ROOT_PATH")
    );
    let argv = strings(&plan["argv"]);
    let prompt = argv.last().expect("prompt");
    let file = env
        .paths
        .session_result_dir(&session.name)
        .join("reading.json");
    assert!(prompt.starts_with("Read this: {path}\n"), "{prompt}");
    assert!(prompt.contains(&path_text(&file)), "{prompt}");
    assert!(prompt.contains(&task.operation.to_string()), "{prompt}");
    assert!(!prompt.contains("Heavy commands"), "{prompt}");
    assert!(argv.iter().any(|arg| arg.starts_with("You read one issue")));

    let settings = read_json(&dir.join("settings.json"));
    let sandbox = &settings["sandbox"];
    let paths = |name: &str| strings(&sandbox["filesystem"][name]);
    assert_eq!(paths("allowWrite"), [path_text(&dir.join("result"))]);
    for hidden in [&env.workspace, &env.root.join(".git")] {
        assert!(paths("denyRead").contains(&path_text(hidden)), "{hidden:?}");
    }
    for path in paths("allowRead") {
        let path = Path::new(&path);
        assert!(!env.workspace.starts_with(path), "{path:?}");
        assert!(!env.root.join(".git").starts_with(path), "{path:?}");
    }
    assert!(strings(&sandbox["network"]["allowedDomains"]).is_empty());

    // A reader does not work on the bead, so a worker can start.
    runtime
        .start_agent_with("t.1", &brief("One"), options(Some(true), false))
        .await
        .expect("a worker next to the reader");

    // A resume has the same limits.
    let pane = env.agent.with_file_name("bdm-read-t_1.pane");
    std::fs::remove_file(pane).expect("end the session");
    std::fs::remove_file(dir.join("settings.json")).expect("remove settings");
    let resumed = runtime
        .resume_agent("bdm-read-t_1", (80, 24), None)
        .await
        .expect("resume");
    assert_eq!(resumed.session.reading, view.session.reading);
    let settings = read_json(&dir.join("settings.json"));
    assert_eq!(
        strings(&settings["sandbox"]["filesystem"]["allowWrite"]),
        [path_text(&dir.join("result"))]
    );
}

/// The checks of a voyage run code of an agent, so the commands get less than
/// the checks of a deliver run. The reviewer gets the diff as a file.
#[tokio::test]
async fn the_sessions_that_check_a_commit_of_a_voyage_cannot_reach_the_workspace() {
    let mut env = TestEnv::new(AGENT);
    env.tmux = Tmux::new(env.socket.clone()).with_binary(beadmux_testutil::fake_tmux(
        env.root.parent().expect("base"),
    ));
    git(&env.root, &["init", "-q", "-b", "main"]);
    env.git_init_at(&env.root);
    let head = git(&env.root, &["rev-parse", "HEAD"]).trim().to_owned();
    let mut config = env.config();
    config.agent.sandbox = true;
    config.agent.sandbox_env = vec!["LINEAR_API_KEY".to_owned(), "MY_KEY".to_owned()];
    let runtime = open_sandboxed(&env, config).await;
    let brief = |voyage| beadmux_core::ChecksBrief {
        run: format!("run-{voyage}"),
        head_oid: head.clone(),
        checks: Vec::new(),
        voyage,
    };
    let filesystem = |name: &str| {
        let dir = env.paths.data_dir().join("sessions").join(name);
        let settings = read_json(&dir.join("settings.json"));
        let paths = settings["sandbox"]["filesystem"].clone();
        (paths, read_json(&dir.join("plan.json")))
    };
    let common = env.root.join(".git");
    for voyage in [false, true] {
        let brief = brief(voyage);
        let started = runtime.start_validation(&brief, options(None, false));
        let session = started.await.expect("start").view.session;
        assert_eq!(session.validation.as_ref().map(|v| v.voyage), Some(voyage));
        let (paths, plan) = filesystem(&session.name);
        let write = strings(&paths["allowWrite"]);
        let opens = |dir: &Path| write.iter().any(|path| Path::new(path).starts_with(dir));
        assert_eq!(opens(&env.workspace), !voyage);
        assert_eq!(opens(&common), !voyage);
        assert!(write.contains(&path_text(&env.paths.session_result_dir(&session.name))));
        let hidden = strings(&paths["denyRead"]).contains(&path_text(&env.workspace));
        assert_eq!(hidden, voyage);
        let has_key = strings(&plan["pass"]).contains(&"LINEAR_API_KEY".to_owned());
        assert_eq!(has_key, !voyage);
        if voyage {
            let prompt = strings(&plan["argv"]).pop().expect("prompt");
            assert!(
                prompt.contains("the change of the voyage run-true"),
                "{prompt}"
            );
        }
    }

    let task = beadmux_core::ReadingBrief {
        operation: Uuid::new_v4(),
        head_oid: head.clone(),
        task: beadmux_core::ReadingTask::Completeness,
        prompt: "Review this".to_owned(),
        diff: Some("the diff\n".to_owned()),
    };
    let started = runtime.start_reading("t.1", &task, options(None, false));
    let session = started.await.expect("start").view.session;
    assert_eq!(session.name, "bdm-verify-t_1");
    let dir = env.paths.session_result_dir(&session.name);
    let change = dir.join("change.diff");
    assert_eq!(
        std::fs::read_to_string(&change).expect("diff"),
        "the diff\n"
    );
    let (paths, plan) = filesystem(&session.name);
    assert_eq!(strings(&paths["allowWrite"]), [path_text(&dir)]);
    let argv = strings(&plan["argv"]);
    let prompt = argv.last().expect("prompt");
    for part in [&change, &dir.join("completeness.json")] {
        assert!(prompt.contains(&path_text(part)), "{prompt}");
    }
    assert!(prompt.contains(&task.operation.to_string()));
    assert!(
        argv.iter()
            .any(|arg| arg.starts_with("You review one change"))
    );
}
