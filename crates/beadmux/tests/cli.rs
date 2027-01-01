//! Tests of the `bdm` binary: the `bdm hook` fast path, and a full CLI flow
//! with a fake `bd`, a fake agent and a private tmux server.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beadmux_core::{AgentSession, Paths, Review, SessionStore, Worktree};

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
const WAIT: Duration = Duration::from_secs(5);

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);

/// Answers `where`, `version`, `show`, `list --id=<ids>` and `update` like
/// `bd`. `@WS@` is the workspace. `list` knows each id that starts with
/// `t-`. `update` writes its arguments to `bd-updates.log`.
const FAKE_BD: &str = r#"#!/bin/sh
case "$1" in
  where) echo '{"path": "@WS@", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  show)
    id="$4"
    printf '[{"id": "%s", "title": "Fake title of %s", "description": "Fake description of %s", "status": "open", "priority": 2, "issue_type": "task", "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z"}]\n' "$id" "$id" "$id"
    ;;
  list)
    ids=''
    for arg in "$@"; do case "$arg" in --id=*) ids="${arg#--id=}" ;; esac; done
    sep=''
    printf '['
    IFS=','
    for id in $ids; do
      case "$id" in t-*) ;; *) continue ;; esac
      printf '%s{"id": "%s", "title": "Fake title of %s", "status": "open", "priority": 2, "issue_type": "task", "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z"}' "$sep" "$id" "$id"
      sep=','
    done
    echo ']'
    ;;
  update) echo "$*" >> "$(dirname "$0")/bd-updates.log" ;;
  *) echo "fake bd: unknown command $1" >&2; exit 1 ;;
esac
"#;

/// Answers `--version`, and `session list` with an empty list. Else writes
/// its arguments and its environment, and echoes input lines. The line
/// `write the result <text>` writes `<text>` to the result file of the
/// session, as a helper session does (ARCHITECTURE 8.20).
const FAKE_AGENT: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Fake Agent)"; exit 0; fi
if [ "$1" = "session" ]; then exit 0; fi
dir="$BDM_DATA_DIR/argv"
mkdir -p "$dir"
env > "$dir/$BDM_SESSION.env"
for arg in "$@"; do printf '%s\0' "$arg"; done > "$dir/$BDM_SESSION.tmp"
mv "$dir/$BDM_SESSION.tmp" "$dir/$BDM_SESSION"
echo "fake agent ready"
while IFS= read -r line; do
  case "$line" in
    "write the result "*)
      printf '%s\n' "${line#write the result }" > "$BDM_DATA_DIR/sessions/$BDM_SESSION/result/result.md" ;;
  esac
  echo "got: $line"
done
"#;

/// Answers `--version`, `auth status`, `pr view <n>` and `pr list`. The
/// tests never run the real `gh`: `bin/gh` comes first on the `PATH` of
/// `bdm`. `pr view <n>` writes its arguments to `bin/gh.log` and prints the
/// file `bin/pr-<n>.json`. Without the file, it fails as `gh` does for an
/// unknown number. `pr list` writes its arguments to `bin/gh-calls.log` and
/// prints `bin/pr-list.json`.
const FAKE_GH: &str = r#"#!/bin/sh
case "$*" in
  --version) echo "gh version 9.9.9 (fake)" ;;
  "auth status") printf 'github.com\n  \342\234\223 Logged in to github.com account test (fake)\n  - Token: gho_****\n' ;;
  "pr view "*)
    echo "$*" >> "$(dirname "$0")/gh.log"
    file="$(dirname "$0")/pr-$3.json"
    if [ -f "$file" ]; then cat "$file"; exit 0; fi
    echo "GraphQL: Could not resolve to a PullRequest with the number of $3. (repository.pullRequest)" >&2
    exit 1
    ;;
  "pr list "*)
    echo "$*" >> "$(dirname "$0")/gh-calls.log"
    cat "$(dirname "$0")/pr-list.json"
    ;;
  *) echo "fake gh: unknown command $*" >&2; exit 1 ;;
esac
"#;

/// Fails each `list` with the message of the file `bd-error`. Else it is the
/// program `bd-real`.
const FAILING_BD: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
if [ "$1" = list ]; then cat "$dir/bd-error" >&2; exit 1; fi
exec "$dir/bd-real" "$@"
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    project: PathBuf,
    socket: String,
}

impl Fixture {
    /// A project with a private tmux server.
    fn new() -> Self {
        let fx = Self::without_server();
        // A server without the configuration of the user. The binary then
        // connects to it and does not start its own server.
        let status = tmux(&fx.socket)
            .args([
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "keep",
                "sleep",
                "600",
            ])
            .status()
            .expect("start tmux");
        assert!(status.success());
        fx
    }

    /// A project for the commands that fail before they start a session.
    fn without_server() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        let project = base.join("project");
        let workspace = project.join(".beads");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let bd = FAKE_BD.replace("@WS@", &workspace.display().to_string());
        write_script(&base.join("bd"), &bd);
        write_script(&base.join("agent.sh"), FAKE_AGENT);
        std::fs::create_dir_all(base.join("bin")).expect("bin dir");
        write_script(&base.join("bin/gh"), FAKE_GH);
        beadmux_testutil::fake_bwrap(&base.join("bin"));
        std::fs::create_dir_all(base.join("config")).expect("config dir");
        let agent = base.join("agent.sh");
        let config: String = ["claude", "codex", "opencode"]
            .iter()
            .map(|id| format!("[agents.{id}]\ncommand = \"{}\"\n", agent.display()))
            .collect();
        std::fs::write(base.join("config/config.toml"), config).expect("config file");
        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let socket = format!("bdm-test-{}-cli-{n}", std::process::id());
        Self {
            _dir: dir,
            base,
            project,
            socket,
        }
    }

    /// The `PATH` of the test with the fake programs first.
    fn path(&self) -> std::ffi::OsString {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        std::env::join_paths(paths).expect("PATH")
    }

    /// The command of [`Fixture::bdm`]. The fake `gh` comes first on its
    /// `PATH`.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BDM);
        command
            .env("PATH", self.path())
            .arg("--bd")
            .arg(self.base.join("bd"))
            .args(["--socket", &self.socket, "-C"])
            .arg(&self.project)
            .args(args)
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .stdin(Stdio::null());
        command
    }

    fn bdm(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run bdm")
    }

    /// Runs `bdm` with `input` on stdin.
    fn bdm_with_input(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run bdm");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write stdin");
        child.wait_with_output().expect("wait for bdm")
    }

    fn bdm_ok(&self, args: &[&str]) -> String {
        let output = self.bdm(args);
        assert!(
            output.status.success(),
            "bdm {args:?}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    }

    /// The names of the environment variables of the agent of `session`.
    /// Call it after [`Fixture::argv`].
    fn env_names(&self, session: &str) -> Vec<String> {
        let path = self.base.join("data/argv").join(format!("{session}.env"));
        let text = std::fs::read_to_string(path).expect("env file");
        text.lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name.to_owned()))
            .filter(|name| !name.is_empty())
            .collect()
    }

    fn ls_json(&self) -> serde_json::Value {
        serde_json::from_str(&self.bdm_ok(&["ls", "--json"])).expect("ls json")
    }

    fn argv(&self, session: &str) -> Vec<String> {
        let path = self.base.join("data/argv").join(session);
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(bytes) = std::fs::read(&path) {
                return String::from_utf8_lossy(&bytes)
                    .split_terminator('\0')
                    .map(str::to_owned)
                    .collect();
            }
            assert!(Instant::now() < deadline, "no argv file");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = tmux(&self.socket)
            .arg("kill-server")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Some(path) = socket_path(&self.socket) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// tmux keeps its socket file after `kill-server`.
fn socket_path(socket: &str) -> Option<PathBuf> {
    let output = Command::new("id").arg("-u").output().ok()?;
    let uid = String::from_utf8(output.stdout).ok()?;
    let dir = std::env::var_os("TMUX_TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    Some(dir.join(format!("tmux-{}", uid.trim())).join(socket))
}

fn tmux(socket: &str) -> Command {
    let mut command = Command::new("tmux");
    command
        .args(["-L", socket])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    command
}

fn write_script(path: &Path, body: &str) {
    beadmux_testutil::write_executable(path, body);
}

fn run_hook(data: &Path, session: Option<&str>, args: &[&str], input: &str) -> Output {
    let mut command = Command::new(BDM);
    command
        .arg("hook")
        .args(args)
        .env("BDM_DATA_DIR", data)
        .env("BDM_CONFIG_DIR", data.join("config"))
        .env_remove("BDM_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(session) = session {
        command.env("BDM_SESSION", session);
    }
    let mut child = command.spawn().expect("run bdm hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for bdm hook")
}

#[test]
fn hook_writes_a_record_and_exits_with_zero() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let input = r#"{"hook_event_name": "Notification", "session_id": "abc", "notification_type": "permission_prompt"}"#;
    let started = Instant::now();
    let output = run_hook(
        dir.path(),
        Some("bdm-x_1"),
        &["--event", "Notification", "--status", "waiting"],
        input,
    );
    let elapsed = started.elapsed();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("hooks/bdm-x_1.json")).expect("hook record"),
    )
    .expect("json record");
    assert_eq!(record["status"], "waiting");
    assert_eq!(record["event"], "Notification");
    assert_eq!(record["agent_session_id"], "abc");
    // The limit is 50 ms for a release build. A debug build under test load
    // is slower, so this check only catches a hook that loads too much.
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}

#[test]
fn hook_exits_with_zero_without_a_session_or_with_bad_input() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let output = run_hook(dir.path(), None, &["--status", "idle"], "{}");
    assert!(output.status.success());
    assert!(!dir.path().join("hooks").exists());

    let output = run_hook(dir.path(), Some("bdm-x_1"), &["--bogus"], "not json");
    assert!(output.status.success());

    let output = run_hook(
        Path::new("/dev/null/bdm"),
        Some("bdm-x_1"),
        &["--status", "idle"],
        "{}",
    );
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
}

#[test]
fn cli_flow_with_fake_bd_and_fake_agent() {
    let fx = Fixture::new();

    let doctor = fx.bdm_ok(&["doctor"]);
    assert!(doctor.contains("ok       9.9.9 (Fake Agent)"), "{doctor}");
    assert!(
        doctor.contains("ok       gh version 9.9.9 (fake)"),
        "{doctor}"
    );
    assert!(
        doctor.contains("ok       Logged in to github.com account test (fake)"),
        "{doctor}"
    );
    assert!(!doctor.contains("gho_"), "{doctor}");
    assert!(doctor.contains("project files   locked   "), "{doctor}");
    assert!(
        doctor.contains(&fx.project.display().to_string()),
        "{doctor}"
    );

    let started = fx.bdm_ok(&["start", "t-1.2", "--size", "100x30"]);
    assert!(
        started.contains("Started agent session bdm-t-1_2 on bead t-1.2 with claude (100x30)."),
        "{started}"
    );
    let argv = fx.argv("bdm-t-1_2");
    assert_eq!(argv[0], "--session-id");
    let prompt = argv.last().expect("prompt");
    assert!(prompt.contains("Fake title of t-1.2"), "{prompt}");
    assert!(prompt.contains("bdm claimed the bead for you."), "{prompt}");
    assert!(
        prompt.contains("## Description\n\nFake description of t-1.2"),
        "{prompt}"
    );
    let updates = std::fs::read_to_string(fx.base.join("bd-updates.log")).expect("claim log");
    assert_eq!(updates, "update --claim -- t-1.2\n");
    let refused = fx.bdm(&["start", "t-1.2"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .starts_with("bdm: bead t-1.2 has a running agent session")
    );

    // The agent runs `bdm hook`. Simulate it.
    let output = run_hook(
        &fx.base.join("data"),
        Some("bdm-t-1_2"),
        &["--event", "Notification", "--status", "waiting"],
        "{}",
    );
    assert!(output.status.success());
    let sessions = fx.ls_json();
    assert_eq!(sessions[0]["session"], "bdm-t-1_2");
    assert_eq!(sessions[0]["status"], "waiting");
    let table = fx.bdm_ok(&["ls"]);
    assert!(
        table
            .lines()
            .nth(1)
            .is_some_and(|line| line.contains("Waiting")),
        "{table}"
    );

    fx.bdm_ok(&["stop", "t-1.2"]);
    assert_eq!(fx.ls_json()[0]["status"], "exited");

    std::fs::remove_file(fx.base.join("data/argv/bdm-t-1_2")).expect("remove argv");
    let resumed = fx.bdm_ok(&["resume", "t-1.2", "--size", "100x30"]);
    assert!(
        resumed.contains("Resumed agent session bdm-t-1_2"),
        "{resumed}"
    );
    assert_eq!(fx.argv("bdm-t-1_2")[0], "--resume");
    assert!(fx.ls_json()[0]["resumed_at"].is_string());

    let missing = fx.bdm(&["attach", "nothing"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("no agent session for nothing"));

    fx.bdm_ok(&["stop", "bdm-t-1_2"]);
    assert_eq!(fx.ls_json()[0]["status"], "exited");

    // A project session: the project root, no bead, no prompt.
    let started = fx.bdm_ok(&[
        "start",
        "--project",
        "--model",
        "model-a",
        "--effort",
        "low",
        "--size",
        "100x30",
    ]);
    let expected = format!(
        "Started project session bdm-root-project with claude in {} (100x30).",
        fx.project.display()
    );
    assert!(started.contains(&expected), "{started}");
    let argv = fx.argv("bdm-root-project");
    assert_eq!(argv[0], "--session-id");
    assert_eq!(
        argv[argv.len() - 6..],
        [
            "--permission-mode",
            "default",
            "--model",
            "model-a",
            "--effort",
            "low"
        ]
    );
    let sessions = fx.ls_json();
    assert_eq!(sessions[1]["session"], "bdm-root-project");
    assert_eq!(sessions[1]["bead_id"], serde_json::Value::Null);
    let refused = fx.bdm(&["start", "--project"]);
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .starts_with("bdm: the project root has a running agent session (bdm-root-project)")
    );
    let stopped = fx.bdm_ok(&["stop", "bdm-root-project"]);
    assert!(
        stopped.contains("Stopped agent session bdm-root-project in the project root."),
        "{stopped}"
    );

    // An exited session without a worktree loses only its record.
    let removed = fx.bdm_ok(&["rm", "bdm-root-project", "--delete-branch", "--yes"]);
    assert!(
        removed.contains("Branch: none (--delete-branch has no effect)"),
        "{removed}"
    );
    assert!(
        removed.contains("Removed the record of bdm-root-project."),
        "{removed}"
    );
    let sessions = fx.ls_json();
    assert_eq!(sessions.as_array().map(Vec::len), Some(1), "{sessions}");
    assert_eq!(sessions[0]["session"], "bdm-t-1_2");
}

#[test]
fn the_hook_of_a_locked_session_refuses_an_edit_in_the_project_root() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let args = [
        "--status",
        "running",
        "--edit-tool",
        "Write",
        "--locked-root",
        "/repo",
        "--writable",
        "/repo/.bdm",
    ];
    let input = |path: &str| {
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Write",
            "tool_input": { "file_path": path },
        })
        .to_string()
    };
    let run = |path| run_hook(dir.path(), Some("bdm-root-x"), &args, &input(path));
    let refused = run("/repo/src/main.rs");
    assert_eq!(refused.status.code(), Some(0));
    let answer = one_json_object(&refused);
    let output = &answer["hookSpecificOutput"];
    assert_eq!(output["permissionDecision"], "deny", "{answer}");
    let reason = output["permissionDecisionReason"].as_str();
    assert!(reason.is_some_and(|text| text.contains("bdm start <bead id>")));
    assert!(run("/repo/.bdm/worktrees/x/main.rs").stdout.is_empty());
}

#[test]
fn an_agent_session_cannot_unlock_and_a_pull_needs_a_tui() {
    let fx = Fixture::new();
    fx.bdm_ok(&["start", "--project"]);
    let name = "bdm-root-project";
    let locked = || fx.ls_json()[0]["project_files"].clone();
    assert_eq!(locked(), "locked");
    for args in [
        &["start", "--project", "--unlock"][..],
        &["resume", name, "--unlock"],
    ] {
        let refused = bdm_from(&fx, name, args);
        assert_eq!(refused.status.code(), Some(1));
        let error = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert!(error.contains("only the operator"), "{error}");
    }
    assert_eq!(locked(), "locked");
    git(&fx.project, &["init", "-q", "-b", "main"]);
    git(
        &fx.project,
        &["commit", "-q", "--allow-empty", "-m", "init"],
    );
    git(&fx.project, &["branch", "up"]);
    git(&fx.project, &["branch", "-q", "--set-upstream-to=up"]);
    let pull = bdm_from(&fx, name, &["pull-root"]);
    assert_eq!(pull.status.code(), Some(1));
    let error = String::from_utf8_lossy(&pull.stderr).into_owned();
    assert!(error.contains("no TUI"), "{error}");

    let resumed = fx.bdm_ok(&["resume", name, "--unlock"]);
    assert!(resumed.contains("unlocked"), "{resumed}");
    assert_eq!(locked(), "unlocked");
}

#[test]
fn start_takes_the_agent_from_the_command_line() {
    let fx = Fixture::new();

    // OpenCode has no sandbox, so a bead start needs --no-sandbox. The check
    // comes before the claim.
    let refused = fx.bdm(&["start", "t-1.3", "--agent", "opencode"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .starts_with("bdm: the OpenCode agent has no sandbox"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    // The Codex sandbox refuses the sandbox modes of Codex and its network
    // proxy.
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");
    for (setting, expected) in [
        (
            "permission_mode = \"danger-full-access\"",
            "bdm: agents.codex.permission_mode = \"danger-full-access\" turns off",
        ),
        (
            "args = [\"--enable\", \"network_proxy\"]",
            "bdm: agents.codex.args = \"network_proxy\" turns off",
        ),
        (
            "args = [\"-c\", \"features.network_proxy=true\"]",
            "bdm: agents.codex.args = \"features.network_proxy=true\" turns off",
        ),
    ] {
        let refused_config =
            config.replace("[agents.codex]\n", &format!("[agents.codex]\n{setting}\n"));
        std::fs::write(&config_file, refused_config).expect("config file");
        let refused = fx.bdm(&["start", "t-1.3", "--agent", "codex"]);
        assert_eq!(refused.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&refused.stderr).starts_with(expected),
            "{}",
            String::from_utf8_lossy(&refused.stderr)
        );
    }
    std::fs::write(&config_file, config).expect("config file");
    assert!(!fx.base.join("bd-updates.log").exists());

    let started = fx.bdm_ok(&[
        "start",
        "t-1.3",
        "--agent",
        "codex",
        "--model",
        "model-a",
        "--effort",
        "high",
        "--size",
        "100x30",
        "--no-sandbox",
    ]);
    assert!(
        started.contains("Started agent session bdm-t-1_3 on bead t-1.3 with codex (100x30)."),
        "{started}"
    );
    let argv = fx.argv("bdm-t-1_3");
    assert_eq!(argv[0], "-c");
    assert!(argv[1].starts_with("developer_instructions=\""), "{argv:?}");
    let effort = "model_reasoning_effort=\"high\"".to_owned();
    let model_and_effort = ["--model", "model-a", "-c", &effort];
    let has_both = |argv: &[String]| argv.windows(4).any(|args| args == model_and_effort);
    assert!(has_both(&argv), "{argv:?}");
    assert_eq!(argv[argv.len() - 2], "--");
    assert!(argv[argv.len() - 1].contains("Fake title of t-1.3"));
    let sessions = fx.ls_json();
    assert_eq!(sessions[0]["agent"], "codex");
    assert_eq!(sessions[0]["agent_session_id"], serde_json::Value::Null);
    fx.bdm_ok(&["stop", "t-1.3"]);
    std::fs::remove_file(fx.base.join("data/argv/bdm-t-1_3")).expect("remove argv");
    fx.bdm_ok(&["resume", "t-1.3", "--size", "100x30", "--no-sandbox"]);
    let argv = fx.argv("bdm-t-1_3");
    assert_eq!(argv[..2], ["resume", "--last"]);
    assert!(has_both(&argv), "{argv:?}");
    fx.bdm_ok(&["stop", "t-1.3"]);

    let started = fx.bdm_ok(&[
        "start",
        "--project",
        "--agent",
        "opencode",
        "--size",
        "100x30",
    ]);
    let expected = format!(
        "Started project session bdm-root-project with opencode in {} (100x30).",
        fx.project.display()
    );
    assert!(started.contains(&expected), "{started}");
    // A project session has no prompt, and OpenCode has no permission flag.
    assert!(fx.argv("bdm-root-project").is_empty());
    fx.bdm_ok(&["stop", "bdm-root-project"]);
    // OpenCode makes a session only for a prompt, so the list has none.
    let refused = fx.bdm(&["resume", "bdm-root-project"]);
    assert_eq!(refused.status.code(), Some(1));
    let expected = format!(
        "bdm: cannot find the OpenCode session of bdm-root-project, so bdm-root-project \
         cannot resume: the session list has no new session in {}",
        fx.project.display()
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).starts_with(&expected),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    let unknown = fx.bdm(&["start", "t-1.4", "--agent", "nope"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("unknown agent \"nope\""),
        "{}",
        String::from_utf8_lossy(&unknown.stderr)
    );
}

#[test]
fn start_refuses_a_model_that_is_empty_or_a_flag() {
    let fx = Fixture::without_server();
    let refused = |args: &[&str], given: &str| {
        let output = fx.bdm(&[&["start"], args].concat());
        assert!(!output.status.success(), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("bdm: {given} is not valid: a model cannot be empty or start with -\n")
        );
    };
    refused(&["t-1.2", "--model", ""], "the model \"\"");
    refused(&["--next", "--model=-x"], "the model \"-x\"");
    refused(&["--project", "--model=--yolo"], "the model \"--yolo\"");

    // Without the option, the setting applies.
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");
    let config = config.replace("[agents.claude]\n", "[agents.claude]\nmodel = \"-x\"\n");
    std::fs::write(&config_file, config).expect("config file");
    refused(&["t-1.2"], "agents.claude.model = \"-x\"");
    refused(&["--project"], "agents.claude.model = \"-x\"");

    // The checks come before the claim and before the start takes a name.
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/projects").exists());
    assert!(!fx.base.join("data/sessions").exists());
}

#[test]
fn start_refuses_an_effort_that_the_agent_does_not_have() {
    let fx = Fixture::without_server();
    let refused = |args: &[&str], expected: &str| {
        let output = fx.bdm(&[&["start"], args].concat());
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("bdm: {expected}\n")
        );
    };
    let claude = "is not valid: the Claude Code agent has the effort levels \
                  low, medium, high, xhigh, max";
    let huge = format!("the effort \"huge\" {claude}");
    refused(&["t-1.2", "--effort", "huge"], &huge);
    refused(&["--next", "--effort", "huge"], &huge);
    refused(&["--project", "--effort", "huge"], &huge);
    refused(
        &["--project", "--effort", "high", "--agent", "opencode"],
        "the effort \"high\" is not valid: the OpenCode agent has no effort levels",
    );

    // Without the option, the setting applies.
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");
    let config = config.replace("[agents.claude]\n", "[agents.claude]\neffort = \"big\"\n");
    std::fs::write(&config_file, config).expect("config file");
    let big = format!("agents.claude.effort = \"big\" {claude}");
    refused(&["t-1.2"], &big);
    refused(&["--project"], &big);

    // The checks come before the claim and before the start takes a name.
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/projects").exists());
    assert!(!fx.base.join("data/sessions").exists());
}

/// Writes its arguments to `bd-calls.log`. `ready` gives the file
/// `ready.json`. All other commands go to the program `bd-real`.
const READY_BD: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
echo "$*" >> "$dir/bd-calls.log"
if [ "$1" = ready ]; then exec cat "$dir/ready.json"; fi
exec "$dir/bd-real" "$@"
"#;

/// A project with ready beads and the `tmux` of
/// [`beadmux_testutil::fake_tmux`], so the starts also work in a sandbox
/// without Unix sockets.
fn ready_fixture() -> Fixture {
    let fx = Fixture::without_server();
    beadmux_testutil::fake_tmux(&fx.base.join("bin"));
    std::fs::rename(fx.base.join("bd"), fx.base.join("bd-real")).expect("rename bd");
    write_script(&fx.base.join("bd"), READY_BD);
    let bead = |id: &str, kind: &str, assignee: Option<&str>| {
        serde_json::json!({
            "id": id, "title": format!("Title of {id}"), "status": "open", "priority": 2,
            "issue_type": kind, "assignee": assignee,
            "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z",
        })
    };
    let ready = serde_json::json!([
        bead("t-1", "epic", None),
        bead("t-1.1", "task", Some("alice")),
        bead("t-1.2", "task", None),
        bead("t-1.3", "bug", None),
    ]);
    std::fs::write(fx.base.join("ready.json"), ready.to_string()).expect("ready file");
    fx
}

/// The ready beads exist here, so only the order of the checks gives these
/// errors.
#[test]
fn start_checks_the_agent_before_it_selects_or_claims_a_bead() {
    let fx = ready_fixture();
    let refused = |args: &[&str], expected: &str| {
        for target in ["--next", "t-1.2", "--project"] {
            refused_start(&fx, &[&[target], args].concat(), expected);
        }
    };
    let model = "is not valid: a model cannot be empty or start with -\n";
    let effort = "is not valid: the Claude Code agent has the effort levels \
                  low, medium, high, xhigh, max\n";
    refused(&["--model=-x"], &format!("bdm: the model \"-x\" {model}"));
    refused(&["--model", ""], &format!("bdm: the model \"\" {model}"));
    let huge = format!("bdm: the effort \"huge\" {effort}");
    refused(&["--effort", "huge"], &huge);
    refused_start(&fx, &["--next", "--effort", "huge", "--json"], &huge);
    refused_start(&fx, &["--next", "--effort", "huge", "--preview"], &huge);
    refused(
        &["--effort", "high", "--agent", "opencode"],
        "bdm: the effort \"high\" is not valid: the OpenCode agent has no effort levels\n",
    );
    refused(&["--agent", "nope"], "bdm: unknown agent \"nope\"");

    // Without the option, the setting applies.
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");
    let set = |line: &str| {
        let config = config.replace("[agents.claude]\n", &format!("[agents.claude]\n{line}\n"));
        std::fs::write(&config_file, config).expect("config file");
    };
    set("model = \"-x\"");
    refused(&[], &format!("bdm: agents.claude.model = \"-x\" {model}"));
    set("effort = \"big\"");
    refused(
        &[],
        &format!("bdm: agents.claude.effort = \"big\" {effort}"),
    );
    // The sandbox needs the permission checks of the agent.
    set("permission_mode = \"bypassPermissions\"");
    let sandbox = "bdm: agents.claude.permission_mode = \"bypassPermissions\" turns off or \
                   widens the sandbox of the agent. ";
    for target in ["--next", "t-1.2"] {
        refused_start(&fx, &[target], sandbox);
    }

    let calls = std::fs::read_to_string(fx.base.join("bd-calls.log")).expect("bd calls");
    let other: Vec<&str> = calls
        .lines()
        .filter(|call| !call.starts_with("where") && !call.starts_with("version"))
        .collect();
    assert!(other.is_empty(), "{other:?}");
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/projects").exists());
    assert!(!fx.base.join("data/sessions").exists());
    assert!(!fx.base.join("bin/starts").exists());
}

#[test]
fn start_next_takes_the_first_free_bead() {
    let fx = ready_fixture();
    let valid = ["--model", "opus", "--effort", "high"];
    let common = ["--no-worktree", "--no-sandbox", "--size", "100x30"];
    let next =
        |args: &[&str]| fx.bdm_ok(&[&["start", "--next"], &valid[..], &common, args].concat());

    let shown = next(&["--preview"]);
    assert!(shown.contains("Bead: t-1.2 Title of t-1.2\n"), "{shown}");
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("bin/starts").exists());

    // The second start skips the bead with the live agent.
    for (id, name) in [("t-1.2", "bdm-t-1_2"), ("t-1.3", "bdm-t-1_3")] {
        let started = next(&[]);
        let line = format!("Next ready bead: {id} Title of {id}\n");
        assert!(started.starts_with(&line), "{started}");
        let line = format!("Started agent session {name} on bead {id} with claude (100x30).\n");
        assert!(started.contains(&line), "{started}");
    }
    let starts = std::fs::read_to_string(fx.base.join("bin/starts")).expect("starts");
    assert_eq!(starts, "bdm-t-1_2\nbdm-t-1_3\n");
    let updates = std::fs::read_to_string(fx.base.join("bd-updates.log")).expect("updates");
    let claims: Vec<&str> = updates.lines().filter(|l| l.contains("--claim")).collect();
    assert_eq!(claims.len(), 2, "{updates}");
    assert!(
        claims[0].contains("t-1.2") && claims[1].contains("t-1.3"),
        "{updates}"
    );

    let refused = "bdm: no ready bead to start: each ready bead is an epic, has an assignee \
                   or has a live agent session\n";
    refused_start(&fx, &["--next"], refused);
}

/// Adds text to the global configuration file of the fixture.
fn add_config(fx: &Fixture, text: &str) {
    let file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&file).expect("config file");
    std::fs::write(&file, format!("{config}{text}")).expect("config file");
}

/// These errors come before the check for tmux.
#[test]
fn start_refuses_a_profile_that_the_project_cannot_use() {
    let fx = Fixture::without_server();
    add_config(
        &fx,
        "[routing.profiles]\n\
         deep = { agent = \"codex\", model = \"model-a\", effort = \"high\" }\n\
         quick = { agent = \"codex\", model = \"model-b\", effort = \"low\" }\n\
         open = { agent = \"codex\", model = \"m\", effort = \"low\", sandbox = false }\n",
    );
    let unknown = "bdm: unknown profile \"nope\": the profiles are deep, quick\n";
    for target in ["t-1.2", "--next", "--project"] {
        refused_start(&fx, &[target, "--profile", "nope"], unknown);
    }
    refused_start(
        &fx,
        &["t-1.2", "--profile", "open"],
        "bdm: the profile \"open\" in the global configuration file is not valid: \
         a profile has only the fields agent, model and effort",
    );

    // A project file adds and changes nothing. It only restricts.
    let project = "[routing]\nallowed_profiles = [\"quick\", \"own\"]\n\
                   [routing.profiles]\n\
                   own = { agent = \"codex\", model = \"m\", effort = \"low\" }\n";
    std::fs::write(fx.project.join(".bdm.toml"), project).expect("project file");
    refused_start(
        &fx,
        &["t-1.2", "--profile", "own"],
        "bdm: unknown profile \"own\": the profiles are quick\n",
    );
    refused_start(
        &fx,
        &["t-1.2", "--profile", "deep"],
        "bdm: routing.allowed_profiles in the .bdm.toml of the project does not permit the \
         profile \"deep\": the profiles are quick\n",
    );

    let conflict = fx.bdm(&["start", "t-1.2", "--profile", "quick", "--effort", "low"]);
    assert_eq!(conflict.status.code(), Some(2));
    let error = String::from_utf8_lossy(&conflict.stderr).into_owned();
    assert!(error.contains("cannot be used with"), "{error}");

    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/sessions").exists());
}

#[test]
fn start_with_a_profile_gives_its_values_to_the_agent() {
    let fx = Fixture::new();
    // The model list of Codex, then the usual fake agent.
    let codex = fx.base.join("codex.sh");
    let script = "#!/bin/sh\n\
                  dir=\"$(dirname \"$0\")\"\n\
                  if [ \"$1\" = debug ]; then exec cat \"$dir/models.json\"; fi\n\
                  exec \"$dir/agent.sh\" \"$@\"\n";
    write_script(&codex, script);
    let models = r#"{"models": [
        {"slug": "model-a", "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]},
        {"slug": "model-b", "supported_reasoning_levels": [{"effort": "low"}, {"effort": "extra"}]}
    ]}"#;
    let models_file = fx.base.join("models.json");
    std::fs::write(&models_file, models).expect("model list");
    // The settings of the agent differ from the profiles.
    let config = format!(
        "[agents.codex]\ncommand = \"{}\"\nmodel = \"setting\"\neffort = \"medium\"\n\
         [routing.profiles]\n\
         deep = {{ agent = \"codex\", model = \"model-a\", effort = \"high\" }}\n\
         quick = {{ agent = \"codex\", model = \"model-b\", effort = \"extra\" }}\n\
         wrong = {{ agent = \"codex\", model = \"model-b\", effort = \"high\" }}\n\
         gone = {{ agent = \"nope\", model = \"model-b\", effort = \"high\" }}\n",
        codex.display()
    );
    std::fs::write(fx.base.join("config/config.toml"), config).expect("config file");
    let has = |argv: &[String], model: &str, level: &str| {
        let effort = format!("model_reasoning_effort=\"{level}\"");
        let expected = ["--model", model, "-c", effort.as_str()];
        assert!(argv.windows(4).any(|args| args == expected), "{argv:?}");
        assert_eq!(argv.iter().filter(|arg| *arg == "--model").count(), 1);
    };
    let common = ["--size", "100x30", "--no-sandbox"];

    // These errors come before the claim.
    let wrong = "bdm: the profile \"wrong\" (agent codex, model model-b, effort high) is not \
                 supported: the model does not have the effort level\n";
    refused_start(&fx, &["t-1.2", "--profile", "wrong"], wrong);
    let gone = "bdm: cannot use the profile \"gone\": unknown agent \"nope\"";
    refused_start(&fx, &["t-1.2", "--profile", "gone"], gone);
    assert!(!fx.base.join("bd-updates.log").exists());

    let deep = [&["start", "t-1.2", "--profile", "deep"], &common[..]].concat();
    let started = fx.bdm_ok(&deep);
    assert!(
        started.starts_with("Profile deep: agent codex, model model-a, effort high\n"),
        "{started}"
    );
    has(&fx.argv("bdm-t-1_2"), "model-a", "high");

    // With --json, stdout has only the session.
    let quick = ["start", "t-1.3", "--profile", "quick", "--json"];
    let output = fx.bdm(&[&quick, &common[..]].concat());
    assert!(output.status.success(), "{output:?}");
    assert_eq!(one_json_object(&output)["agent"], "codex");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let line = "Profile quick: agent codex, model model-b, effort extra\n";
    assert!(stderr.starts_with(line), "{stderr}");
    has(&fx.argv("bdm-t-1_3"), "model-b", "extra");

    // A resume gives the values of the start, not the new profile.
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");
    let config = config.replace("\"model-a\"", "\"model-c\"");
    std::fs::write(&config_file, config).expect("config file");
    fx.bdm_ok(&["stop", "t-1.2"]);
    std::fs::remove_file(fx.base.join("data/argv/bdm-t-1_2")).expect("remove argv");
    fx.bdm_ok(&[&["resume", "t-1.2"], &common[..]].concat());
    has(&fx.argv("bdm-t-1_2"), "model-a", "high");

    // Without a model list, the start continues with a warning.
    std::fs::remove_file(&models_file).expect("remove the model list");
    let args = ["start", "t-1.4", "--profile", "deep"];
    let output = fx.bdm(&[&args, &common[..]].concat());
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let warning = "warning: bdm could not check the profile deep: the agent CLI gave no model \
                   list (exit status 1)";
    assert!(stderr.contains(warning), "{stderr}");
    has(&fx.argv("bdm-t-1_4"), "model-c", "high");

    // A start without a profile uses the settings, also when the project
    // permits no profile.
    let project = "[routing]\nallowed_profiles = []\n";
    std::fs::write(fx.project.join(".bdm.toml"), project).expect("project file");
    let started = fx.bdm_ok(&[&["start", "t-1.5", "--agent", "codex"], &common[..]].concat());
    assert!(!started.contains("Profile"), "{started}");
    has(&fx.argv("bdm-t-1_5"), "setting", "medium");
}

/// Stores limits of Codex: one weekly window with this used part, read now.
fn store_codex_limits(fx: &Fixture, used: f64) {
    let time = |minutes| {
        let time = chrono::Utc::now() + chrono::TimeDelta::minutes(minutes);
        time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    };
    let record = serde_json::json!({
        "format": 1,
        "checked_at": time(0),
        "problem": null,
        "sample": {
            "observed_at": time(0),
            "ordinary_usage_allowed": true,
            "limits": [{
                "id": "codex",
                "name": "codex",
                "reached": false,
                "windows": [{
                    "kind": "seven_day",
                    "observed_at": time(0),
                    "used_percent": used,
                    "duration_minutes": 10080,
                    "resets_at": time(600),
                }],
            }],
        },
    });
    let dir = fx.base.join("data/capacity");
    std::fs::create_dir_all(&dir).expect("capacity directory");
    std::fs::write(dir.join("codex.json"), record.to_string()).expect("stored limits");
}

/// The answer of `bdm recommend --json --cached` for the type `fix`.
fn recommended(fx: &Fixture, args: &[&str]) -> serde_json::Value {
    let common = ["recommend", "--json", "--cached", "--type", "fix"];
    let output = fx.bdm(&[&common, args].concat());
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    one_json_object(&output)
}

/// A model list for Codex, and lists of profiles for the type `fix`.
fn recommend_fixture() -> Fixture {
    let fx = Fixture::without_server();
    let codex = fx.base.join("codex.sh");
    let models = r#"{"models": [
        {"slug": "model-b", "supported_reasoning_levels": [{"effort": "low"}]}
    ]}"#;
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = debug ]; then echo '{models}'; exit; fi\n\
         echo \"$@\" >> \"$(dirname \"$0\")/codex-ran\"\nexit 3\n"
    );
    write_script(&codex, &script);
    let config = format!(
        "[agents.codex]\ncommand = \"{}\"\n\
         [routing.profiles]\n\
         deep = {{ agent = \"claude\", model = \"model-a\", effort = \"high\" }}\n\
         quick = {{ agent = \"codex\", model = \"model-b\", effort = \"low\" }}\n\
         wrong = {{ agent = \"codex\", model = \"model-b\", effort = \"high\" }}\n\
         [routing.preferred]\nfix = [\"wrong\", \"quick\"]\n\
         [routing.preferred_by_complexity.fix]\ncomplex = [\"deep\"]\n",
        codex.display()
    );
    std::fs::write(fx.base.join("config/config.toml"), config).expect("config file");
    fx
}

#[test]
fn recommend_gives_a_profile_or_a_hold_and_starts_nothing() {
    let fx = recommend_fixture();
    store_codex_limits(&fx, 40.0);
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");

    let routine = recommended(&fx, &["--complexity", "routine"]);
    assert_eq!(
        (&routine["version"], &routine["mode"], &routine["list"]),
        (&1.into(), &"off".into(), &"type".into())
    );
    assert_eq!(routine["status"], "recommended");
    let choice = &routine["choice"];
    let triple = ["profile", "agent", "model", "effort"].map(|key| choice[key].as_str());
    let expected = ["quick", "codex", "model-b", "low"].map(Some);
    assert_eq!(triple, expected);
    let wrong = &routine["rejected"][0]["reasons"][0];
    assert_eq!(wrong["code"], "unsupported");
    assert_eq!(wrong["detail"], "effort_not_of_model");

    // The other complexity has only a profile without limits.
    let complex = recommended(&fx, &["--complexity", "complex"]);
    assert_eq!(
        (&complex["status"], &complex["list"]),
        (&"hold".into(), &"complexity".into())
    );
    let reason = &complex["rejected"][0]["reasons"][0];
    assert_eq!(
        (&reason["code"], &reason["detail"]),
        (&"no_sample".into(), &"no_data".into())
    );
    // The text has the same reasons.
    let args = [
        "recommend",
        "--cached",
        "--type",
        "fix",
        "--complexity",
        "complex",
    ];
    let text = fx.bdm_ok(&args);
    for reason in [&complex["reason"], &reason["reason"]] {
        assert!(text.contains(reason.as_str().expect("a text")), "{text}");
    }

    // A pin wins, with a warning.
    let pinned = recommended(&fx, &["--complexity", "routine", "--profile", "deep"]);
    assert_eq!(
        (&pinned["status"], &pinned["choice"]["profile"]),
        (&"pinned".into(), &"deep".into())
    );
    assert_eq!(pinned["choice"]["warnings"][0]["code"], "no_sample");

    // Without --cached, bdm asks Codex, and a failure holds.
    assert!(!fx.base.join("codex-ran").exists());
    std::fs::remove_file(fx.base.join("data/capacity/codex.json")).expect("remove the limits");
    let args = [
        "recommend",
        "--type",
        "fix",
        "--complexity",
        "routine",
        "--json",
    ];
    let asked = one_json_object(&fx.bdm(&args));
    assert_eq!(asked["status"], "hold");
    assert_eq!(asked["rejected"][1]["reasons"][0]["detail"], "tool_error");
    let ran = std::fs::read_to_string(fx.base.join("codex-ran")).expect("the question");
    assert_eq!(ran.lines().count(), 1, "{ran}");
    assert!(ran.starts_with("app-server"), "{ran}");

    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/sessions").exists());
    assert_eq!(
        std::fs::read_to_string(&config_file).expect("config file"),
        config
    );
}

#[test]
fn recommend_keeps_the_restriction_of_the_project_and_refuses_wrong_arguments() {
    let fx = recommend_fixture();
    store_codex_limits(&fx, 40.0);
    let project = "[routing]\nallowed_profiles = [\"deep\"]\n";
    std::fs::write(fx.project.join(".bdm.toml"), project).expect("project file");
    let answer = recommended(&fx, &["--complexity", "routine"]);
    let codes: Vec<_> = answer["rejected"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|r| &r["reasons"][0]["code"])
        .collect();
    assert_eq!(codes, ["not_allowed", "not_allowed"]);
    assert_eq!(answer["advice"]["code"], "choose");

    let run = |args: &[&str]| fx.bdm(&[&["recommend", "--cached", "--type"], args].concat());
    let refused = run(&["fix", "--complexity", "routine", "--profile", "quick"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(refused.stdout.is_empty());
    let error = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(
        error.contains("does not permit the profile \"quick\""),
        "{error}"
    );
    assert_eq!(run(&["fix", "--complexity", "hard"]).status.code(), Some(2));
    assert_eq!(run(&["fix"]).status.code(), Some(2));
    // A type without a list is a hold.
    let other = run(&["other", "--complexity", "routine", "--json"]);
    assert_eq!(one_json_object(&other)["code"], "no_list");

    // A bad value gives a warning, and stdout stays one JSON object.
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");
    std::fs::write(
        &config_file,
        format!("[routing]\nreserve_percent = 120\n{config}"),
    )
    .expect("config file");
    let bad = run(&["fix", "--complexity", "routine", "--json"]);
    assert_eq!(one_json_object(&bad)["reserve_percent"], 100);
    let warning = String::from_utf8_lossy(&bad.stderr).into_owned();
    assert!(
        warning.contains("`routing.reserve_percent` is not valid"),
        "{warning}"
    );
}

/// As in the sandbox of an agent: the configuration looks like a missing file,
/// or the system refuses it.
#[test]
fn recommend_tells_that_the_configuration_is_not_readable() {
    let fx = recommend_fixture();
    store_codex_limits(&fx, 40.0);
    let config_file = fx.base.join("config/config.toml");
    let mode = |path: &Path, mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(path, mode).expect("mode");
    };
    mode(&config_file, 0o000);
    let refused = recommended(&fx, &["--complexity", "routine"]);
    mode(&config_file, 0o600);

    let hidden_file = fx.base.join("hidden.toml");
    std::fs::rename(&config_file, &hidden_file).expect("hide the file");
    let capacity = fx.base.join("data/capacity");
    mode(&capacity, 0o500);
    let hidden = recommended(&fx, &["--complexity", "routine", "--profile", "quick"]);
    mode(&capacity, 0o700);
    for answer in [refused, hidden] {
        assert_eq!(
            (&answer["status"], &answer["code"]),
            (&"hold".into(), &"config_not_readable".into())
        );
        assert_eq!(answer["advice"]["code"], "ask_operator");
    }

    // An operator without a file has no lists.
    let none = recommended(&fx, &["--complexity", "routine"]);
    assert_eq!(none["code"], "no_list");
}

#[test]
fn doctor_and_start_check_the_cli_of_each_agent() {
    let fx = Fixture::new();
    let agent = fx.base.join("agent.sh");
    let config = format!(
        "[agents.claude]\ncommand = \"{}\"\n[agents.codex]\ncommand = \"{}\"\n",
        agent.display(),
        fx.base.join("no-codex").display()
    );
    std::fs::write(fx.base.join("config/config.toml"), config).expect("config file");
    let codex_missing = "npm install -g @openai/codex, or brew install --cask codex";

    // Only the CLI of the default agent changes the exit code.
    let doctor = fx.bdm_ok(&["doctor"]);
    let has_line = |key: &str, value: &str| {
        doctor.lines().any(|line| {
            line.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start() == value)
        })
    };
    assert!(
        has_line("agent claude", "ok       9.9.9 (Fake Agent)"),
        "{doctor}"
    );
    assert!(
        has_line("agent codex", &format!("missing  {codex_missing}")),
        "{doctor}"
    );
    assert!(has_line("default agent", "claude"), "{doctor}");

    let refused = fx.bdm(&["start", "t-1.3", "--agent", "codex"]);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        format!("bdm: the Codex CLI is not installed: {codex_missing}\n")
    );
    // The check comes before the claim.
    assert!(!fx.base.join("bd-updates.log").exists());
}

/// The names that a sandboxed agent can get: the allowlist of `bdm
/// agent-exec`, the `LC_*` names, the variables of the launch plan and of
/// the sandbox, the names of `agent.sandbox_env`, and the names that `sh`
/// adds itself.
fn allowed_name(name: &str) -> bool {
    const ALLOWED: [&str; 20] = [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TERM",
        "COLORTERM",
        "LANG",
        "TMPDIR",
        "TZ",
        "BDM_SESSION",
        "BDM_CONFIG_DIR",
        "BDM_DATA_DIR",
        "BEADS_DIR",
        "DOLT_ROOT_PATH",
        "MY_PASS_KEY",
        "PWD",
        "OLDPWD",
        "SHLVL",
        "_",
    ];
    ALLOWED.contains(&name) || name.starts_with("LC_")
}

#[test]
fn a_sandboxed_agent_gets_a_reduced_environment() {
    let fx = Fixture::new();
    let agent = fx.base.join("agent.sh");
    let config = format!(
        "[agent]\nsandbox_env = [\"MY_PASS_KEY\"]\n[agents.claude]\ncommand = \"{}\"\n",
        agent.display()
    );
    std::fs::write(fx.base.join("config/config.toml"), config).expect("config file");
    // The tmux server gives its global environment to each new session.
    for (name, value) in [("SECRET_TOKEN", "s3cr3t"), ("MY_PASS_KEY", "k")] {
        let status = tmux(&fx.socket)
            .args(["set-environment", "-g", name, value])
            .status()
            .expect("set-environment");
        assert!(status.success());
    }

    fx.bdm_ok(&["start", "t-1.5", "--size", "100x30"]);
    let argv = fx.argv("bdm-t-1_5");
    assert_eq!(argv[0], "--session-id");
    let names = fx.env_names("bdm-t-1_5");
    let extra: Vec<&String> = names.iter().filter(|name| !allowed_name(name)).collect();
    assert!(extra.is_empty(), "{extra:?} in {names:?}");
    for name in [
        "MY_PASS_KEY",
        "BDM_SESSION",
        "BEADS_DIR",
        "DOLT_ROOT_PATH",
        "PATH",
    ] {
        assert!(names.iter().any(|n| n == name), "{name} not in {names:?}");
    }
    let settings: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fx.base.join("data/sessions/bdm-t-1_5/settings.json")).expect("settings"),
    )
    .expect("settings json");
    assert_eq!(settings["sandbox"]["enabled"], true);
    assert!(fx.base.join("data/sessions/bdm-t-1_5/plan.json").exists());
    fx.bdm_ok(&["stop", "t-1.5"]);

    // Without the sandbox, and in a project session, the agent gets the
    // full environment, as before.
    fx.bdm_ok(&["start", "t-1.6", "--size", "100x30", "--no-sandbox"]);
    fx.argv("bdm-t-1_6");
    assert!(
        fx.env_names("bdm-t-1_6")
            .iter()
            .any(|n| n == "SECRET_TOKEN")
    );
    let settings: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fx.base.join("data/sessions/bdm-t-1_6/settings.json")).expect("settings"),
    )
    .expect("settings json");
    assert!(settings.get("sandbox").is_none(), "{settings}");
    assert!(!fx.base.join("data/sessions/bdm-t-1_6/plan.json").exists());
    fx.bdm_ok(&["start", "--project", "--size", "100x30"]);
    fx.argv("bdm-root-project");
    let names = fx.env_names("bdm-root-project");
    assert!(names.iter().any(|n| n == "SECRET_TOKEN"), "{names:?}");
}

/// Runs git in `dir`. The test fails when git fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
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

#[test]
fn start_refuses_a_branch_before_the_claim() {
    let fx = Fixture::without_server();
    for (args, expected) in [
        (
            &["t-1.2", "--branch", "main"][..],
            "invalid branch name \"main\": use a prefix",
        ),
        (
            &["--next", "--branch", "bug/a", "--no-worktree"],
            "cannot be used with",
        ),
        (&["--project", "--branch", "bug/a"], "cannot be used with"),
        (&["--project", "--no-prompt"], "cannot be used with"),
    ] {
        let output = fx.bdm(&[&["start"], args].concat());
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
    }
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/projects").exists());
}

#[test]
fn start_takes_a_branch_and_no_prompt() {
    let fx = Fixture::new();
    std::fs::write(fx.project.join("README.md"), "test\n").expect("readme");
    git(&fx.project, &["init", "-q"]);
    git(&fx.project, &["add", "README.md"]);
    git(&fx.project, &["commit", "-q", "-m", "init"]);
    let started = fx.bdm_ok(&[
        "start",
        "t-1",
        "--branch",
        "bug/abc 123",
        "--no-prompt",
        "--size",
        "100x30",
    ]);
    let tree = fx.project.join(".bdm/worktrees/bdm-bug-abc-123");
    assert!(
        started.contains("Started agent session bdm-bug-abc-123 on bead t-1 with claude"),
        "{started}"
    );
    assert!(
        started.contains(&format!(
            "Worktree: {} (branch bug/abc-123)",
            tree.display()
        )),
        "{started}"
    );
    let argv = fx.argv("bdm-bug-abc-123");
    assert!(
        !argv.iter().any(|arg| arg.starts_with("You work on bead")),
        "{argv:?}"
    );
    assert!(
        argv.iter()
            .any(|arg| arg.starts_with("You run as an agent")),
        "the system prompt stays: {argv:?}"
    );
}

/// Runs `bdm start` with `args` and checks that it fails with exit status 1
/// and the error `expected`.
fn refused_start(fx: &Fixture, args: &[&str], expected: &str) {
    let output = fx.bdm(&[&["start"], args].concat());
    assert_eq!(output.status.code(), Some(1), "{args:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with(expected), "{args:?}: {stderr}");
    assert!(output.stdout.is_empty(), "{args:?}");
}

/// Writes the prompt files of the refused starts, and gives the arguments
/// and the expected error of each.
fn refused_prompt_files(fx: &Fixture) -> Vec<(Vec<String>, String)> {
    let dir = fx.base.join("prompts");
    std::fs::create_dir_all(&dir).expect("prompt dir");
    let empty = dir.join("empty.md");
    std::fs::write(&empty, " \n").expect("empty file");
    let binary = dir.join("binary.md");
    std::fs::write(&binary, [b'a', 0xff, b'\n']).expect("binary file");
    let large = dir.join("large.md");
    std::fs::write(&large, "x".repeat(8193)).expect("large file");
    let missing = dir.join("missing.md");
    let start = |file: &Path| {
        let file = file.display().to_string();
        vec!["--project".to_owned(), "--prompt-file".to_owned(), file]
    };
    let file = |path: &Path| format!("the prompt file {}", path.display());
    vec![
        (
            start(&missing),
            format!("bdm: cannot read {}: ", file(&missing)),
        ),
        (
            start(&empty),
            format!("bdm: cannot use {}: the prompt is empty\n", file(&empty)),
        ),
        (
            start(&binary),
            format!(
                "bdm: cannot use {}: the prompt is not UTF-8 text\n",
                file(&binary)
            ),
        ),
        (
            start(&large),
            format!(
                "bdm: cannot use {}: the prompt has more than 8192 bytes.",
                file(&large)
            ),
        ),
        (
            start(Path::new("-")),
            "bdm: cannot use the prompt from stdin: the prompt is empty\n".to_owned(),
        ),
    ]
}

#[test]
fn start_refuses_a_prompt_file_before_the_start() {
    let fx = Fixture::without_server();
    std::fs::write(fx.base.join("task.md"), "Do it.\n").expect("prompt file");
    let task = fx.base.join("task.md").display().to_string();
    for args in [
        &["t-1.2", "--prompt-file", &task][..],
        &["--next", "--prompt-file", &task],
        &["--prompt-file", &task],
    ] {
        let output = fx.bdm(&[&["start"], args].concat());
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
    for (args, expected) in refused_prompt_files(&fx) {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        refused_start(&fx, &args, &expected);
    }
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/projects").exists());
    assert!(!fx.base.join("data/sessions").exists());
}

#[test]
fn start_project_with_a_prompt_file_prints_one_json_object() {
    let fx = Fixture::new();
    for (args, expected) in refused_prompt_files(&fx) {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        refused_start(&fx, &args, &expected);
    }
    assert_eq!(fx.ls_json(), serde_json::json!([]));

    // Placeholders and shell text stay as they are.
    let text = "Review {id} with \"$(x)\" and `y`;\n\nWrite the result.\n";
    let file = fx.base.join("task.md");
    std::fs::write(&file, text).expect("prompt file");
    let file = file.display().to_string();
    let stdout = fx.bdm_ok(&[
        "start",
        "--project",
        "--prompt-file",
        &file,
        "--json",
        "--size",
        "100x30",
    ]);
    let session: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON object");
    assert!(session.is_object(), "{stdout}");
    assert_eq!(session["session"], "bdm-root-project");
    assert_eq!(session["agent"], "claude");
    assert_eq!(session["bead_id"], serde_json::Value::Null);
    let status = session["status"].as_str().expect("status");
    assert!(
        ["starting", "running", "idle"].contains(&status),
        "{status}"
    );
    let argv = fx.argv("bdm-root-project");
    assert_eq!(argv[0], "--session-id");
    assert_eq!(
        argv[argv.len() - 3..],
        ["--permission-mode", "default", text]
    );

    // `-` reads stdin.
    let output = fx.bdm_with_input(
        &[
            "start",
            "--project",
            "--another",
            "--agent",
            "codex",
            "--prompt-file",
            "-",
            "--json",
            "--size",
            "100x30",
        ],
        "Review #7.\n",
    );
    assert!(output.status.success(), "{output:?}");
    let session: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON object");
    assert_eq!(session["session"], "bdm-root-project-2");
    assert_eq!(session["agent"], "codex");
    let argv = fx.argv("bdm-root-project-2");
    assert_eq!(argv[argv.len() - 2..], ["--", "Review #7.\n"]);

    // `--json` works also for a bead.
    let stdout = fx.bdm_ok(&["start", "t-1.2", "--json", "--size", "100x30"]);
    let session: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON object");
    assert_eq!(session["session"], "bdm-t-1_2");
    assert_eq!(session["bead_id"], "t-1.2");
    assert_eq!(session["agent"], "claude");
    assert!(session["status"].is_string(), "{stdout}");
    assert_eq!(fx.ls_json().as_array().map(Vec::len), Some(3));
}

/// Runs `bdm` with `args` and `BDM_SESSION=<caller>`, as the agent of the
/// session `caller` runs it.
fn bdm_from(fx: &Fixture, caller: &str, args: &[&str]) -> Output {
    fx.command(args)
        .env("BDM_SESSION", caller)
        .output()
        .expect("run bdm")
}

/// The error of a command that the helper session `caller` of
/// `bdm-root-project` cannot run.
fn helper_refusal(caller: &str) -> String {
    format!(
        "bdm: the agent session {caller} is a helper session of bdm-root-project. \
         A helper session cannot run these bdm commands: start, review, send, stop, resume, \
         remove, pull-root, set (with a change)\n"
    )
}

#[test]
fn a_helper_session_cannot_stop_resume_or_remove() {
    let fx = Fixture::new();
    let owner = "bdm-root-project";
    let helper = "bdm-root-project-2";
    let status_of = |name: &str| {
        let rows = fx.ls_json();
        let row = rows
            .as_array()
            .expect("rows")
            .iter()
            .find(|row| row["session"] == name)
            .expect("row");
        row["status"].clone()
    };
    fx.bdm_ok(&["start", "--project", "--size", "100x30"]);
    fx.argv(owner);
    let output = bdm_from(&fx, owner, &["start", "--project", "--size", "100x30"]);
    assert!(output.status.success(), "{output:?}");
    fx.argv(helper);
    fx.bdm_ok(&["start", "t-1", "--size", "100x30"]);
    fx.argv("bdm-t-1");
    fx.bdm_ok(&["stop", "t-1"]);

    for args in [
        &["stop", owner][..],
        &["resume", "t-1", "--size", "100x30"],
        &["remove", "t-1", "--yes"],
    ] {
        assert_refused(&bdm_from(&fx, helper, args), &helper_refusal(helper));
    }
    assert_ne!(status_of(owner), "exited");
    assert_eq!(status_of("bdm-t-1"), "exited");

    // The owner can run the same commands.
    for args in [
        &["resume", "t-1", "--size", "100x30"][..],
        &["stop", "t-1"],
        &["remove", "t-1", "--yes"],
        &["stop", helper],
    ] {
        let output = bdm_from(&fx, owner, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
}

/// `bdm` got `--socket` and `--bd`, and the configuration has other values. The
/// agent runs `bdm` without the options, with the variables of its session.
#[test]
fn an_agent_command_without_the_options_uses_the_server_of_its_session() {
    let fx = Fixture::new();
    // Its server ends with the test when a command starts it by mistake.
    let other = Fixture::without_server();
    let config = fx.base.join("config/config.toml");
    let mut text = std::fs::read_to_string(&config).expect("config file");
    text.push_str(&format!(
        "[tmux]\nsocket = \"{}\"\n[beads]\nbd_path = \"/nowhere/bd\"\n",
        other.socket
    ));
    std::fs::write(&config, text).expect("config file");
    let start = ["start", "--project", "--json", "--size", "100x30"];
    fx.bdm_ok(&start);
    fx.argv("bdm-root-project");

    // A helper of the project session gets the variables too.
    for (caller, name) in [
        ("bdm-root-project", "bdm-root-project-2"),
        ("bdm-root-project-2", ""),
    ] {
        let vars = fx.base.join(format!("data/argv/{caller}.env"));
        let vars = std::fs::read_to_string(vars).expect("env file");
        let vars = vars.lines().filter_map(|line| line.split_once('='));
        let output = Command::new(BDM)
            .env_clear()
            .envs(vars.filter(|(name, _)| !name.is_empty()))
            .env_remove("TMUX")
            // The pane has the `PATH` of the tmux server.
            .env("PATH", fx.path())
            .current_dir(&fx.project)
            .args(start)
            .stdin(Stdio::null())
            .output()
            .expect("run bdm");
        if name.is_empty() {
            assert_refused(&output, &helper_refusal(caller));
            continue;
        }
        assert!(output.status.success(), "{output:?}");
        let helper: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("one JSON object");
        assert_eq!(helper["session"], name);
        assert_eq!(helper["owner"], caller);
        fx.argv(name);
    }
}

#[test]
fn a_start_from_a_project_session_records_the_owner() {
    let fx = Fixture::new();
    let stdout = fx.bdm_ok(&["start", "--project", "--json", "--size", "100x30"]);
    let owner: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON object");
    assert_eq!(owner["session"], "bdm-root-project");
    assert_eq!(owner.get("owner"), Some(&serde_json::Value::Null));
    // The project session gets the commands for helper sessions as its
    // system prompt, with the absolute path of bdm.
    let argv = fx.argv("bdm-root-project");
    let at = argv
        .iter()
        .position(|arg| arg == "--append-system-prompt")
        .expect("a system prompt");
    let text = &argv[at + 1];
    assert!(
        text.starts_with("You run in a project session of bdm"),
        "{text}"
    );
    let bdm = std::fs::canonicalize(BDM).expect("the path of bdm");
    assert!(text.contains(&format!("use {}.", bdm.display())), "{text}");

    // The agent of the project session starts a helper session. The live
    // owner does not make --another necessary.
    std::fs::write(fx.base.join("task.md"), "Review #7.\n").expect("prompt file");
    let task = fx.base.join("task.md").display().to_string();
    let output = bdm_from(
        &fx,
        "bdm-root-project",
        &[
            "start",
            "--project",
            "--agent",
            "codex",
            "--prompt-file",
            &task,
            "--json",
            "--size",
            "100x30",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let helper: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON object");
    assert_eq!(helper["session"], "bdm-root-project-2");
    assert_eq!(helper["owner"], "bdm-root-project");
    // A helper session cannot start sessions, so its system prompt has only
    // the note of the lock.
    let argv = fx.argv("bdm-root-project-2");
    let note = "developer_instructions=\"This session is locked";
    assert!(argv.iter().any(|arg| arg.starts_with(note)), "{argv:?}");

    let rows = fx.ls_json();
    let owner_of = |name: &str| {
        let rows = rows.as_array().expect("rows");
        let row = rows.iter().find(|row| row["session"] == name);
        row.expect("row")["owner"].clone()
    };
    assert_eq!(owner_of("bdm-root-project"), serde_json::Value::Null);
    assert_eq!(owner_of("bdm-root-project-2"), "bdm-root-project");
    let table = fx.bdm_ok(&["ls"]);
    let lines: Vec<&str> = table.lines().collect();
    assert!(
        lines[0].starts_with("BEAD       SESSION             OWNER"),
        "{table}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("bdm-root-project-2  bdm-root-project")),
        "{table}"
    );

    // The helper session cannot start sessions: bdm claims no bead and
    // starts nothing.
    let expected = helper_refusal("bdm-root-project-2");
    for args in [
        &["start", "t-1.2", "--size", "100x30"][..],
        &["start", "--project", "--another", "--size", "100x30"],
    ] {
        let output = bdm_from(&fx, "bdm-root-project-2", args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    assert!(!fx.base.join("bd-updates.log").exists());
    assert_eq!(fx.ls_json().as_array().map(Vec::len), Some(2));
}

#[test]
fn remove_takes_the_worktree_and_the_record_after_a_confirmation() {
    let fx = Fixture::new();
    std::fs::write(fx.project.join("README.md"), "test\n").expect("readme");
    git(&fx.project, &["init", "-q"]);
    git(&fx.project, &["add", "README.md"]);
    git(&fx.project, &["commit", "-q", "-m", "init"]);
    let started = fx.bdm_ok(&["start", "t-1", "--worktree", "--size", "100x30"]);
    let tree = fx.project.join(".bdm/worktrees/bdm-t-1");
    assert!(
        started.contains(&format!("Worktree: {} (branch bead/t-1)", tree.display())),
        "{started}"
    );
    fx.argv("bdm-t-1");

    // A live session keeps its worktree.
    let refused = fx.bdm(&["remove", "t-1", "--yes"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("Stop it with `bdm stop bdm-t-1` first"),
        "{refused:?}"
    );
    fx.bdm_ok(&["stop", "t-1"]);

    // Without a terminal, bdm asks for --yes.
    let refused = fx.bdm(&["remove", "t-1"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("Give --yes"),
        "{refused:?}"
    );
    assert!(tree.is_dir());

    // git keeps a worktree with untracked files, and bdm shows its message.
    std::fs::write(tree.join("notes.txt"), "notes\n").expect("notes");
    let refused = fx.bdm(&["remove", "t-1", "--yes"]);
    assert_eq!(refused.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.starts_with("bdm: cannot remove the worktree of bdm-t-1: git worktree remove"),
        "{stderr}"
    );
    assert!(stderr.contains("untracked"), "{stderr}");
    assert!(tree.join("notes.txt").is_file());
    assert_eq!(fx.ls_json()[0]["session"], "bdm-t-1");

    std::fs::remove_file(tree.join("notes.txt")).expect("remove notes");
    let removed = fx.bdm_ok(&["rm", "t-1", "--yes", "--delete-branch"]);
    assert!(
        removed.contains("Removed the worktree and the record of bdm-t-1."),
        "{removed}"
    );
    assert!(
        removed.contains("Deleted the branch bead/t-1."),
        "{removed}"
    );
    assert!(!tree.exists());
    assert_eq!(fx.ls_json(), serde_json::json!([]));
    assert_eq!(git(&fx.project, &["branch", "--list", "bead/*"]), "");
}

/// Makes the project a git repository with one commit, and writes the open
/// pull request #7 at this commit for the fake `gh`. Gives the commit.
fn review_repository(fx: &Fixture) -> String {
    std::fs::write(fx.project.join("README.md"), "test\n").expect("readme");
    git(&fx.project, &["init", "-q"]);
    git(&fx.project, &["add", "README.md"]);
    git(&fx.project, &["commit", "-q", "-m", "init"]);
    let head = git(&fx.project, &["rev-parse", "HEAD"]).trim().to_owned();
    write_pr(fx, 7, "OPEN", &head);
    head
}

/// Writes the pull request `number` of the branch `bead/t-5` for the fake
/// `gh`, with the state `state` and the head commit `head`.
fn write_pr(fx: &Fixture, number: u64, state: &str, head: &str) {
    let pr = serde_json::json!({
        "number": number,
        "title": "Fix the parser",
        "url": format!("https://example.test/pull/{number}"),
        "headRefName": "bead/t-5",
        "headRefOid": head,
        "baseRefName": "main",
        "isDraft": false,
        "isCrossRepository": false,
        "author": {"login": "me"},
        "reviewDecision": "",
        "statusCheckRollup": [],
        "updatedAt": "2026-12-05T10:00:00Z",
        "createdAt": "2026-12-04T08:15:00Z",
        "state": state,
    });
    let file = fx.base.join(format!("bin/pr-{number}.json"));
    std::fs::write(file, pr.to_string()).expect("pull request file");
}

/// The record of the session `name` in the session store of the project.
fn record(fx: &Fixture, name: &str) -> serde_json::Value {
    let projects = fx.base.join("data/projects");
    let mut dirs = std::fs::read_dir(projects).expect("projects dir");
    let dir = dirs.next().expect("one project").expect("project dir");
    let text = std::fs::read_to_string(dir.path().join("sessions.json")).expect("sessions file");
    let store: serde_json::Value = serde_json::from_str(&text).expect("sessions json");
    let records = store["sessions"].as_array().expect("records");
    let found = records.iter().find(|record| record["name"] == name);
    found.cloned().expect("record")
}

#[test]
fn review_refuses_a_pull_request_that_is_not_open() {
    let fx = Fixture::without_server();
    let head = review_repository(&fx);
    write_pr(&fx, 8, "CLOSED", &head);
    write_pr(&fx, 9, "MERGED", &head);
    for (number, expected) in [
        ("8", "bdm: the pull request #8 is closed, not open\n"),
        ("9", "bdm: the pull request #9 is merged, not open\n"),
        ("10", "bdm: the repository has no pull request #10\n"),
    ] {
        let output = fx.bdm(&["review", number, "--size", "100x30"]);
        assert_eq!(output.status.code(), Some(1), "{number}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
        assert!(output.stdout.is_empty(), "{number}");
    }
    let calls = std::fs::read_to_string(fx.base.join("bin/gh.log")).expect("gh log");
    let fields = "number,title,url,headRefName,headRefOid,baseRefName,isDraft,\
                  isCrossRepository,author,reviewDecision,statusCheckRollup,updatedAt,\
                  createdAt,state";
    let expected: String = ["8", "9", "10"]
        .iter()
        .map(|n| format!("pr view {n} --json {fields}\n"))
        .collect();
    assert_eq!(calls, expected);
    // No worktree, no record and no session directory.
    assert!(!fx.project.join(".bdm").exists());
    assert_eq!(git(&fx.project, &["worktree", "list"]).lines().count(), 1);
    assert!(!fx.base.join("data/projects").exists());
    assert!(!fx.base.join("data/sessions").exists());

    // A check of the agent comes before `gh`.
    let output = fx.bdm(&["review", "7", "--effort", "huge"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("bdm: the effort \"huge\" is not valid"),
        "{stderr}"
    );
    let output = fx.bdm(&["review", "7", "--agent", "nope"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "bdm: unknown agent \"nope\"\n"
    );
    let calls = std::fs::read_to_string(fx.base.join("bin/gh.log")).expect("gh log");
    assert_eq!(calls.lines().count(), 3);
}

#[test]
fn review_starts_a_session_on_the_head_commit_of_an_open_pull_request() {
    let fx = Fixture::new();
    let head = review_repository(&fx);
    let stdout = fx.bdm_ok(&["review", "7", "--size", "100x30"]);
    let tree = fx.project.join(".bdm/worktrees/bdm-pr7-project");
    let worktree_line = format!("Worktree: {} (detached at {})", tree.display(), &head[..7]);
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "Started agent session bdm-pr7-project on the pull request #7 with claude (100x30).",
            worktree_line.as_str(),
            "Attach with: bdm attach bdm-pr7-project",
        ]
    );

    // The worktree has the head commit and no branch.
    assert_eq!(git(&tree, &["rev-parse", "HEAD"]).trim(), head);
    let branch = Command::new("git")
        .arg("-C")
        .arg(&tree)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .expect("run git");
    assert!(!branch.status.success(), "the worktree has a branch");

    // The record of 8.17. The branch name bead/t-5 gives the bead.
    let saved = record(&fx, "bdm-pr7-project");
    assert_eq!(saved["review"]["number"], 7);
    assert_eq!(saved["review"]["head_oid"], head.as_str());
    assert_eq!(saved["review"]["url"], "https://example.test/pull/7");
    assert_eq!(saved["bead_id"], "t-5");
    assert_eq!(saved["worktree"]["branch"], "");
    assert_eq!(saved["sandbox"], true);
    assert!(saved.get("owner").is_none(), "{saved}");
    let argv = fx.argv("bdm-pr7-project");
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.starts_with("You review pull request #7: \"Fix the parser\""),
        "{prompt}"
    );
    assert!(prompt.contains(&head), "{prompt}");
    assert!(
        prompt.contains("The pull request belongs to bead t-5."),
        "{prompt}"
    );
    assert!(
        argv.iter()
            .any(|arg| arg.starts_with("You run as a review agent under bdm")),
        "{argv:?}"
    );

    // A live review agent on the pull request does not stop a second start.
    let stdout = fx.bdm_ok(&["review", "7", "--json", "--size", "100x30"]);
    let session: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON object");
    assert!(session.is_object(), "{stdout}");
    assert_eq!(session["session"], "bdm-pr7-project-2");
    assert_eq!(session["review"], 7);
    assert_eq!(session["bead_id"], "t-5");
    assert_eq!(session["branch"], serde_json::Value::Null);
    let second = fx.project.join(".bdm/worktrees/bdm-pr7-project-2");
    assert_eq!(session["worktree"], second.display().to_string());
    assert_eq!(fx.ls_json().as_array().map(Vec::len), Some(2));
}

#[test]
fn a_review_from_a_project_session_records_the_owner() {
    let fx = Fixture::new();
    review_repository(&fx);
    fx.bdm_ok(&["start", "--project", "--size", "100x30"]);
    fx.argv("bdm-root-project");

    let output = bdm_from(
        &fx,
        "bdm-root-project",
        &["review", "7", "--json", "--size", "100x30"],
    );
    assert!(output.status.success(), "{output:?}");
    let helper: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON object");
    assert_eq!(helper["session"], "bdm-pr7-project");
    assert_eq!(helper["owner"], "bdm-root-project");
    assert_eq!(helper["review"], 7);
    assert_eq!(record(&fx, "bdm-pr7-project")["owner"], "bdm-root-project");
    // The prompt of a helper session ends with the result note.
    let argv = fx.argv("bdm-pr7-project");
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.contains("sessions/bdm-pr7-project/result/result.md"),
        "{prompt}"
    );

    // A helper session cannot start a review: no `gh` call and no session.
    std::fs::remove_file(fx.base.join("bin/gh.log")).expect("remove gh log");
    let output = bdm_from(&fx, "bdm-pr7-project", &["review", "7", "--size", "100x30"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        helper_refusal("bdm-pr7-project")
    );
    assert!(output.stdout.is_empty());
    assert!(!fx.base.join("bin/gh.log").exists());
    assert_eq!(fx.ls_json().as_array().map(Vec::len), Some(2));
}

/// Makes the project a git repository with the branch `main` and the branch
/// `bead/t-5` one commit after it, with `main` checked out. Gives the head
/// commit of `bead/t-5`.
fn branch_repository(fx: &Fixture) -> String {
    std::fs::write(fx.project.join("README.md"), "test\n").expect("readme");
    git(&fx.project, &["init", "-q", "-b", "main"]);
    git(&fx.project, &["add", "README.md"]);
    git(&fx.project, &["commit", "-q", "-m", "init"]);
    git(&fx.project, &["checkout", "-q", "-b", "bead/t-5"]);
    std::fs::write(fx.project.join("change.txt"), "change\n").expect("change");
    git(&fx.project, &["add", "change.txt"]);
    git(&fx.project, &["commit", "-q", "-m", "change"]);
    let head = git(&fx.project, &["rev-parse", "HEAD"]).trim().to_owned();
    git(&fx.project, &["checkout", "-q", "main"]);
    head
}

#[test]
fn review_of_a_branch_refuses_a_bad_branch_before_the_start() {
    let fx = Fixture::without_server();
    branch_repository(&fx);
    for (args, expected) in [
        (
            &["review", "--branch", "bead/none"][..],
            "bdm: the branch bead/none does not exist: the repository has no \
             refs/heads/bead/none and no refs/remotes/origin/bead/none. bdm does not run git \
             fetch\n",
        ),
        (
            &["review", "--branch", "-x"],
            "bdm: invalid branch name \"-x\": ",
        ),
        (
            &["review", "--branch=--all"],
            "bdm: invalid branch name \"--all\": ",
        ),
        (
            &["review", "--branch", "a..b"],
            "bdm: invalid branch name \"a..b\": use a name that git accepts as a branch name, \
             with 100 bytes or fewer, for example main or feature/a/b\n",
        ),
        // A branch without a prefix passes the name check.
        (
            &["review", "--branch", "main"],
            "bdm: the branch main is the base branch main, so a review has no change to \
             read\n",
        ),
        (
            &["review", "--branch", "bead/t-5", "--base", "bead/t-5"],
            "bdm: the branch bead/t-5 is the base branch bead/t-5, so a review has no change \
             to read\n",
        ),
        (
            &[
                "review",
                "--branch",
                "bead/t-5",
                "--base",
                "origin/bead/t-5",
            ],
            "bdm: the branch bead/t-5 is the base branch origin/bead/t-5, so a review has no \
             change to read\n",
        ),
    ] {
        let mut args = args.to_vec();
        args.extend(["--size", "100x30"]);
        let output = fx.bdm(&args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.starts_with(expected), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    // A number with --branch or --base is a usage error.
    for args in [
        &["review", "7", "--branch", "bead/t-5"][..],
        &["review", "7", "--base", "main"],
        &["review", "--base", "main"],
    ] {
        assert_eq!(fx.bdm(args).status.code(), Some(2), "{args:?}");
    }
    // No worktree, no record, no session directory and no `gh` call.
    assert!(!fx.project.join(".bdm").exists());
    assert_eq!(git(&fx.project, &["worktree", "list"]).lines().count(), 1);
    assert!(!fx.base.join("data/projects").exists());
    assert!(!fx.base.join("data/sessions").exists());
    assert!(!fx.base.join("bin/gh.log").exists());
}

#[test]
fn review_of_a_branch_starts_a_session_on_the_head_commit_of_the_branch() {
    let fx = Fixture::new();
    let head = branch_repository(&fx);
    let name = "bdm-review-bead-t-5";
    let stdout = fx.bdm_ok(&["review", "--branch", "bead/t-5", "--size", "100x30"]);
    let tree = fx.project.join(".bdm/worktrees").join(name);
    let worktree_line = format!("Worktree: {} (detached at {})", tree.display(), &head[..7]);
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "Started agent session bdm-review-bead-t-5 on the branch bead/t-5 with claude \
             (100x30).",
            worktree_line.as_str(),
            "Attach with: bdm attach bdm-review-bead-t-5",
        ]
    );

    // The worktree has the head commit of the branch and no branch.
    assert_eq!(git(&tree, &["rev-parse", "HEAD"]).trim(), head);
    let branch = Command::new("git")
        .arg("-C")
        .arg(&tree)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .expect("run git");
    assert!(!branch.status.success(), "the worktree has a branch");

    // The record has the branch review. The branch name gives the bead.
    let saved = record(&fx, name);
    assert_eq!(saved["branch_review"]["branch"], "bead/t-5");
    assert_eq!(saved["branch_review"]["base"], "main");
    assert_eq!(saved["branch_review"]["head_oid"], head.as_str());
    assert!(saved.get("review").is_none(), "{saved}");
    assert_eq!(saved["bead_id"], "t-5");
    assert_eq!(saved["worktree"]["branch"], "");
    assert_eq!(saved["sandbox"], true);
    let argv = fx.argv(name);
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.starts_with("You review the branch `bead/t-5`. The branch has no pull request."),
        "{prompt}"
    );
    assert!(prompt.contains(&head), "{prompt}");
    assert!(prompt.contains("The base branch is `main`."), "{prompt}");
    assert!(
        prompt.contains("The branch belongs to bead t-5."),
        "{prompt}"
    );
    assert!(
        argv.iter().any(|arg| arg.starts_with(
            "You run as a review agent under bdm, a terminal UI for beads. You review the \
             branch `bead/t-5`."
        )),
        "{argv:?}"
    );
    // The review needs no `gh`.
    assert!(!fx.base.join("bin/gh.log").exists());

    // A live review of the branch does not stop a second start.
    let stdout = fx.bdm_ok(&[
        "review", "--branch", "bead/t-5", "--base", "main", "--json", "--size", "100x30",
    ]);
    let session: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON object");
    assert_eq!(session["session"], "bdm-review-bead-t-5-2");
    assert_eq!(session["review_branch"], "bead/t-5");
    assert_eq!(session["review"], serde_json::Value::Null);
    assert_eq!(session["bead_id"], "t-5");
    assert_eq!(session["branch"], serde_json::Value::Null);
    let table = fx.bdm_ok(&["ls"]);
    assert!(table.contains("t-5 review bead/t-5"), "{table}");

    // `bdm pr` refuses the session: its worktree has no branch.
    let output = fx.bdm(&["pr", name]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "bdm: the agent session bdm-review-bead-t-5 reviews the branch bead/t-5 in a \
         worktree without a branch, so it has no branch for a pull request\n"
    );
    assert!(!fx.base.join("bin/gh.log").exists());

    // `bdm rm` removes the worktree. The branch stays and gets no message.
    fx.bdm_ok(&["stop", name]);
    let removed = fx.bdm_ok(&["rm", name, "--yes", "--delete-branch"]);
    assert!(
        removed.contains("Branch: none (the worktree of a review is detached)"),
        "{removed}"
    );
    assert!(!removed.contains("stays"), "{removed}");
    assert!(!tree.exists());
    assert_eq!(
        git(&fx.project, &["branch", "--list", "bead/t-5"]).trim(),
        "bead/t-5"
    );
}

/// Runs the review `args` with a start that fails in the launch plan, after
/// `git worktree add`, then again without the cause. `name` is the session
/// of both starts. A worktree of the operator at the same path stays.
fn failed_review_leaves_no_worktree(fx: &Fixture, args: &[&str], name: &str) {
    let mut args = args.to_vec();
    args.extend(["--size", "100x30"]);
    let tree = fx.project.join(".bdm/worktrees").join(name);
    let worktrees = || git(&fx.project, &["worktree", "list"]).lines().count();

    // The plan refuses a `bdm` in the worktree of the agent.
    let file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&file).expect("config file");
    let bdm = tree.join("bdm");
    let agent = format!(
        "[agent]\nwrapper = [\"/usr/bin/env\"]\nwrapper_bdm = \"{}\"\n",
        bdm.display()
    );
    std::fs::write(&file, format!("{config}{agent}")).expect("bad config");
    for _ in 0..2 {
        let output = fx.bdm(&args);
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&bdm.display().to_string()), "{stderr}");
        assert!(!tree.exists());
        assert_eq!(worktrees(), 1);
        assert_eq!(fx.ls_json(), serde_json::json!([]));
    }

    // The start did not make this worktree, so it stays.
    let path = tree.display().to_string();
    git(&fx.project, &["worktree", "add", "-q", "--detach", &path]);
    let output = fx.bdm(&args);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("exists already"), "{stderr}");
    assert!(tree.join("README.md").is_file());
    assert_eq!(worktrees(), 2);
    git(&fx.project, &["worktree", "remove", &path]);

    std::fs::write(&file, config).expect("good config");
    let stdout = fx.bdm_ok(&args);
    let started = format!("Started agent session {name} ");
    assert!(stdout.starts_with(&started), "{stdout}");
    assert!(tree.join("README.md").is_file());
}

#[test]
fn a_failed_review_of_a_pull_request_removes_its_worktree() {
    let fx = Fixture::new();
    review_repository(&fx);
    failed_review_leaves_no_worktree(&fx, &["review", "7"], "bdm-pr7-project");
}

#[test]
fn a_failed_review_of_a_branch_removes_its_worktree() {
    let fx = Fixture::new();
    branch_repository(&fx);
    let args = ["review", "--branch", "bead/t-5"];
    failed_review_leaves_no_worktree(&fx, &args, "bdm-review-bead-t-5");
}

#[test]
fn a_review_of_a_branch_from_a_project_session_records_the_owner() {
    let fx = Fixture::new();
    branch_repository(&fx);
    fx.bdm_ok(&["start", "--project", "--size", "100x30"]);
    fx.argv("bdm-root-project");

    let name = "bdm-review-bead-t-5";
    let args = [
        "review", "--branch", "bead/t-5", "--json", "--size", "100x30",
    ];
    let output = bdm_from(&fx, "bdm-root-project", &args);
    assert!(output.status.success(), "{output:?}");
    let helper: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON object");
    assert_eq!(helper["session"], name);
    assert_eq!(helper["owner"], "bdm-root-project");
    assert_eq!(helper["review_branch"], "bead/t-5");
    assert_eq!(record(&fx, name)["owner"], "bdm-root-project");
    // The prompt of a helper session ends with the result note.
    let argv = fx.argv(name);
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.contains("sessions/bdm-review-bead-t-5/result/result.md"),
        "{prompt}"
    );

    // A helper session cannot start a review, and git does not run.
    let output = bdm_from(&fx, name, &["review", "--branch", "bead/none"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        helper_refusal("bdm-review-bead-t-5")
    );
    assert!(output.stdout.is_empty());
    assert_eq!(fx.ls_json().as_array().map(Vec::len), Some(2));
}

/// Types `text` and `Enter` into the pane of `session`. The fake agent
/// echoes the line, so the pane rules of the agent see the text.
fn type_line(fx: &Fixture, session: &str, text: &str) {
    for keys in [&["-l", text][..], &["Enter"]] {
        let status = tmux(&fx.socket)
            .args(["send-keys", "-t", session])
            .args(keys)
            .status()
            .expect("tmux send-keys");
        assert!(status.success(), "{keys:?}");
    }
}

/// Runs `bdm ls --json` until the session `name` has the status `status`.
fn wait_for_status(fx: &Fixture, name: &str, status: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let rows = fx.ls_json();
        let current = rows
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["session"] == name))
            .map(|row| row["status"].clone());
        if current.as_ref().is_some_and(|current| current == status) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{name}: {current:?}, not {status}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The stdout of `bdm wait --json`: exactly one JSON object.
fn one_json_object(output: &Output) -> serde_json::Value {
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("not one JSON object: {err}: {output:?}"));
    assert!(value.is_object(), "{value}");
    value
}

#[test]
fn wait_ends_at_idle_at_a_dialog_and_at_an_exit_and_stops_at_the_time_limit() {
    let fx = Fixture::new();
    // Codex has no hooks, so the pane rules give its status (ARCHITECTURE
    // 8.6). The fake agent shows no text of a rule, so it is Starting.
    let stdout = fx.bdm_ok(&[
        "start",
        "--project",
        "--agent",
        "codex",
        "--json",
        "--size",
        "100x30",
    ]);
    let session: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON object");
    let name = session["session"]
        .as_str()
        .expect("session name")
        .to_owned();
    fx.argv(&name);

    let output = fx.bdm(&["wait", "nothing", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no agent session for nothing"), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");

    // Idle without Running ends the wait only after 5 seconds.
    type_line(&fx, &name, "ask codex to do anything");
    wait_for_status(&fx, &name, "idle");
    let output = fx.bdm(&["wait", &name, "--timeout", "2", "--json"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let outcome = one_json_object(&output);
    assert_eq!(outcome["status"], "idle", "{outcome}");
    assert_eq!(outcome["timed_out"], true, "{outcome}");
    let started = Instant::now();
    let output = fx.bdm(&["wait", &name]);
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("The agent session {name} is idle.\n")
    );

    // A dialog ends the wait at once.
    type_line(&fx, &name, "press enter to confirm or esc to cancel");
    wait_for_status(&fx, &name, "waiting");
    let output = fx.bdm(&["wait", &name, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        one_json_object(&output),
        serde_json::json!({
            "session": name,
            "status": "waiting",
            "exit_code": null,
            "timed_out": false,
            "result_file": null,
        })
    );

    // A running turn: the wait stops at the time limit.
    type_line(&fx, &name, "esc to interrupt");
    wait_for_status(&fx, &name, "running");
    let started = Instant::now();
    let output = fx.bdm(&["wait", &name, "--timeout", "1", "--json"]);
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(
        one_json_object(&output),
        serde_json::json!({
            "session": name,
            "status": "running",
            "exit_code": null,
            "timed_out": true,
            "result_file": null,
        })
    );

    // The agent exits during the wait: Ctrl-D ends the input of the fake
    // agent.
    let child = fx
        .command(&["wait", &name, "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run bdm wait");
    std::thread::sleep(Duration::from_millis(1500));
    let status = tmux(&fx.socket)
        .args(["send-keys", "-t", &name, "C-d"])
        .status()
        .expect("tmux send-keys");
    assert!(status.success());
    let output = child.wait_with_output().expect("wait for bdm wait");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let outcome = one_json_object(&output);
    assert_eq!(outcome["session"], name.as_str());
    assert_eq!(outcome["status"], "exited");
    assert_eq!(outcome["timed_out"], false);
    // On Linux, tmux can mark a pane dead before it gets the exit status.
    let code = &outcome["exit_code"];
    assert!(
        *code == 0 || (cfg!(target_os = "linux") && code.is_null()),
        "{outcome}"
    );

    // An exited session ends the wait at once.
    let output = fx.bdm(&["wait", &name]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with(&format!("The agent session {name} exited")),
        "{stdout}"
    );
}

/// Waits until the file `path` exists.
fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + WAIT;
    while !path.exists() {
        assert!(Instant::now() < deadline, "no file {}", path.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_helper_session_gives_its_result_file_to_wait_and_result() {
    let fx = Fixture::new();
    fx.bdm_ok(&["start", "--project", "--json", "--size", "100x30"]);
    fx.argv("bdm-root-project");
    std::fs::write(fx.base.join("task.md"), "Review #7.\n").expect("prompt file");
    let task = fx.base.join("task.md").display().to_string();
    let output = bdm_from(
        &fx,
        "bdm-root-project",
        &[
            "start",
            "--project",
            "--agent",
            "codex",
            "--prompt-file",
            &task,
            "--json",
            "--size",
            "100x30",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let name = "bdm-root-project-2";
    let file = fx
        .base
        .join("data/sessions")
        .join(name)
        .join("result/result.md");
    // The prompt ends with the result note and the path of the result
    // file, and the start made the result directory.
    let argv = fx.argv(name);
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.starts_with("Review #7.\n\nWhen the work is complete"),
        "{prompt}"
    );
    assert!(prompt.contains(&file.display().to_string()), "{prompt}");
    assert!(file.parent().expect("result dir").is_dir());
    // The owner has no owner, so it got no note and has no result.
    assert!(
        fx.argv("bdm-root-project")
            .iter()
            .all(|arg| !arg.contains("result.md"))
    );
    let output = fx.bdm(&["result", "bdm-root-project"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");

    // Before the write: no result file.
    let output = fx.bdm(&["wait", name, "--timeout", "0", "--json"]);
    assert_eq!(
        one_json_object(&output)["result_file"],
        serde_json::Value::Null
    );
    let output = fx.bdm(&["result", name]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with(&format!(
            "bdm: cannot read the result of the agent session {name}: the result file"
        )),
        "{stderr}"
    );
    assert!(stderr.contains("does not exist"), "{stderr}");

    // The fake agent writes the result.
    type_line(&fx, name, "write the result Two findings.");
    wait_for_file(&file);
    let output = fx.bdm(&["wait", name, "--timeout", "0", "--json"]);
    assert_eq!(
        one_json_object(&output)["result_file"],
        file.display().to_string()
    );
    assert_eq!(fx.bdm_ok(&["result", name]), "Two findings.\n");

    // An escape sequence in the file does not reach stdout.
    std::fs::write(&file, "\u{1b}]0;title\u{7}Done.\u{1b}[31m\r\n").expect("result");
    assert_eq!(fx.bdm_ok(&["result", name]), "Done.\n");

    // A symbolic link fails, also to a file that bdm can read.
    std::fs::remove_file(&file).expect("remove the result");
    std::os::unix::fs::symlink(fx.base.join("task.md"), &file).expect("link");
    let output = fx.bdm(&["result", name]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("result.md is a symbolic link"), "{stderr}");
    std::fs::remove_file(&file).expect("remove the link");

    // An exited session keeps its result, and a resume keeps it too.
    std::fs::write(&file, "Final.\n").expect("result");
    fx.bdm_ok(&["stop", name]);
    assert_eq!(fx.bdm_ok(&["result", name]), "Final.\n");
    fx.bdm_ok(&["resume", name, "--size", "100x30"]);
    assert_eq!(fx.bdm_ok(&["result", name]), "Final.\n");
}

/// Writes its arguments to `tmux-calls.log` next to its directory and
/// fails. It replaces tmux on the `PATH` of `bdm`.
const RECORDING_TMUX: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/../tmux-calls.log"
exit 1
"#;

/// Checks that `output` failed with exit status 1, the error `expected` and
/// no stdout.
fn assert_refused(output: &Output, expected: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with(expected), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn send_refuses_a_prompt_file_before_a_tmux_call() {
    let fx = Fixture::without_server();
    write_script(&fx.base.join("bin/tmux"), RECORDING_TMUX);
    let calls = fx.base.join("tmux-calls.log");
    let dir = fx.base.join("prompts");
    std::fs::create_dir_all(&dir).expect("prompt dir");
    let files: [(&str, Vec<u8>, &str); 5] = [
        ("empty.md", Vec::new(), "the prompt is empty\n"),
        ("blank.md", b" \n\t\n".to_vec(), "the prompt is empty\n"),
        (
            "binary.md",
            vec![b'a', 0xff, b'\n'],
            "the prompt is not UTF-8 text\n",
        ),
        (
            "escape.md",
            b"Yes.\x1b[201~\r".to_vec(),
            "the prompt has a control character other than a line break or a tab",
        ),
        (
            "large.md",
            vec![b'x'; 1024 * 1024 + 1],
            "the prompt has more than 1048576 bytes.",
        ),
    ];
    for (file, bytes, problem) in files {
        let path = dir.join(file);
        std::fs::write(&path, bytes).expect("prompt file");
        let path = path.display().to_string();
        let output = fx.bdm(&["send", "bdm-root-project", "--file", &path]);
        let expected = format!("bdm: cannot use the prompt file {path}: {problem}");
        assert_refused(&output, &expected);
    }
    let missing = dir.join("missing.md").display().to_string();
    let output = fx.bdm(&["send", "bdm-root-project", "--file", &missing]);
    assert_refused(
        &output,
        &format!("bdm: cannot read the prompt file {missing}: "),
    );
    let output = fx.bdm_with_input(&["send", "bdm-root-project", "--file", "-"], "");
    let expected = "bdm: cannot use the prompt from stdin: the prompt is empty\n";
    assert_refused(&output, expected);
    assert!(!calls.exists(), "a tmux call");

    // The fake tmux records the calls of a command that opens the runtime.
    fx.bdm(&["ls"]);
    assert!(calls.exists(), "no tmux call");
}

/// The visible text of the pane of `session`.
fn pane_text(fx: &Fixture, session: &str) -> String {
    let output = tmux(&fx.socket)
        .args(["capture-pane", "-p", "-t", session])
        .output()
        .expect("tmux capture-pane");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Captures the pane of `session` until it contains `text`.
fn wait_for_pane(fx: &Fixture, session: &str, text: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let pane = pane_text(fx, session);
        if pane.contains(text) {
            return;
        }
        assert!(Instant::now() < deadline, "no {text:?} in {pane}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn send_gives_a_prompt_only_to_an_idle_session() {
    let fx = Fixture::new();
    fx.bdm_ok(&["start", "--project", "--json", "--size", "100x30"]);
    fx.argv("bdm-root-project");
    std::fs::write(fx.base.join("task.md"), "Review #7.\n").expect("prompt file");
    let task = fx.base.join("task.md").display().to_string();
    let output = bdm_from(
        &fx,
        "bdm-root-project",
        &[
            "start",
            "--project",
            "--agent",
            "codex",
            "--prompt-file",
            &task,
            "--json",
            "--size",
            "100x30",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let name = "bdm-root-project-2";
    fx.argv(name);
    let answer = fx.base.join("answer.md");
    std::fs::write(&answer, "Fix the second finding; keep $HOME.\n").expect("answer");
    let answer = answer.display().to_string();
    let sent = "got: Fix the second finding; keep $HOME.";

    // Codex has no hooks, so the pane rules give its status (ARCHITECTURE
    // 8.6). The fake agent shows no text of a rule, so it is Starting.
    let output = bdm_from(&fx, "bdm-root-project", &["send", name, "--file", &answer]);
    let expected = format!(
        "bdm: the agent session {name} has the status starting. bdm sends a prompt only to \
         an idle agent session. Wait with `bdm wait {name}` first\n"
    );
    assert_refused(&output, &expected);
    // The screen has no Codex header, so a new process gives Idle from 3
    // seconds after the start.
    type_line(&fx, name, "ask codex to do anything");
    wait_for_status(&fx, name, "idle");

    // A helper session cannot send a prompt, also not to itself.
    let output = bdm_from(&fx, name, &["send", name, "--file", &answer]);
    assert_refused(&output, &helper_refusal(name));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!pane_text(&fx, name).contains(sent));

    // The owner sends the prompt: one paste and one Enter.
    let output = bdm_from(&fx, "bdm-root-project", &["send", name, "--file", &answer]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("Sent the prompt to the agent session {name}.\n")
    );
    wait_for_pane(&fx, name, sent);

    // The operator sends from stdin and waits. The pane keeps the idle
    // text, so the wait ends after 5 seconds of Idle.
    let output = fx.bdm_with_input(
        &[
            "send",
            name,
            "--file",
            "-",
            "--wait",
            "--timeout",
            "30",
            "--json",
        ],
        "ask codex to do anything\n",
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        one_json_object(&output),
        serde_json::json!({
            "session": name,
            "status": "idle",
            "exit_code": null,
            "timed_out": false,
            "result_file": null,
        })
    );

    // A dialog: only the operator answers it, and the pane gets no key.
    type_line(&fx, name, "press enter to confirm or esc to cancel");
    wait_for_status(&fx, name, "waiting");
    let before = pane_text(&fx, name);
    let output = fx.bdm(&["send", name, "--file", &answer]);
    let expected = format!(
        "bdm: the agent session {name} has the status waiting: it shows a dialog. \
         Only the operator answers a dialog, so bdm sends no prompt\n"
    );
    assert_refused(&output, &expected);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(pane_text(&fx, name), before);

    // An exited session and a target without a session.
    let status = tmux(&fx.socket)
        .args(["send-keys", "-t", name, "C-d"])
        .status()
        .expect("tmux send-keys");
    assert!(status.success());
    wait_for_status(&fx, name, "exited");
    let output = fx.bdm(&["send", name, "--file", &answer]);
    let expected = format!("bdm: the agent session {name} has the status exited");
    assert_refused(&output, &expected);
    let output = fx.bdm(&["send", "nothing", "--file", &answer]);
    assert_refused(&output, "bdm: no agent session for nothing.");
}

#[test]
fn the_restricted_folder_dialog_of_codex_is_waiting_and_gets_no_prompt() {
    let fx = Fixture::new();
    let stdout = fx.bdm_ok(&[
        "start",
        "--project",
        "--agent",
        "codex",
        "--json",
        "--size",
        "100x30",
    ]);
    let session: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON object");
    let name = session["session"].as_str().expect("session name");
    fx.argv(name);
    let answer = fx.base.join("answer.md");
    std::fs::write(&answer, "Fix the second finding.\n").expect("answer");
    let answer = answer.display().to_string();
    type_line(&fx, name, "ask codex to do anything");
    wait_for_status(&fx, name, "idle");

    // The choices of the dialog in codex-cli 0.180.0 (ARCHITECTURE 8.6).
    type_line(&fx, name, "1. Open restricted");
    type_line(&fx, name, "2. Back to Agent Command Center");
    wait_for_status(&fx, name, "waiting");
    let output = fx.bdm(&["wait", name, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(one_json_object(&output)["status"], "waiting");

    // Only the operator answers the dialog: the pane gets no key.
    let before = pane_text(&fx, name);
    let output = fx.bdm(&["send", name, "--file", &answer]);
    let expected =
        format!("bdm: the agent session {name} has the status waiting: it shows a dialog.");
    assert_refused(&output, &expected);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(pane_text(&fx, name), before);
}

/// The output of the fake `gh pr list` for `bdm prs`: a branch of the bead
/// t-1.2, a fork with the same branch, and a branch without a bead. The
/// fork has the newest change.
const PR_LIST: &str = r#"[
  {"number": 3, "title": "Add the parser", "url": "https://example.test/pull/3",
   "headRefName": "bead/t-1.2", "headRefOid": "abc", "baseRefName": "main",
   "isDraft": false, "isCrossRepository": false, "author": {"login": "test"},
   "reviewDecision": "REVIEW_REQUIRED",
   "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "SUCCESS"}],
   "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-05T09:00:00Z"},
  {"number": 4, "title": "From a fork", "url": "https://example.test/pull/4",
   "headRefName": "bead/t-1.2", "headRefOid": "def", "baseRefName": "main",
   "isDraft": true, "isCrossRepository": true, "author": {"login": "octocat"},
   "reviewDecision": "", "statusCheckRollup": [],
   "updatedAt": "2026-12-05T12:00:00Z", "createdAt": "2026-12-05T11:00:00Z"},
  {"number": 5, "title": "Other work", "url": "https://example.test/pull/5",
   "headRefName": "feature/other", "headRefOid": "123", "baseRefName": "main",
   "isDraft": false, "isCrossRepository": false, "author": {"login": "test"},
   "reviewDecision": "APPROVED", "statusCheckRollup": [{"state": "PENDING"}],
   "updatedAt": "2026-12-04T10:00:00Z", "createdAt": "2026-12-04T09:00:00Z"}
]"#;

/// The keys of a pull request in the output of `bdm prs --json`.
const PR_KEYS: [&str; 16] = [
    "number",
    "title",
    "url",
    "head",
    "head_oid",
    "base",
    "author",
    "draft",
    "cross_repository",
    "review_decision",
    "checks",
    "created_at",
    "updated_at",
    "bead_id",
    "session",
    "review_sessions",
];

#[test]
fn prs_lists_the_open_pull_requests_with_their_beads() {
    let fx = Fixture::without_server();
    std::fs::write(fx.base.join("bin/pr-list.json"), PR_LIST).expect("pr list");

    let value: serde_json::Value =
        serde_json::from_str(&fx.bdm_ok(&["prs", "--json"])).expect("prs json");
    let prs = value.as_array().expect("array");
    let numbers: Vec<u64> = prs.iter().filter_map(|pr| pr["number"].as_u64()).collect();
    assert_eq!(numbers, [4, 3, 5], "the newest change comes first");
    for pr in prs {
        let object = pr.as_object().expect("object");
        assert_eq!(object.len(), PR_KEYS.len(), "{pr}");
        for key in PR_KEYS {
            assert!(object.contains_key(key), "{key} in {pr}");
        }
    }
    let null = serde_json::Value::Null;
    assert_eq!(prs[0]["cross_repository"], true);
    assert_eq!(prs[0]["bead_id"], null, "a fork never links");
    assert_eq!(prs[0]["draft"], true);
    assert_eq!(prs[0]["checks"], null);
    assert_eq!(prs[0]["review_decision"], null);
    assert_eq!(prs[1]["bead_id"], "t-1.2");
    assert_eq!(prs[1]["head"], "bead/t-1.2");
    assert_eq!(prs[1]["head_oid"], "abc");
    assert_eq!(prs[1]["author"], "test");
    assert_eq!(prs[1]["review_decision"], "review_required");
    assert_eq!(prs[1]["checks"], "passing");
    assert_eq!(prs[1]["created_at"], "2026-12-05T09:00:00Z");
    assert_eq!(prs[1]["updated_at"], "2026-12-05T10:00:00Z");
    assert_eq!(prs[1]["session"], null);
    assert_eq!(prs[1]["review_sessions"], serde_json::json!([]));
    assert_eq!(prs[2]["bead_id"], null);
    assert_eq!(prs[2]["checks"], "pending");

    let table = fx.bdm_ok(&["prs"]);
    let lines: Vec<Vec<&str>> = table
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(lines.len(), 4, "{table}");
    assert_eq!(
        lines[0],
        ["#", "CHECKS", "REVIEW", "BEAD", "AGENTS", "TITLE"],
        "{table}"
    );
    assert_eq!(
        lines[2],
        [
            "#3", "passing", "required", "t-1.2", "-", "Add", "the", "parser"
        ],
        "{table}"
    );

    // The pull requests of the gh user, also with ui.pull_requests = "off".
    // --all gives all authors.
    fx.bdm_ok(&["prs", "--all"]);
    let config_file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&config_file).expect("config file");
    let off = format!("{config}[ui]\npull_requests = \"off\"\n");
    std::fs::write(&config_file, off).expect("config file");
    fx.bdm_ok(&["prs", "--json"]);
    let calls = std::fs::read_to_string(fx.base.join("bin/gh-calls.log")).expect("gh calls");
    let mine: Vec<bool> = calls
        .lines()
        .map(|line| line.ends_with(" --author @me"))
        .collect();
    assert_eq!(mine, [true, true, false, true], "{calls}");
}

/// A `PATH` without `gh`: `dir` with a link to `tmux`, then the directories
/// of the `PATH` that have no `gh`.
fn path_without_gh(dir: &Path) -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let tmux = dirs
        .iter()
        .map(|dir| dir.join("tmux"))
        .find(|file| file.is_file())
        .expect("tmux on the PATH");
    std::fs::create_dir_all(dir).expect("directory");
    std::os::unix::fs::symlink(&tmux, dir.join("tmux")).expect("link to tmux");
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(
        dirs.into_iter()
            .filter(|dir| dir.join("gh").symlink_metadata().is_err()),
    );
    std::env::join_paths(paths).expect("PATH")
}

#[test]
fn prs_without_gh_exits_with_1_and_names_gh() {
    let fx = Fixture::without_server();
    let path = path_without_gh(&fx.base.join("no-gh"));
    let output = fx
        .command(&["prs", "--json"])
        .env("PATH", path)
        .output()
        .expect("run bdm");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "bdm: cannot list the pull requests: gh is not installed. \
         Install gh and run `gh auth login`\n"
    );
}

/// A session record of the bead `bead` with a worktree on `branch`, or a
/// review session of the pull request `review` in a detached worktree.
fn session_record(
    name: &str,
    bead: &str,
    agent: &str,
    branch: &str,
    review: Option<u64>,
) -> AgentSession {
    AgentSession {
        name: name.to_owned(),
        bead_id: bead.to_owned(),
        agent: agent.to_owned(),
        workdir: PathBuf::from("/repo"),
        agent_session_id: None,
        created_at: "2026-12-05T08:00:00Z".parse().expect("time"),
        resumed_at: None,
        start_prompt: false,
        ended_at: None,
        exit_code: None,
        review: review.map(|number| Review {
            number,
            url: format!("https://example.test/pull/{number}"),
            head_oid: "abc".to_owned(),
        }),
        branch_review: None,
        validation: None,
        reading: None,
        worktree: Some(Worktree {
            path: PathBuf::from("/repo/.bdm/worktrees").join(name),
            branch: branch.to_owned(),
            chosen: !branch.is_empty() && !branch.starts_with("bead/"),
        }),
        wrapper: None,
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

#[test]
fn prs_shows_the_session_and_the_review_sessions_of_the_records() {
    let fx = Fixture::without_server();
    std::fs::write(fx.base.join("bin/pr-list.json"), PR_LIST).expect("pr list");
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store = SessionStore::for_workspace(&paths, &fx.project.join(".beads"));
    store
        .update(|sessions| {
            sessions.extend([
                session_record("bdm-t-1_2", "t-1.2", "claude", "bead/t-1.2", None),
                session_record("bdm-pr3-project", "t-1.2", "codex", "", Some(3)),
                session_record("bdm-other", "t-2", "claude", "feature/other", None),
            ]);
        })
        .expect("session records");

    // No tmux session exists, so each session has exited.
    let value: serde_json::Value =
        serde_json::from_str(&fx.bdm_ok(&["prs", "--json"])).expect("prs json");
    let null = serde_json::Value::Null;
    let numbers: Vec<u64> = value
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|pr| pr["number"].as_u64())
        .collect();
    assert_eq!(numbers, [4, 3, 5]);
    assert_eq!(value[0]["session"], null, "a fork never links");
    assert_eq!(value[0]["review_sessions"], serde_json::json!([]));
    assert_eq!(value[1]["bead_id"], "t-1.2");
    assert_eq!(value[1]["session"], "bdm-t-1_2");
    assert_eq!(
        value[1]["review_sessions"],
        serde_json::json!([{"session": "bdm-pr3-project", "agent": "codex", "status": "exited"}])
    );
    // The record of a branch that the operator chose gives the bead.
    assert_eq!(value[2]["bead_id"], "t-2");
    assert_eq!(value[2]["session"], "bdm-other");

    let table = fx.bdm_ok(&["prs"]);
    let row = table.lines().nth(2).unwrap_or_default();
    assert!(
        row.contains("bdm-t-1_2 (exited), bdm-pr3-project (exited)"),
        "{table}"
    );
}

#[test]
fn an_error_of_bd_shows_its_hidden_characters() {
    use beadmux_core::{NORMAL, SAMPLES};
    let fx = Fixture::without_server();
    std::fs::rename(fx.base.join("bd"), fx.base.join("bd-real")).expect("rename bd");
    write_script(&fx.base.join("bd"), FAILING_BD);
    let error_of = |text: &str| {
        std::fs::write(fx.base.join("bd-error"), format!("Error: {text}\n")).expect("bd-error");
        let output = fx.bdm(&["beads"]);
        assert!(!output.status.success());
        String::from_utf8(output.stderr).expect("utf-8 stderr")
    };
    // A joiner is hidden only at the end of a word.
    let raw: String = SAMPLES.iter().map(|c| format!("a{c} b")).collect();
    let shown: String = SAMPLES
        .iter()
        .map(|c| format!("a{} b", c.escape_unicode()))
        .collect();
    let error = error_of(&raw);
    assert!(error.contains(&shown), "{error}");
    let error = error_of(&format!("\u{1b}[31m{NORMAL}"));
    assert!(error.contains(NORMAL), "{error}");
    assert!(!error.contains('\u{1b}'), "{error:?}");
}

#[test]
fn course_reads_and_rejected_starts_do_not_launch_or_write() {
    let fx = Fixture::without_server();
    let marker = fx.base.join("unexpected");
    let trap = format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display());
    write_script(&fx.base.join("agent.sh"), &trap);
    write_script(&fx.base.join("bin/tmux"), &trap);
    let list = fx.bdm_ok(&["course", "list"]);
    assert!(list.contains("Local implementation"));
    assert!(list.contains("verify-completeness"));
    let preview = fx.bdm_ok(&[
        "course",
        "preview",
        "--bead",
        "t-1",
        "--navpoint",
        "read-bead",
        "--json",
    ]);
    let plan: serde_json::Value = serde_json::from_str(&preview).unwrap();
    assert_eq!(plan["course"]["navpoints"].as_array().unwrap().len(), 1);
    assert_eq!(plan["inputs"]["bead"], "t-1");
    assert_eq!(plan["branch"], "bead/t-1");
    assert!(
        fx.bdm_ok(&[
            "course",
            "preview",
            "--linear",
            "eng-1",
            "--navpoint",
            "import-linear"
        ])
        .contains("ENG-1")
    );
    for args in [
        vec!["status", "voyage-123456789abc"],
        vec!["start", "--bead", "t-1", "--navpoint", "check-ci"],
        vec![
            "start",
            "--simulate",
            "--bead",
            "t-1",
            "--navpoint",
            "verify-completeness",
        ],
        vec![
            "start",
            "--simulate",
            "--linear",
            "eng-1",
            "--navpoint",
            "read-bead",
        ],
        vec![
            "start",
            "--simulate",
            "--bead",
            "t-1",
            "--navpoint",
            "unknown",
        ],
    ] {
        let mut command = vec!["course", "--json"];
        command.extend_from_slice(&args);
        let output = fx.bdm(&command);
        assert!(!output.status.success());
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(error["error"].is_string());
    }
    assert_eq!(fx.bdm_ok(&["course", "history", "--json"]).trim(), "[]");
    assert!(!marker.exists());
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data").exists());
}

// Keep the detached process and its argv. Substitute only the tmux server,
// so the test also works in a sandbox without Unix sockets.
fn course_fixture() -> Fixture {
    let fx = Fixture::without_server();
    write_script(
        &fx.base.join("bin/tmux"),
        r#"#!/bin/sh
case "$*" in
  *-V*) echo "tmux 3.5a" ;;
  *list-panes*) exit 0 ;;
  *new-session*)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      if [ "$1" = "-e" ]; then shift; export "$1"; fi
      shift
    done
    shift
    [ "$2" = "--socket" ] && [ "$4" = course ] && [ "$5" = drive ] && [ "$8" = ";" ] || exit 1
    "$1" "$2" "$3" "$4" "$5" "$6" "$7" </dev/null >"$BDM_DATA_DIR/$6.log" 2>&1 &
    ;;
  *) exit 1 ;;
esac
"#,
    );
    fx
}

#[test]
fn course_driver_continues_after_start_returns_and_status_never_relaunches_it() {
    let fx = course_fixture();
    let revision = format!("pushed-commit={}", "a".repeat(40));
    let args = [
        "course",
        "start",
        "--simulate",
        "--navpoint",
        "check-ci",
        "--input",
        &revision,
        "--bead",
        "t-1",
        "--json",
    ];
    let rejected = fx
        .command(&args)
        .env("BDM_SESSION", "bdm-unknown")
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(fx.bdm_ok(&["course", "history", "--json"]).trim(), "[]");
    let started: serde_json::Value = serde_json::from_str(&fx.bdm_ok(&args)).unwrap();
    let id = started["start"]["id"].as_str().unwrap();
    assert_eq!(started["progress"]["state"], "starting");
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store =
        beadmux_core::course::CourseStore::for_workspace(&paths, &fx.project.join(".beads"));
    let deadline = Instant::now() + WAIT;
    loop {
        let p = store.status(id).expect("voyage status").progress;
        if p.state == beadmux_core::course::runner::State::Waiting {
            assert_eq!(p.reason.as_deref(), Some("simulated CI"));
            assert!(p.outstanding.is_some());
            break;
        }
        assert!(Instant::now() < deadline, "{p:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    wait_for_course(&store, id, beadmux_core::course::runner::State::Completed);
    let file = store.voyage_dir(id).unwrap().join("progress.json");
    let before = std::fs::read(&file).unwrap();
    let status: serde_json::Value =
        serde_json::from_str(&fx.bdm_ok(&["course", "status", id, "--json"])).unwrap();
    assert_eq!(status["progress"]["state"], "completed");
    assert_eq!(status["progress"]["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(
        status["progress"]["attempts"][0]["evidence"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(fx.bdm_ok(&["course", "history"]).contains(id));
    assert_eq!(std::fs::read(file).unwrap(), before);
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/argv").exists());
}

/// The remote is a name without a server: the driver holds before each call to it.
#[test]
fn course_start_needs_a_permission_to_publish_and_holds_without_evidence() {
    let fx = course_fixture();
    let bd = std::fs::read_to_string(fx.base.join("bd")).unwrap();
    let closed = bd.replace(r#""status": "open""#, r#""status": "closed""#);
    write_script(&fx.base.join("bd"), &closed);
    git(&fx.project, &["init", "-q", "-b", "main"]);
    git(
        &fx.project,
        &["commit", "-q", "--allow-empty", "-m", "start"],
    );
    git(&fx.project, &["branch", "bead/t-1"]);
    let url = "git@github.test:acme/app.git";
    git(&fx.project, &["remote", "add", "origin", url]);
    let commit = git(&fx.project, &["rev-parse", "bead/t-1"]);
    let commit = format!("commit={}", commit.trim());
    let run = |command: &str, more: &[&str]| {
        let mut args = vec![
            "course",
            command,
            "--navpoint",
            "push-branch",
            "--bead",
            "t-1",
        ];
        args.extend(["--target", "development", "--input", &commit]);
        args.extend([
            "--input",
            "completeness=review-1",
            "--input",
            "tests=checks-1",
        ]);
        args.extend(more);
        fx.bdm(&args)
    };
    let remote = [
        "--publish-remote",
        "origin",
        "--publish-path",
        "src",
        "--accept-commits",
    ];
    for (more, text) in [
        (vec![], "--publish-remote"),
        (vec!["--yes"], "--publish-remote"),
        (vec!["--simulate"], "a simulation cannot publish"),
        (
            [&remote[..], &["--simulate"]].concat(),
            "a simulation cannot publish",
        ),
        // No terminal answers the question.
        (remote.to_vec(), "--yes"),
        ([&remote[..], &["--json"]].concat(), "--yes"),
        // The bead has no expected paths.
        (vec!["--publish-remote", "origin", "--yes"], "permission"),
        ([&remote[..], &["--allow-draft", "--yes"]].concat(), "draft"),
    ] {
        let output = run("start", &more);
        assert!(!output.status.success(), "{more:?}");
        let error = [output.stdout, output.stderr].concat();
        let error = String::from_utf8_lossy(&error);
        assert!(error.contains(text), "{more:?}: {error}");
    }
    assert_eq!(fx.bdm_ok(&["course", "history", "--json"]).trim(), "[]");

    let preview = run("preview", &remote);
    let preview = String::from_utf8(preview.stdout).unwrap();
    for text in ["push-branch", "bead/t-1", url, "development", "src"] {
        assert!(preview.contains(text), "{text}: {preview}");
    }
    let started = run("start", &[&remote[..], &["--yes", "--json"]].concat());
    let error = String::from_utf8_lossy(&started.stderr);
    assert!(started.status.success(), "{error}");
    let started: serde_json::Value = serde_json::from_slice(&started.stdout).unwrap();
    let id = started["start"]["id"].as_str().unwrap();
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store =
        beadmux_core::course::CourseStore::for_workspace(&paths, &fx.project.join(".beads"));
    let held = wait_for_course(&store, id, beadmux_core::course::runner::State::Decision);
    let question = held.question.unwrap().text;
    assert!(
        question.contains("not a reference to evidence"),
        "{question}"
    );
    let status = fx.bdm_ok(&["course", "status", id, "--json"]);
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["permission"]["authority"]["target"], "development");
    assert!(
        fx.bdm_ok(&["course", "status", id])
            .contains("Permitted by")
    );
    assert!(!fx.base.join("bin/gh-calls.log").exists());

    // The driver reads the evaluator setting again at a retry.
    let file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        format!("{config}[promote.evaluator]\nenabled = true\n"),
    )
    .unwrap();
    let preview = String::from_utf8(run("preview", &remote).stdout).unwrap();
    assert!(preview.contains("promote.evaluator is on"), "{preview}");
    fx.bdm_ok(&["course", "retry", id, "push-branch"]);
    let deadline = Instant::now() + WAIT;
    loop {
        let question = store.status(id).unwrap().progress.question;
        if question.is_some_and(|q| q.text.contains("promote.evaluator is on")) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_course(
    store: &beadmux_core::course::CourseStore,
    id: &str,
    state: beadmux_core::course::runner::State,
) -> beadmux_core::course::runner::Progress {
    let deadline = Instant::now() + WAIT;
    loop {
        let p = store.status(id).expect("voyage status").progress;
        if p.state == state {
            return p;
        }
        assert!(Instant::now() < deadline, "{p:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn course_waits_for_a_shared_slot_and_holds_only_its_issue() {
    use beadmux_core::course::runner::State;
    let fx = course_fixture();
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let workspace = fx.project.join(".beads");
    let store = beadmux_core::course::CourseStore::for_workspace(&paths, &workspace);
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(paths.config_file())
        .unwrap();
    writeln!(
        config,
        r#"
[queue]
max_agents = 1
need_mib = 0

[[delegate.checks]]
name = "never-run"
command = ["false"]"#
    )
    .unwrap();
    std::fs::create_dir_all(paths.slots_dir()).unwrap();
    let slot = std::fs::File::create(paths.slots_dir().join("another-project-0")).unwrap();
    slot.lock().unwrap();
    let args = ["course", "start", "--simulate", "--bead", "t-1", "--json"];
    let started: serde_json::Value = serde_json::from_str(&fx.bdm_ok(&args)).unwrap();
    let id = started["start"]["id"].as_str().unwrap();
    let p = wait_for_course(&store, id, State::Waiting);
    assert!(p.attempts.is_empty());
    assert_eq!(p.outstanding, None);
    let competing = fx.bdm(&["course", "drive", id, workspace.to_str().unwrap()]);
    assert!(!competing.status.success());
    assert!(String::from_utf8_lossy(&competing.stderr).contains("another process runs"));
    assert!(!fx.bdm(&args).status.success());
    let refused = fx.bdm(&["start", "t-1", "--no-worktree", "--no-sandbox"]);
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(id),
        "{refused:?}"
    );
    let other = fx.bdm_ok(&[
        "course",
        "start",
        "--simulate",
        "--navpoint",
        "import-linear",
        "--linear",
        "ENG-1",
        "--json",
    ]);
    let other: serde_json::Value = serde_json::from_str(&other).unwrap();
    let imported = wait_for_course(
        &store,
        other["start"]["id"].as_str().unwrap(),
        State::Completed,
    );
    assert_eq!(imported.attempts.len(), 1);
    assert_eq!(store.owners().unwrap()["t-1"], id);
    slot.unlock().unwrap();
    let done = wait_for_course(&store, id, State::Completed);
    assert_eq!(done.attempts.len(), 4);
    assert!(done.attempts.iter().all(|a| a.number == 1));
    assert!(store.owners().unwrap().is_empty());
    let preview = fx.bdm_ok(&[
        "course", "preview", "--reuse", id, "--bead", "t-2", "--json",
    ]);
    let preview: serde_json::Value = serde_json::from_str(&preview).unwrap();
    assert_eq!(preview["inputs"], serde_json::json!({"bead": "t-2"}));
    assert_eq!(preview["course"], started["start"]["course"]);
    assert_eq!(store.history().unwrap().len(), 2);
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/argv").exists());
}

#[test]
fn course_controls_pause_answer_and_hand_off_a_detached_voyage() {
    use beadmux_core::course::runner::State;
    let fx = course_fixture();
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store =
        beadmux_core::course::CourseStore::for_workspace(&paths, &fx.project.join(".beads"));
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(paths.config_file())
        .unwrap();
    writeln!(config, "\n[queue]\nmax_agents = 1\nneed_mib = 0").unwrap();
    // The voyage waits for the slot of another project.
    std::fs::create_dir_all(paths.slots_dir()).unwrap();
    let slot = std::fs::File::create(paths.slots_dir().join("another-project-0")).unwrap();
    slot.lock().unwrap();
    let start = |bead| {
        let args = [
            "course",
            "start",
            "--simulate",
            "--navpoint",
            "read-bead",
            "--bead",
            bead,
            "--json",
        ];
        let started: serde_json::Value = serde_json::from_str(&fx.bdm_ok(&args)).unwrap();
        started["start"]["id"].as_str().unwrap().to_owned()
    };
    let id = start("t-1");
    wait_for_course(&store, &id, State::Waiting);
    let agent = fx
        .command(&["course", "pause", &id])
        .env("BDM_SESSION", "bdm-unknown")
        .output()
        .unwrap();
    assert!(!agent.status.success());
    assert_eq!(store.status(&id).unwrap().hold, None);
    let paused = fx.bdm_ok(&["course", "pause", &id, "--reason", "wait for me"]);
    assert!(paused.contains("wait for me"), "{paused}");
    let p = wait_for_course(&store, &id, State::Paused);
    assert!(p.attempts.is_empty());
    assert_eq!(store.owners().unwrap()["t-1"], id);

    // A question on the voyage, as after a failure of a real action.
    let file = store.voyage_dir(&id).unwrap().join("progress.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let question = "00000000-0000-4000-8000-000000000001";
    record["state"] = "decision".into();
    record["question"] = serde_json::json!({
        "id": question, "cause": "unclear", "navpoint": "read-bead", "attempt": null,
        "operation": null, "text": "page or API?", "evidence": ["src/login.rs"],
        "revision": {"issue": null, "commit": null}, "asked_at": record["updated_at"],
        "place": "voyage", "answer": null,
    });
    std::fs::write(&file, record.to_string()).unwrap();
    let status = fx.bdm_ok(&["course", "status", &id]);
    for part in ["page or API?", "src/login.rs", "take-over", question] {
        assert!(status.contains(part), "{status}");
    }
    assert!(!fx.bdm(&["course", "resume", &id]).status.success());
    let other = "00000000-0000-4000-8000-000000000002";
    let answer = |question| {
        fx.bdm(&["course", "answer", &id, question, "--option", "retry"])
            .status
            .success()
    };
    assert!(!answer(other));
    assert!(answer(question));
    // The pause is still there: an answer does not end it.
    slot.unlock().unwrap();
    let p = wait_for_course(&store, &id, State::Paused);
    assert!(p.attempts.is_empty());
    fx.bdm_ok(&["course", "resume", &id]);
    let done = wait_for_course(&store, &id, State::Completed);
    assert_eq!(done.attempts.len(), 1);
    assert!(!fx.bdm(&["course", "take-over", &id]).status.success());

    slot.lock().unwrap();
    let id = start("t-2");
    wait_for_course(&store, &id, State::Waiting);
    fx.bdm_ok(&["course", "take-over", &id]);
    slot.unlock().unwrap();
    let ended = wait_for_course(&store, &id, State::HandedOff);
    assert!(ended.attempts.is_empty());
    assert_eq!(ended.branch.as_deref(), Some("bead/t-2"));
    assert!(store.owners().unwrap().is_empty());
    assert!(!fx.bdm(&["course", "resume", &id]).status.success());
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/argv").exists());
}

#[test]
fn a_real_course_start_waits_for_a_slot_before_the_claim() {
    use beadmux_core::course::runner::State;
    use beadmux_core::course::{Course, Fact, FailureRules, NavpointDef};
    use beadmux_core::delegate::StepCaller;
    let fx = course_fixture();
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store =
        beadmux_core::course::CourseStore::for_workspace(&paths, &fx.project.join(".beads"));
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(paths.config_file())
        .unwrap();
    writeln!(config, "\n[queue]\nmax_agents = 1\nneed_mib = 0").unwrap();
    writeln!(
        config,
        "\n[[delegate.checks]]\nname = \"test\"\ncommand = [\"true\"]"
    )
    .unwrap();
    std::fs::create_dir_all(paths.slots_dir()).unwrap();
    let slot = std::fs::File::create(paths.slots_dir().join("another-project-0")).unwrap();
    slot.lock().unwrap();
    let args = [
        "course",
        "start",
        "--navpoint",
        "implement",
        "--bead",
        "t-1",
    ];
    let refused = |output: Output, text: &str| {
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(error.contains(text), "expected: {text}");
    };
    let agent = fx.command(&args).env("BDM_SESSION", "bdm-unknown").output();
    refused(agent.unwrap(), "only the operator");
    refused(fx.bdm(&[&["--no-sandbox"], &args[..]].concat()), "sandbox");
    // A check of a commit runs code of an agent, so it needs the sandbox.
    for action in ["verify-completeness", "run-tests"] {
        let commit = format!("commit={}", "a".repeat(40));
        let start = ["course", "start", "--navpoint", action, "--bead", "t-1"];
        let start = [&["--no-sandbox"], &start[..], &["--input", &commit]].concat();
        refused(fx.bdm(&start), "only in the sandbox");
    }
    let mut known = Course::new("Read then implement", [Fact::Bead]);
    for (at, action) in ["read-bead", "implement"].iter().enumerate() {
        known.insert(at, NavpointDef::plain(action), FailureRules::default());
    }
    store
        .save_course(&StepCaller::Operator, &known, None)
        .unwrap();
    // The preview shows the two orders of the CI and the pull request.
    let orders = [
        (
            "Branch CI before PR",
            "push the branch → wait for the CI of the branch → open the PR",
        ),
        (
            "Draft PR before CI",
            "push the branch → open the draft PR → wait for the CI of the PR → mark the same PR \
             ready",
        ),
    ];
    for (name, order) in orders {
        let preview = ["course", "preview", "--course", name, "--bead", "t-1"];
        let preview = fx.bdm_ok(&[&preview[..], &["--target", "main"]].concat());
        assert!(preview.contains(order), "{preview}");
    }
    let preview = fx.bdm(&[
        "course",
        "preview",
        "--course",
        &known.name,
        "--bead",
        "t-1",
    ]);
    let preview = String::from_utf8_lossy(&preview.stdout).into_owned();
    assert!(preview.contains("can run without --simulate"));
    assert!(preview.contains("starts a worker"));
    assert!(store.history().unwrap().is_empty());

    let preview = fx.bdm_ok(&[
        "course",
        "preview",
        "--navpoint",
        "implement",
        "--bead",
        "t-1",
    ]);
    assert!(!preview.contains("CI order"));
    let started = fx.bdm_ok(&[&args[..], &["--json"]].concat());
    let started: serde_json::Value = serde_json::from_str(&started).unwrap();
    let id = started["start"]["id"].as_str().unwrap();
    assert_eq!(started["progress"]["simulation"], false);
    let waiting = wait_for_course(&store, id, State::Waiting);
    assert!(waiting.attempts.is_empty());
    assert!(!fx.base.join("bd-updates.log").exists());
    refused(fx.bdm(&["start", "t-1"]), id);
    fx.bdm_ok(&["course", "take-over", id]);
    wait_for_course(&store, id, State::HandedOff);
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/argv").exists());
    slot.unlock().unwrap();
}

/// `bdm-bridge` reads this output each 15 seconds.
/// The fake `gh` of [`a_real_ci_check_needs_no_slot_and_no_permission`]. It
/// accepts only reads.
const CI_GH: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/gh-calls.log"
case "$*" in
  "pr list"*) echo "[]" ;;
  "api graphql"*) cat "$(dirname "$0")/checks.json" ;;
  *) exit 1 ;;
esac
"#;

#[test]
fn a_real_ci_check_needs_no_slot_and_no_permission() {
    use beadmux_core::course::runner::State;
    let fx = course_fixture();
    git(&fx.project, &["init", "-q", "-b", "main"]);
    let commit = ["commit", "-q", "--allow-empty", "-m", "start"];
    git(&fx.project, &commit);
    git(&fx.project, &["branch", "bead/t-1"]);
    let url = "git@github.test:acme/app.git";
    git(&fx.project, &["remote", "add", "origin", url]);
    let head = git(&fx.project, &["rev-parse", "bead/t-1"]);
    let head = head.trim();
    // The fake `ssh` serves the project itself as the remote.
    let ssh = fx.base.join("bin/ssh");
    let serve = format!(
        "#!/bin/sh\nexec git upload-pack '{}'\n",
        fx.project.display()
    );
    write_script(&ssh, &serve);
    git(
        &fx.project,
        &["config", "core.sshCommand", ssh.to_str().unwrap()],
    );
    git(&fx.project, &["config", "ssh.variant", "ssh"]);
    write_script(&fx.base.join("bin/gh"), CI_GH);
    let answer = serde_json::json!({"data": {"repository": {"object": {
        "oid": head, "checkSuites": {"totalCount": 0, "nodes": []},
        "statusCheckRollup": {"contexts": {"totalCount": 1, "nodes": [{
            "__typename": "StatusContext", "context": "build", "state": "FAILURE",
            "targetUrl": "https://ci.test/7", "description": "2 tests failed",
        }]}},
    }}}});
    std::fs::write(fx.base.join("bin/checks.json"), answer.to_string()).unwrap();
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store =
        beadmux_core::course::CourseStore::for_workspace(&paths, &fx.project.join(".beads"));
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(fx.base.join("config/config.toml"))
        .unwrap();
    writeln!(config, "\n[queue]\nmax_agents = 1\nneed_mib = 0").unwrap();
    std::fs::create_dir_all(paths.slots_dir()).unwrap();
    let slot = std::fs::File::create(paths.slots_dir().join("another-project-0")).unwrap();
    slot.lock().unwrap();

    let pushed = format!("pushed-commit={head}");
    let start = ["course", "start", "--navpoint", "check-ci", "--bead", "t-1"];
    let started = fx.bdm_ok(&[&start[..], &["--input", &pushed, "--json"]].concat());
    let started: serde_json::Value = serde_json::from_str(&started).unwrap();
    let id = started["start"]["id"].as_str().unwrap();
    let failed = wait_for_course(&store, id, State::Failed);
    let reason = failed.reason.unwrap();
    assert!(reason.contains("build: failure"), "{reason}");
    let status = fx.bdm_ok(&["course", "status", id]);
    for text in ["2 tests failed", "https://ci.test/7", head] {
        assert!(status.contains(text), "{text}: {status}");
    }
    let status = fx.bdm_ok(&["course", "status", id, "--json"]);
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["ci"][0]["found"]["checks"][0]["state"], "failed");
    assert!(status["permission"].is_null());
    let calls = std::fs::read_to_string(fx.base.join("bin/gh-calls.log")).unwrap();
    assert!(
        calls
            .lines()
            .all(|c| c.starts_with("pr list") || c.starts_with("api graphql"))
    );
    assert!(!fx.base.join("bd-updates.log").exists());
}

#[test]
fn the_summary_of_the_voyages_needs_no_tmux_and_writes_nothing() {
    let fx = course_fixture();
    let files = |dir: &std::path::Path| {
        let mut found = std::collections::BTreeSet::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                }
                found.insert(entry.path());
            }
        }
        found
    };
    let before = files(&fx.base.join("data"));
    let output = fx
        .command(&["course", "summary", "--json"])
        .env("BDM_SESSION", "bdm-unknown")
        .output()
        .unwrap();
    assert!(output.status.success());
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let wanted = serde_json::json!({
        "version": 1, "voyages": [], "more": 0, "finished": 0, "failed": 0, "unreadable": 0,
    });
    assert_eq!(summary, wanted);
    let text = fx.bdm_ok(&["course", "summary"]);
    assert!(text.contains("No running or waiting voyages"), "{text}");
    assert_eq!(files(&fx.base.join("data")), before);
    // An older bdm has no such command. The bridge knows it from this code.
    let old = fx.bdm(&["course", "no-such-command", "--json"]);
    assert_eq!(old.status.code(), Some(2));
}

/// Each file below `dir`, with its content.
fn tree(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.insert(path.clone(), Vec::new());
                dirs.push(path);
            } else {
                found.insert(path.clone(), std::fs::read(path).unwrap_or_default());
            }
        }
    }
    found
}

#[test]
fn a_preview_and_the_workflow_list_start_nothing_and_write_nothing() {
    let fx = course_fixture();
    // An agent session can read them too.
    let run = |args: &[&str], caller: &str| {
        let output = fx.command(args).env("BDM_SESSION", caller).output();
        let output = output.expect("run bdm");
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{args:?}: {error}");
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    };
    let read = |args: &[&str]| run(args, "");
    let before = tree(&fx.base);

    let plan = read(&["start", "t-1", "--preview"]);
    for text in [
        "Bead: t-1",
        "Agent: claude",
        "Finish at: ",
        "Nothing started.",
    ] {
        assert!(plan.contains(text), "{text}: {plan}");
    }
    let plan = [
        "start",
        "t-1",
        "--preview",
        "--agent",
        "codex",
        "--model",
        "m",
        "--json",
    ];
    let plan: serde_json::Value = serde_json::from_str(&read(&plan)).unwrap();
    assert_eq!(
        (&plan["bead_id"], &plan["agent"], &plan["model"]),
        (&"t-1".into(), &"codex".into(), &"m".into())
    );
    assert!(plan["finish"].is_object(), "{plan}");

    // The old and the new form give the same plan.
    let name = "Check requirements";
    let new = ["start", "t-1", "--workflow", name, "--preview", "--json"];
    let old = [
        "course", "preview", "--bead", "t-1", "--course", name, "--json",
    ];
    assert_eq!(read(&new), run(&old, "bdm-unknown"));
    let new = [
        "start",
        "--linear",
        "eng-1",
        "--step",
        "import-linear",
        "--preview",
    ];
    let old = [
        "course",
        "preview",
        "--linear",
        "eng-1",
        "--navpoint",
        "import-linear",
    ];
    assert_eq!(run(&new, "bdm-unknown"), read(&old));

    let list = read(&["workflow", "list"]);
    for text in [name, "Local implementation", "verify-completeness"] {
        assert!(list.contains(text), "{text}: {list}");
    }
    let list: serde_json::Value =
        serde_json::from_str(&read(&["workflow", "list", "--json"])).unwrap();
    let old: serde_json::Value =
        serde_json::from_str(&read(&["course", "list", "--json"])).unwrap();
    assert_eq!(list["steps"], old["navpoints"]);
    for (new, old) in list["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .zip(old["courses"].as_array().unwrap())
    {
        let name = new["name"].as_str().unwrap();
        assert_eq!(new["name"], old["name"]);
        let shown = read(&["workflow", "show", name, "--json"]);
        let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
        assert_eq!(shown["steps"], old["navpoints"]);
        assert_eq!(shown["is_step"], false);
    }
    let step = read(&["workflow", "show", "check-ci"]);
    assert!(step.contains("--step \"check-ci\" --preview"), "{step}");
    let unknown = fx.bdm(&["workflow", "show", "nope"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("bdm workflow list"));

    read(&["decisions", "list", "--json"]);

    let after = tree(&fx.base);
    let changed: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    assert!(changed.is_empty(), "{changed:?}");
}

/// The new commands on a run that the older `bdm course` knows too.
#[test]
fn bdm_start_and_bdm_run_do_the_work_of_the_course_commands() {
    use beadmux_core::course::runner::State;
    let fx = course_fixture();
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store =
        beadmux_core::course::CourseStore::for_workspace(&paths, &fx.project.join(".beads"));
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(paths.config_file())
        .unwrap();
    writeln!(config, "\n[queue]\nmax_agents = 1\nneed_mib = 0").unwrap();
    std::fs::create_dir_all(paths.slots_dir()).unwrap();
    let slot = std::fs::File::create(paths.slots_dir().join("another-project-0")).unwrap();
    slot.lock().unwrap();
    let args = [
        "start",
        "t-1",
        "--step",
        "read-bead",
        "--simulate",
        "--json",
    ];
    let as_agent = |args: &[&str]| {
        let output = fx.command(args).env("BDM_SESSION", "bdm-unknown").output();
        let output = output.unwrap();
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {error}");
        error
    };
    let error = as_agent(&args);
    assert!(error.contains("only the operator"), "{error}");
    assert_eq!(fx.bdm_ok(&["course", "history", "--json"]).trim(), "[]");

    let started: serde_json::Value = serde_json::from_str(&fx.bdm_ok(&args)).unwrap();
    assert_eq!(started["progress"]["simulation"], true);
    let id = started["start"]["id"].as_str().unwrap();
    wait_for_course(&store, id, State::Waiting);
    // A yes is no permission.
    as_agent(&["run", "pause", id]);
    as_agent(&["run", "take-over", id, "--yes"]);
    assert_eq!(store.status(id).unwrap().hold, None);
    fx.bdm_ok(&["run", "pause", id]);
    wait_for_course(&store, id, State::Paused);

    let file = store.voyage_dir(id).unwrap().join("progress.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let question = "00000000-0000-4000-8000-000000000001";
    record["state"] = "decision".into();
    record["question"] = serde_json::json!({
        "id": question, "cause": "unclear", "navpoint": "read-bead", "attempt": null,
        "operation": null, "text": "page or API?", "evidence": [],
        "revision": {"issue": null, "commit": null}, "asked_at": record["updated_at"],
        "place": "voyage", "answer": null,
    });
    std::fs::write(&file, record.to_string()).unwrap();
    let before = std::fs::read(&file).unwrap();
    let shown = fx.bdm_ok(&["run", "answer", id]);
    let command = format!("bdm run answer {id} --question {question}");
    assert!(
        shown.contains("page or API?") && shown.contains(&command),
        "{shown}"
    );
    assert!(fx.bdm_ok(&["run", "status", id]).contains(&command));
    as_agent(&["run", "answer", id, "--option", "retry"]);
    let other = ["run", "answer", id, "--question", "x", "--option", "retry"];
    assert!(!fx.bdm(&other).status.success());
    assert_eq!(std::fs::read(&file).unwrap(), before);
    fx.bdm_ok(&[
        "run", "answer", id, "--option", "retry", "--text", "the API",
    ]);
    slot.unlock().unwrap();
    wait_for_course(&store, id, State::Paused);

    let refused = |args: &[&str], text: &str| {
        let before = std::fs::read(&file).unwrap();
        let output = fx.bdm(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {error}");
        assert!(error.contains(text), "{args:?}: {error}");
        assert_eq!(std::fs::read(&file).unwrap(), before, "{args:?}");
    };
    // No terminal answers the question.
    refused(&["run", "resume", id], "--yes");
    refused(
        &["run", "resume", id, "--attempt", "old", "--yes"],
        "another attempt",
    );
    refused(&["run", "retry", id, "--yes"], "retry: ");
    fx.bdm_ok(&["run", "resume", id, "--yes"]);
    wait_for_course(&store, id, State::Completed);
    refused(&["run", "take-over", id, "--yes"], "this run ended");
    assert!(!fx.base.join("bd-updates.log").exists());
    assert!(!fx.base.join("data/argv").exists());
}
