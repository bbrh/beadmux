//! Tests of `bdm delegate` with a fake `bd`, a fake agent and a private
//! tmux server: an implement run, a plan run, and the manual start beside
//! a run. The tests never start a real agent CLI.

use std::io::Write;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beadmux_core::delegate::{
    Attempt, AttemptKind, AttemptPhase, BeadEntry, BeadState, NewRun, RunAgent, RunLimits, RunMode,
    RunRecord, RunScope, RunStore, SessionIdentity,
};
use beadmux_core::{AgentSession, Paths, SessionStore};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
const WAIT: Duration = Duration::from_secs(5);
const SIZE: &str = "100x30";
/// The `bd` actor of the operator in these tests.
const ACTOR: &str = "Operator";
/// The coordinator session: the first project session of the project.
const COORDINATOR: &str = "bdm-root-project";

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);
static NEXT_CALL: AtomicUsize = AtomicUsize::new(0);

/// Answers `where`, `version`, `list`, `ready`, `show`, `update`, `dep` and
/// `create` like `bd`. `@WS@` is the workspace. The file `bead-<id>.json`
/// has one bead. `list` prints the beads of `--id=<ids>`, else the beads of
/// `ids.txt`. `ready` prints `ready.json`. Each write goes to
/// `bd-writes.log`. `create` gives the ids `t-new1`, `t-new2` and so on,
/// and `list` and `show` then know the new bead.
const FAKE_BD: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
case "$1" in
  where) echo '{"path": "@WS@", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  list)
    ids=''
    for arg in "$@"; do case "$arg" in --id=*) ids="${arg#--id=}" ;; esac; done
    if [ -z "$ids" ]; then ids="$(cat "$dir/ids.txt")"; fi
    sep=''
    printf '['
    IFS=','
    for id in $ids; do
      [ -f "$dir/bead-$id.json" ] || continue
      printf '%s' "$sep"
      cat "$dir/bead-$id.json"
      sep=','
    done
    echo ']'
    ;;
  ready) cat "$dir/ready.json" ;;
  show)
    id="$4"
    if [ -f "$dir/bead-$id.json" ]; then
      printf '['
      cat "$dir/bead-$id.json"
      echo ']'
      exit 0
    fi
    echo "Error: no issue found matching \"$id\"" >&2
    exit 1
    ;;
  update|dep) echo "$*" >> "$dir/bd-writes.log" ;;
  create)
    echo "$*" >> "$dir/bd-writes.log"
    n=$(grep -c '^create ' "$dir/bd-writes.log")
    printf '{"id": "t-new%s", "title": "New bead %s", "status": "open", "priority": 2, "issue_type": "task", "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z"}' "$n" "$n" > "$dir/bead-t-new$n.json"
    printf ',t-new%s' "$n" >> "$dir/ids.txt"
    printf '{"id": "t-new%s"}\n' "$n"
    ;;
  *) echo "fake bd: unknown command $1" >&2; exit 1 ;;
esac
"#;

/// Answers `--version`, and `session list` with an empty list. Else writes
/// its arguments, and echoes input lines. The line `run <file>` runs the
/// script `<file>` as a child of the agent.
const FAKE_AGENT: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Fake Agent)"; exit 0; fi
if [ "$1" = "session" ]; then exit 0; fi
dir="$BDM_DATA_DIR/argv"
mkdir -p "$dir"
for arg in "$@"; do printf '%s\0' "$arg"; done > "$dir/$BDM_SESSION.tmp"
mv "$dir/$BDM_SESSION.tmp" "$dir/$BDM_SESSION"
echo "fake agent ready"
while IFS= read -r line; do
  case "$line" in "run "*) sh "${line#run }" ;; esac
  echo "got: $line"
done
"#;

/// Says that no tmux server runs. Without a tmux that answers, `bdm` takes
/// each `BDM_SESSION` for an agent session, also without a record.
const NO_TMUX: &str = r#"#!/bin/sh
if [ "$1" = "-V" ]; then echo 'tmux 3.5a'; exit 0; fi
echo 'no server running on /nowhere' >&2
exit 1
"#;

fn bead(id: &str, kind: &str, parent: Option<&str>, assignee: Option<&str>) -> Value {
    json!({
        "id": id,
        "title": format!("Title of {id}"),
        "description": format!("Description of {id}"),
        "status": if assignee.is_some() { "in_progress" } else { "open" },
        "priority": 2,
        "issue_type": kind,
        "assignee": assignee,
        "parent": parent,
        "created_at": "2026-12-04T11:03:30Z",
        "updated_at": "2026-12-04T11:03:30Z",
    })
}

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
            .args(["-f", "/dev/null", "new-session", "-d", "-s", "keep"])
            .args(["sleep", "600"])
            .status()
            .expect("start tmux");
        assert!(status.success());
        fx
    }

    /// A project in a git repository, for the commands that start no
    /// session. `bd` has the epic `t-e` with two free children and one
    /// child of `alice`, and the bead `t-9` without a parent.
    fn without_server() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        let project = base.join("project");
        let workspace = project.join(".beads");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let bd = FAKE_BD.replace("@WS@", &workspace.display().to_string());
        beadmux_testutil::write_executable(base.join("bd"), &bd);
        beadmux_testutil::write_executable(base.join("agent.sh"), FAKE_AGENT);
        std::fs::create_dir_all(base.join("bin")).expect("bin dir");
        beadmux_testutil::fake_bwrap(&base.join("bin"));
        std::fs::create_dir_all(base.join("config")).expect("config dir");
        let agent = base.join("agent.sh");
        let config: String = ["claude", "codex", "opencode"]
            .iter()
            .map(|id| format!("[agents.{id}]\ncommand = \"{}\"\n", agent.display()))
            .collect();
        std::fs::write(base.join("config/config.toml"), config).expect("config file");

        let beads = vec![
            bead("t-e", "epic", None, None),
            bead("t-e.1", "task", Some("t-e"), None),
            bead("t-e.2", "task", Some("t-e"), None),
            bead("t-e.3", "task", Some("t-e"), Some("alice")),
            bead("t-9", "task", None, None),
        ];
        let mut ids = Vec::new();
        for bead in &beads {
            let id = bead["id"].as_str().expect("id");
            let file = base.join(format!("bead-{id}.json"));
            std::fs::write(file, bead.to_string()).expect("bead file");
            ids.push(id);
        }
        std::fs::write(base.join("ids.txt"), ids.join(",")).expect("id file");
        let ready: Vec<&Value> = beads
            .iter()
            .filter(|bead| bead["status"] == "open")
            .collect();
        std::fs::write(base.join("ready.json"), json!(ready).to_string()).expect("ready file");

        std::fs::write(project.join("README.md"), "test\n").expect("readme");
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["add", "README.md"]);
        git(&project, &["commit", "-q", "-m", "init"]);

        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let socket = format!("bdm-test-{}-delegate-{n}", std::process::id());
        Self {
            _dir: dir,
            base,
            project,
            socket,
        }
    }

    /// `bdm` with `args` as the operator: without `BDM_SESSION`.
    fn command(&self, args: &[&str]) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        let mut command = Command::new(BDM);
        command
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .arg("--bd")
            .arg(self.base.join("bd"))
            .args(["--socket", &self.socket, "-C"])
            .arg(&self.project)
            .args(args)
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env("BEADS_ACTOR", ACTOR)
            .env_remove("BEADS_DIR")
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .stdin(Stdio::null());
        command
    }

    fn bdm(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run bdm")
    }

    /// `bdm` with `args` from the agent session `caller`.
    fn bdm_from(&self, caller: &str, args: &[&str]) -> Output {
        self.command(args)
            .env("BDM_SESSION", caller)
            .output()
            .expect("run bdm")
    }

    /// `bdm` with `args` from the agent session `caller`, with `input` on
    /// stdin.
    fn bdm_from_with_input(&self, caller: &str, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(args)
            .env("BDM_SESSION", caller)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run bdm");
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(input.as_bytes()).expect("write stdin");
        drop(stdin);
        child.wait_with_output().expect("wait for bdm")
    }

    /// `bdm` with `args` as a child of the agent in the pane of `session`,
    /// with the value `caller` of `BDM_SESSION`. `None` removes the variable.
    fn bdm_in_pane(&self, session: &str, caller: Option<&str>, args: &[&str]) -> Output {
        let quote = |text: &std::ffi::OsStr| {
            let text = text.to_str().expect("utf-8");
            format!("'{}'", text.replace('\'', r"'\''"))
        };
        let command = self.command(args);
        let mut script = String::new();
        for (name, value) in command.get_envs() {
            let name = name.to_str().expect("utf-8");
            script += &match value {
                Some(value) => format!("export {name}={}\n", quote(value)),
                None => format!("unset {name}\n"),
            };
        }
        if let Some(caller) = caller {
            script += &format!("export BDM_SESSION='{caller}'\n");
        }
        script += &quote(command.get_program());
        for arg in command.get_args() {
            script += &format!(" {}", quote(arg));
        }
        let n = NEXT_CALL.fetch_add(1, Ordering::SeqCst);
        let file = |name: &str| self.base.join(format!("call-{n}.{name}"));
        let path = |name: &str| quote(file(name).as_os_str());
        script += &format!(
            " > {} 2> {} < /dev/null\necho $? > {}\nmv {} {}\n",
            path("out"),
            path("err"),
            path("tmp"),
            path("tmp"),
            path("status"),
        );
        std::fs::write(file("sh"), script).expect("script");
        let line = format!("run {}", file("sh").display());
        let target = format!("={session}:");
        for keys in [&["-l", &line][..], &["Enter"]] {
            let status = tmux(&self.socket)
                .args(["send-keys", "-t", &target])
                .args(keys)
                .status()
                .expect("send keys");
            assert!(status.success());
        }
        let deadline = Instant::now() + 4 * WAIT;
        while !file("status").exists() {
            assert!(Instant::now() < deadline, "no result of {args:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
        let code = std::fs::read_to_string(file("status")).expect("status");
        let code: i32 = code.trim().parse().expect("exit status");
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: std::fs::read(file("out")).expect("stdout"),
            stderr: std::fs::read(file("err")).expect("stderr"),
        }
    }

    fn bdm_ok(&self, args: &[&str]) -> String {
        stdout_of(&self.bdm(args), args)
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.bdm_ok(args)).expect("one JSON value")
    }

    fn sessions(&self) -> Vec<Value> {
        let rows = self.json(&["ls", "--json"]);
        rows.as_array().expect("rows").clone()
    }

    fn session(&self, name: &str) -> Value {
        let rows = self.sessions();
        let row = rows.iter().find(|row| row["session"] == name);
        row.unwrap_or_else(|| panic!("no session {name}: {rows:?}"))
            .clone()
    }

    /// The arguments of the agent of `session`.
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
            assert!(Instant::now() < deadline, "no argv file of {session}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The records of the runs.
    fn runs(&self) -> RunStore {
        let paths = Paths::new(self.base.join("config"), self.base.join("data"));
        RunStore::for_workspace(&paths, &self.project.join(".beads"))
    }

    /// The run that is not ended.
    fn run(&self) -> RunRecord {
        let run = self.runs().open_run().expect("runs");
        run.expect("a run that is not ended")
    }

    /// Changes the record of the run that is not ended, as a crash does.
    fn change_run(&self, change: impl FnOnce(&mut RunRecord)) {
        let id = self.run().id;
        let update = |run: &mut RunRecord| {
            change(run);
            Ok(())
        };
        self.runs()
            .update(&id, Utc::now(), update)
            .expect("run record");
    }

    /// Gives the claimant of the run the bead `id`: the fake `bd` only logs
    /// a claim.
    fn claim(&self, id: &str) {
        let claimed = bead(id, "task", Some("t-e"), Some(ACTOR));
        std::fs::write(
            self.base.join(format!("bead-{id}.json")),
            claimed.to_string(),
        )
        .expect("bead file");
    }

    /// Ends the tmux session of `session`, as a crash does.
    fn kill(&self, session: &str) {
        let status = tmux(&self.socket)
            .args(["kill-session", "-t", &format!("={session}")])
            .status()
            .expect("run tmux");
        assert!(status.success(), "no tmux session {session}");
    }

    /// The writes that `bdm` asked `bd` for, one line for each.
    fn writes(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.base.join("bd-writes.log")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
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

fn stdout_of(output: &Output, args: &[&str]) -> String {
    assert!(
        output.status.success(),
        "bdm {args:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

/// Checks that `output` is a refusal: the exit status 1, nothing on stdout,
/// and `expected` in the error.
fn assert_refused(output: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.starts_with("bdm: "), "{stderr}");
    assert!(stderr.contains(expected), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

fn held<'a>(report: &'a Value, bead: &str) -> &'a Value {
    let rows = report["held"].as_array().expect("held");
    let row = rows.iter().find(|row| row["bead"] == bead);
    row.unwrap_or_else(|| panic!("{bead} is not held: {report}"))
}

/// The proposal of the tests: two beads, two dependencies and one question.
const PROPOSAL: &str = "\
[[bead]]
key = \"parser\"
title = \"Parse the list\"
areas = [\"cli\"]

[[bead]]
key = \"docs\"
title = \"Document the list\"
type = \"chore\"
depends_on = [\"parser\", \"t-e.1\"]

[[question]]
text = \"Which format?\"
";

/// The writes of an accept of [`PROPOSAL`].
const PROPOSAL_WRITES: [&str; 4] = [
    "create --title=Parse the list --type=task --priority=2 --parent=t-e --labels=\"area:cli\" --json",
    "create --title=Document the list --type=chore --priority=2 --parent=t-e --json",
    "dep add -- t-new2 t-new1",
    "dep add -- t-new2 t-e.1",
];

/// Writes the record of a run of `mode` on the epic `t-e`, as a start
/// does, with the coordinator session [`COORDINATOR`]. The session does
/// not exist. Returns the run id.
fn run_record(fx: &Fixture, mode: RunMode) -> String {
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store = RunStore::for_workspace(&paths, &fx.project.join(".beads"));
    let new = NewRun {
        mode,
        source_run: None,
        goal: "Make the list command.".to_owned(),
        scope: RunScope {
            epic: Some("t-e".to_owned()),
            beads: Vec::new(),
            excluded: Vec::new(),
        },
        limits: RunLimits {
            max_workers: 2,
            max_attempts: 2,
        },
        coordinator: RunAgent::default(),
        worker: RunAgent::default(),
        claimant: ACTOR.to_owned(),
        project_root: fx.project.clone(),
        routing: None,
    };
    let run = store.create(new, Utc::now()).expect("run record");
    store
        .update(&run.id, Utc::now(), |record| {
            record.coordinator_session = Some(COORDINATOR.to_owned());
            Ok(())
        })
        .expect("coordinator session");
    run.id
}

/// Writes the session record of [`COORDINATOR`]: it started now, and its
/// agent exited.
fn coordinator_record(fx: &Fixture) {
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store = SessionStore::for_workspace(&paths, &fx.project.join(".beads"));
    let record = json!({
        "name": COORDINATOR,
        "bead_id": "",
        "agent": "claude",
        "workdir": fx.project,
        "agent_session_id": null,
        "created_at": Utc::now(),
        "ended_at": Utc::now(),
    });
    let session: AgentSession = serde_json::from_value(record).expect("session record");
    store
        .update(|sessions| sessions.push(session))
        .expect("session store");
}

/// Writes the record of an exited session `name` on `bead` that started at
/// `created_at`.
fn session_record(fx: &Fixture, name: &str, bead: &str, created_at: DateTime<Utc>) {
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store = SessionStore::for_workspace(&paths, &fx.project.join(".beads"));
    let record = json!({
        "name": name,
        "bead_id": bead,
        "agent": "claude",
        "workdir": fx.project,
        "agent_session_id": null,
        "created_at": created_at,
        "ended_at": Utc::now(),
    });
    let session: AgentSession = serde_json::from_value(record).expect("session record");
    store
        .update(|sessions| sessions.push(session))
        .expect("session store");
}

/// The finding of `bead` in the summary `value`.
fn finding<'a>(value: &'a Value, bead: &str) -> &'a Value {
    let rows = value["beads"].as_array().expect("beads");
    let row = rows.iter().find(|row| row["bead"] == bead);
    row.unwrap_or_else(|| panic!("no bead {bead}: {value}"))
}

/// Each recovery action, without its question.
const ACTIONS: [&[&str]; 4] = [
    &["delegate", "replace-coordinator", "--yes", "--size", SIZE],
    &["delegate", "restart", "t-e.1", "--yes", "--size", SIZE],
    &["delegate", "adopt", "t-e.1", "--yes"],
    &["delegate", "settle", "t-e.1", "--yes"],
];

/// A run after a reboot, without a tmux server. The worker of `t-e.1` left a
/// commit and changes in its worktree. Another session has the name of the
/// worker of `t-e.2`. The operator took `t-e.3` over. Returns the worktree of
/// `t-e.1`.
fn run_after_a_reboot(fx: &Fixture) -> PathBuf {
    beadmux_testutil::write_executable(fx.base.join("bin/tmux"), NO_TMUX);
    let started_at = Utc::now() - TimeDelta::hours(2);
    let tree = fx.project.join(".bdm/worktrees/bdm-t-e_1");
    let path = tree.display().to_string();
    let base = git(&fx.project, &["rev-parse", "HEAD"]).trim().to_owned();
    git(
        &fx.project,
        &["worktree", "add", "-q", "-b", "bead/t-e.1", &path, "main"],
    );
    std::fs::write(tree.join("done.txt"), "done\n").expect("file");
    git(&tree, &["add", "done.txt"]);
    git(&tree, &["commit", "-q", "-m", "work"]);
    std::fs::write(tree.join("README.md"), "edit\n").expect("file");
    fx.claim("t-e.1");
    fx.claim("t-e.2");

    run_record(fx, RunMode::Implement);
    session_record(fx, COORDINATOR, "", started_at);
    session_record(fx, "bdm-t-e_1", "t-e.1", started_at);
    session_record(fx, "bdm-t-e_2", "t-9", Utc::now());
    let identity = |name: &str| SessionIdentity {
        started_at: Some(started_at),
        ..SessionIdentity::unknown(name)
    };
    fx.change_run(|run| {
        run.set_coordinator(identity(COORDINATOR));
        for (id, session) in [("t-e.1", "bdm-t-e_1"), ("t-e.2", "bdm-t-e_2")] {
            let mut entry = BeadEntry::new(BeadState::Running, started_at);
            entry.attempts = 1;
            entry.session = Some(session.to_owned());
            entry.sessions = vec![session.to_owned()];
            entry.worktree = Some(tree.with_file_name(session));
            entry.branch = Some(format!("bead/{id}"));
            entry.history = vec![Attempt {
                session: Some(identity(session)),
                worktree: entry.worktree.clone(),
                branch: entry.branch.clone(),
                base_commit: Some(base.clone()),
                ..Attempt::new(1, AttemptKind::Start, AttemptPhase::Launched, started_at)
            }];
            run.beads.insert(id.to_owned(), entry);
        }
    });
    fx.bdm_ok(&["delegate", "takeover", "t-e.3"]);
    tree
}

#[test]
fn a_project_without_a_run_has_nothing_to_recover() {
    let fx = Fixture::without_server();
    let expected = "This project has no delegated run that is not ended, so there is nothing to \
                    recover.\n`bdm delegate status` shows the newest run.\n";
    assert_eq!(fx.bdm_ok(&["delegate", "recover"]), expected);
    assert_eq!(fx.bdm_ok(&["delegate", "recover", "--json"]), "null\n");
    for args in ACTIONS {
        let error = "this project has no delegated run that is not ended";
        assert_refused(&fx.bdm(args), error);
    }
    assert!(fx.runs().list().expect("runs").is_empty());
    assert!(fx.writes().is_empty());
}

#[test]
fn the_summary_after_a_reboot_shows_the_work_that_is_left_and_changes_nothing() {
    let fx = Fixture::without_server();
    let tree = run_after_a_reboot(&fx);
    let before = fx.run();

    // Only the operator who reads the text makes a visit.
    let value = fx.json(&["delegate", "recover", "--json"]);
    let recover = ["delegate", "recover"];
    stdout_of(&fx.bdm_from(COORDINATOR, &recover), &recover);
    assert_eq!(fx.run(), before);

    assert_eq!(value["needs_attention"], true, "{value}");
    assert_eq!(value["coordinator"]["finding"], "gone", "{value}");
    let lost = finding(&value, "t-e.1");
    assert_eq!(lost["finding"], "worker_gone", "{value}");
    assert_eq!(lost["uncommitted_files"], 1);
    assert_eq!(lost["commits"], 1);
    assert_eq!(lost["worktree"], tree.display().to_string());
    assert_eq!(lost["actions"][0]["command"], "bdm delegate restart t-e.1");
    assert_eq!(finding(&value, "t-e.2")["finding"], "reused_name");
    assert_eq!(finding(&value, "t-e.3")["finding"], "manual");
    assert_eq!(value["manual"], json!(["t-e.3"]));
    // The last change of these beads in bd is older than the run.
    let changes = value["changes"].to_string();
    assert!(!changes.contains("bead_updated"), "{changes}");

    let text = fx.bdm_ok(&recover);
    for part in [
        "      the coordinator is gone\n      > give the run a new coordinator: bdm delegate replace-coordinator\n",
        "  t-e.1  running  attempts 1  Title of t-e.1\n      the worker is gone, and its worktree or its branch has work\n",
        "(1 file with changes that are not committed)\n",
        "another session has the name bdm-t-e_2 now, and it is not the worker\n",
        "Taken over:        t-e.3\n",
        "  t-e.3: you took the bead over\n",
        "\nChanges of the run: ",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // The second look shows no old change as new.
    let mut after = fx.run();
    assert!(after.last_visit.is_some());
    let text = fx.bdm_ok(&recover);
    assert!(text.contains("\nChanges since your last visit ("), "{text}");
    assert!(text.ends_with(" UTC): 0\n"), "{text}");

    // The visit is the only change of the record.
    after.last_visit = None;
    after.updated_at = before.updated_at;
    assert_eq!(after, before);
    assert!(fx.writes().is_empty());
    assert_eq!(
        std::fs::read_to_string(tree.join("README.md")).expect("file"),
        "edit\n"
    );
}

#[test]
fn an_agent_session_and_a_wrong_state_get_no_recovery_action() {
    let fx = Fixture::without_server();
    run_after_a_reboot(&fx);
    let before = fx.run();
    for caller in [COORDINATOR, "bdm-t-e_1"] {
        for args in ACTIONS {
            let output = fx.bdm_from(caller, args);
            assert_refused(&output, "only the operator can recover a delegated run");
        }
    }
    for args in ACTIONS {
        let output = fx.bdm_from("bdm-nope", args);
        assert_refused(&output, "BDM_SESSION has the name \"bdm-nope\"");
    }
    // A process that cannot write in the project root is not the operator.
    // Its read is not a visit.
    let mode = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&fx.project, mode).expect("mode of the project root");
    };
    mode(0o555);
    // The user root can write in each directory.
    let is_writable = std::fs::write(fx.project.join("probe"), "").is_ok();
    let refused = ACTIONS.map(|args| fx.bdm(args));
    let read = fx.bdm(&["delegate", "recover"]);
    mode(0o755);
    for output in refused.iter().filter(|_| !is_writable) {
        assert_refused(output, "only the operator can recover a delegated run");
    }
    stdout_of(&read, &["delegate", "recover"]);
    if is_writable {
        return;
    }
    assert_eq!(fx.run(), before);
    // Without a terminal, an action needs --yes. It shows what it does.
    let settle = ["delegate", "settle", "t-e.2"];
    fx.change_run(|run| {
        let entry = run.beads.get_mut("t-e.2").expect("bead");
        entry.session = None;
        entry.sessions.clear();
        entry.history = vec![Attempt::new(
            1,
            AttemptKind::Start,
            AttemptPhase::Claiming,
            Utc::now(),
        )];
    });
    let open = fx.run();
    let output = fx.bdm(&settle);
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("a step stopped in the phase claiming"),
        "{text}"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Give --yes"));
    assert_eq!(fx.run(), open);

    // The action does what the summary names, and no more. The claim is not
    // proven, so it stays.
    let done = fx.bdm_ok(&["delegate", "settle", "t-e.2", "--yes"]);
    assert!(
        done.contains("The bead t-e.2 has the state escalated in the delegated run now.\n"),
        "{done}"
    );
    let run = fx.run();
    assert_eq!(run.beads["t-e.2"].state, BeadState::Escalated);
    assert_eq!(run.beads["t-e.1"], before.beads["t-e.1"]);
    assert!(fx.writes().is_empty());
    let output = fx.bdm(&["delegate", "restart", "t-e.3", "--yes"]);
    assert_refused(&output, "the operator took the bead over");

    // An action that starts a session has the checks of a start.
    let settings = fx.project.join(".bdm.toml");
    std::fs::write(&settings, "[delegate]\nenabled = false\n").expect("project settings");
    for args in &ACTIONS[..2] {
        assert_refused(&fx.bdm(args), "delegated runs are off for this project");
    }
    std::fs::remove_file(settings).expect("project settings");
    std::fs::remove_file(fx.base.join("agent.sh")).expect("agent");
    for args in &ACTIONS[..2] {
        assert_refused(&fx.bdm(args), "cannot start");
    }
    assert_eq!(fx.run(), run);
}

/// Starts an implement run with one worker on `t-e.1`.
fn run_with_a_worker(fx: &Fixture) {
    let implement = [
        "delegate",
        "implement",
        "--epic",
        "t-e",
        "--yes",
        "--size",
        SIZE,
    ];
    fx.bdm_ok(&implement);
    fx.argv(COORDINATOR);
    let dispatch = ["delegate", "dispatch", "t-e.1", "--size", SIZE];
    stdout_of(&fx.bdm_from(COORDINATOR, &dispatch), &dispatch);
    fx.argv("bdm-t-e_1");
    fx.claim("t-e.1");
}

#[test]
fn the_operator_restarts_a_lost_worker_and_replaces_a_lost_coordinator() {
    let fx = Fixture::new();
    run_with_a_worker(&fx);
    let tree = fx.project.join(".bdm/worktrees/bdm-t-e_1");
    let recover = ["delegate", "recover", "--json"];
    let value = fx.json(&recover);
    assert_eq!(value["active"], json!(["t-e.1"]), "{value}");
    assert_ne!(finding(&value, "t-e.1")["status"], "gone", "{value}");
    assert_ne!(value["coordinator"]["status"], "gone", "{value}");
    // A coordinator and a worker that live get no second session.
    assert_refused(&fx.bdm(ACTIONS[0]), "the coordinator lives");
    assert_refused(&fx.bdm(ACTIONS[1]), "cannot restart the bead t-e.1: ");
    assert_eq!(fx.sessions().len(), 2);

    std::fs::write(tree.join("done.txt"), "done\n").expect("file");
    git(&tree, &["add", "done.txt"]);
    git(&tree, &["commit", "-q", "-m", "work"]);
    std::fs::write(tree.join("README.md"), "edit\n").expect("file");
    std::fs::write(tree.join("new.txt"), "new\n").expect("file");
    let head = git(&tree, &["rev-parse", "HEAD"]);
    let first = fx.run().beads["t-e.1"].identity().expect("worker");
    fx.kill("bdm-t-e_1");
    let value = fx.json(&recover);
    let lost = finding(&value, "t-e.1");
    assert_eq!(lost["finding"], "worker_gone", "{value}");
    assert_eq!(lost["status"], "gone");
    assert_eq!(lost["uncommitted_files"], 2);
    assert_eq!(lost["commits"], 1);
    assert_eq!(value["active"], json!([]));

    // The start goes on in the same worktree, with all changes.
    std::fs::remove_file(fx.base.join("data/argv/bdm-t-e_1")).expect("argv file");
    let restarted = fx.bdm_ok(ACTIONS[1]);
    assert!(
        restarted.contains("This is attempt 2 of 2.\n"),
        "{restarted}"
    );
    let run = fx.run();
    let entry = &run.beads["t-e.1"];
    assert_eq!((entry.state, entry.attempts), (BeadState::Running, 2));
    assert_eq!(entry.worktree.as_deref(), Some(tree.as_path()));
    let second = entry.identity().expect("worker");
    assert!(second.is_known() && !second.is_same(&first), "{second:?}");
    assert_eq!(fx.session(&second.name)["owner"], COORDINATOR);
    let argv = fx.argv(&second.name);
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.contains("An earlier agent session worked on this bead in this worktree"),
        "{prompt}"
    );
    assert_eq!(git(&tree, &["rev-parse", "HEAD"]), head);
    let status = git(&tree, &["status", "--porcelain"]);
    assert!(status.contains(" M README.md\n"), "{status}");
    assert!(status.contains("?? new.txt\n"), "{status}");
    assert_eq!(fx.json(&recover)["active"], json!(["t-e.1"]));

    // The run gets a new coordinator, and the worker continues.
    fx.kill(COORDINATOR);
    assert_eq!(fx.json(&recover)["coordinator"]["finding"], "gone");
    let replaced = fx.bdm_ok(ACTIONS[0]);
    let run = fx.run();
    let new = run.coordinator_session.clone().expect("coordinator");
    assert_ne!(new, COORDINATOR);
    assert!(
        replaced.contains(&format!("Attach with: bdm attach {new}\n")),
        "{replaced}"
    );
    assert_eq!(run.replaced.len(), 1);
    assert_eq!(run.beads["t-e.1"].identity(), Some(second));
    let argv = fx.argv(&new);
    let prompt = argv.last().expect("prompt");
    assert!(
        prompt.contains("you replace an earlier coordinator"),
        "{prompt}"
    );
    let brief = fx.runs().brief_file(&run.id).expect("brief");
    let brief = std::fs::read_to_string(brief).expect("brief");
    assert!(brief.contains("- t-e.1 (running)\n"), "{brief}");

    // Only the new coordinator does steps.
    let dispatch = ["delegate", "dispatch", "t-e.3", "--size", SIZE];
    let output = fx.bdm_from(COORDINATOR, &dispatch);
    assert_refused(&output, "has a new coordinator");
    stdout_of(&fx.bdm_from(&new, &dispatch), &dispatch);
    assert_refused(&fx.bdm(ACTIONS[0]), "the coordinator lives");
}

#[test]
fn the_operator_adopts_the_worker_of_an_interrupted_launch() {
    let fx = Fixture::new();
    run_with_a_worker(&fx);
    // The launch started the session, and bdm stopped before its write.
    let complete = fx.run().beads["t-e.1"].clone();
    let worker = complete.identity().expect("worker");
    let before = worker.started_at.expect("start time") - TimeDelta::seconds(1);
    fx.change_run(|run| {
        let mut entry = BeadEntry::new(BeadState::Running, before);
        entry.attempts = 1;
        entry.history = vec![Attempt::new(
            1,
            AttemptKind::Start,
            AttemptPhase::Launching,
            before,
        )];
        run.beads.insert("t-e.1".to_owned(), entry);
    });
    let value = fx.json(&["delegate", "recover", "--json"]);
    let row = finding(&value, "t-e.1");
    assert_eq!(row["finding"], "interrupted", "{value}");
    let commands: Vec<&Value> = row["actions"]
        .as_array()
        .expect("actions")
        .iter()
        .map(|action| &action["action"])
        .collect();
    assert_eq!(commands, ["attach", "adopt", "takeover"], "{value}");
    assert_refused(&fx.bdm(ACTIONS[3]), "its worker is the session bdm-t-e_1");

    let adopted = fx.bdm_ok(ACTIONS[2]);
    assert!(
        adopted.contains("The session bdm-t-e_1 is now the recorded worker of the bead t-e.1.\n"),
        "{adopted}"
    );
    let entry = fx.run().beads["t-e.1"].clone();
    assert!(entry.identity().expect("worker").is_same(&worker));
    assert_eq!(entry.worktree, complete.worktree);
    assert_eq!(entry.branch, complete.branch);
    assert_eq!(
        entry.history[0].base_commit,
        complete.history[0].base_commit
    );
    assert_eq!(entry.history[0].phase, AttemptPhase::Launched);
    assert_eq!(fx.sessions().len(), 2);
}

#[test]
fn the_proposal_output_shows_what_an_accept_does_not_write() {
    let fx = Fixture::without_server();
    run_record(&fx, RunMode::Plan);
    coordinator_record(&fx);
    // A direction mark, a tag character and a C1 control sequence are in the
    // file. The emoji has a joiner.
    let file = "[[bead]]\nkey = \"a\"\ntitle = \"Fix\u{202e} the 👩\u{200d}💻 view\"\n\
                description = \"\"\"\nOne.\u{e0041}\n\tTwo \u{9b}31m שלום.\"\"\"\n";
    let propose = ["delegate", "propose", "--file", "-"];
    let warning = "Warning: the proposal file has hidden characters: 3\n";
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, file);
    let text = stdout_of(&output, &propose);
    assert!(text.contains(warning), "{text}");

    let shown = fx.bdm_ok(&["delegate", "proposal"]);
    let escaped = file
        .replace('\u{202e}', "\\u{202e}")
        .replace('\u{e0041}', "\\u{e0041}")
        .replace('\u{9b}', "\\u{9b}");
    assert!(shown.starts_with(&escaped), "{shown}");
    let title = "Fix the 👩\u{200d}💻 view";
    let row = format!("  a [make] P2 task: {title}\n");
    assert!(shown.contains(warning) && shown.contains(&row), "{shown}");

    let applied = fx.bdm_ok(&["delegate", "apply", "--yes"]);
    assert!(
        applied.starts_with(warning) && applied.contains(&row),
        "{applied}"
    );
    let writes = fx.writes().join("\n");
    assert!(
        writes.contains(&format!("--title={title} --type")),
        "{writes}"
    );
}

/// An action of the run model names its run. An old one never reaches the run
/// that the project has now.
#[test]
fn a_command_for_an_ended_run_does_not_reach_the_next_run() {
    let fx = Fixture::without_server();
    let old = run_record(&fx, RunMode::Plan);
    let other = "run-0000000f";
    assert_refused(&fx.bdm(&["delegate", "pause", other]), other);
    fx.bdm_ok(&["delegate", "handoff", &old]);
    let ended = fx.runs().load(&old).expect("run record");
    let id = run_record(&fx, RunMode::Plan);
    let before = fx.run();
    for command in ["pause", "resume"] {
        let output = fx.bdm(&["delegate", command, &old]);
        assert_refused(&output, &format!("the delegated run {old} is ended"));
    }
    let output = fx.bdm(&["delegate", "apply", &old, "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    // The end of an ended run changes nothing.
    fx.bdm_ok(&["delegate", "handoff", &old]);
    assert_eq!(fx.runs().load(&old).expect("run record"), ended);
    assert_eq!((fx.run(), before.id == id), (before, true));
    assert!(fx.writes().is_empty());

    coordinator_record(&fx);
    fx.bdm_ok(&["delegate", "pause", &id]);
    let output = fx.bdm_from(COORDINATOR, &["delegate", "resume", &id]);
    assert_refused(&output, "only the operator can continue a delegated run");
    fx.bdm_ok(&["delegate", "resume", &id]);
}

#[test]
fn the_operator_reads_and_accepts_a_proposal_of_a_plan_run() {
    let fx = Fixture::without_server();
    assert_eq!(
        fx.bdm_ok(&["delegate", "status"]),
        "This project has no delegated run.\n"
    );
    assert_eq!(fx.bdm_ok(&["delegate", "status", "--json"]), "null\n");
    let output = fx.bdm(&["delegate", "pause"]);
    assert_refused(
        &output,
        "this project has no delegated run that is not ended",
    );
    let output = fx.bdm(&["delegate", "status", "nope"]);
    assert_refused(&output, "\"nope\" is not a run id");

    let id = run_record(&fx, RunMode::Plan);
    let status = fx.bdm_ok(&["delegate", "status"]);
    let first = format!("Delegated run {id} (plan): active\nGoal: Make the list command.\n");
    assert!(status.starts_with(&first), "{status}");
    assert!(status.contains("Scope: the epic t-e\n"), "{status}");
    assert!(
        status.contains(&format!("session {COORDINATOR} (not found)\n")),
        "{status}"
    );

    // A plan run starts no worker, also for the operator.
    let output = fx.bdm(&["delegate", "dispatch", "--size", SIZE]);
    assert_refused(&output, &format!("the delegated run {id} is a plan run"));
    let output = fx.bdm(&["delegate", "takeover", "t-e.1"]);
    assert_refused(&output, &format!("the delegated run {id} is a plan run"));

    // A name without a session record is not the coordinator.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "handoff"]);
    assert_refused(&output, "only the coordinator of the delegated run");
    coordinator_record(&fx);

    // Before the proposal, the operator has nothing to accept.
    let output = fx.bdm(&["delegate", "apply", "--yes"]);
    assert_refused(&output, &format!("the delegated run {id} has no proposal"));

    // A proposal with a problem is refused, and bdm keeps nothing.
    let bad = "[[bead]]\nkey = \"a\"\ntitle = \"A\"\ndepends_on = [\"nope\"]\n";
    let propose = ["delegate", "propose", "--file", "-"];
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, bad);
    assert_refused(&output, "the bead a depends on nope");
    let output = fx.bdm(&["delegate", "proposal"]);
    assert_refused(&output, &format!("the delegated run {id} has no proposal"));

    // A paused run takes no proposal.
    let paused = fx.bdm_ok(&["delegate", "pause"]);
    assert!(
        paused.starts_with(&format!("The delegated run {id} is paused.")),
        "{paused}"
    );
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, PROPOSAL);
    assert_refused(&output, &format!("the delegated run {id} is paused"));
    let output = fx.bdm_from(COORDINATOR, &["delegate", "resume"]);
    assert_refused(&output, "only the operator can continue a delegated run");
    let resumed = fx.bdm_ok(&["delegate", "resume"]);
    assert_eq!(
        resumed,
        format!("The delegated run {id} is active again.\n")
    );

    let output = fx.bdm_from_with_input(COORDINATOR, &propose, PROPOSAL);
    let text = stdout_of(&output, &propose);
    assert!(
        text.starts_with("bdm has the proposal. It wrote no bead.\nBeads: 2 (2 to make)\n"),
        "{text}"
    );
    assert!(fx.writes().is_empty());

    let shown = fx.bdm_ok(&["delegate", "proposal"]);
    assert!(shown.starts_with(PROPOSAL), "{shown}");
    assert!(
        shown.contains("  parser [make] P2 task: Parse the list\n      parent: t-e\n"),
        "{shown}"
    );
    assert!(
        shown.contains("  docs [make] P2 chore: Document the list\n"),
        "{shown}"
    );
    assert!(shown.contains("      after: parser, t-e.1\n"), "{shown}");
    assert!(
        shown.contains("Questions: 1\n  1. Which format?\n"),
        "{shown}"
    );
    let path = fx.bdm_ok(&["delegate", "proposal", "--path"]);
    assert!(
        path.trim_end()
            .ends_with(&format!("/runs/{id}/proposal.toml")),
        "{path}"
    );

    // Only the operator accepts, and not without a confirmation.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "apply", "--yes"]);
    assert_refused(&output, "only the operator can accept a proposal");
    let output = fx.bdm(&["delegate", "apply"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Give --yes"), "{stderr}");
    assert!(fx.writes().is_empty());

    let applied = fx.bdm_ok(&["delegate", "apply", "--yes"]);
    assert!(applied.contains("Made 2 beads.\n"), "{applied}");
    assert!(applied.contains("  t-new1 (key parser)\n"), "{applied}");
    assert!(applied.contains("  t-new2 (key docs)\n"), "{applied}");
    assert!(
        applied.contains("Dependencies: 2\n  t-new2 waits for t-new1\n  t-new2 waits for t-e.1\n"),
        "{applied}"
    );
    assert!(
        applied.contains("The proposal has 1 question without an answer.\n"),
        "{applied}"
    );
    assert!(
        applied.contains("The accept started no session."),
        "{applied}"
    );
    assert_eq!(fx.writes(), PROPOSAL_WRITES);
    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["mode"], "plan");
    assert_eq!(status["applied"]["parser"], "t-new1");
    assert_eq!(status["applied"]["docs"], "t-new2");

    // A second accept makes no bead two times.
    let again = fx.bdm_ok(&["delegate", "apply", "--yes"]);
    assert!(again.contains("Beads: 2 (0 to make)\n"), "{again}");
    assert!(again.contains("Made 0 beads.\n"), "{again}");
    assert!(
        again.contains("  t-new1 (key parser): an earlier accept made it\n"),
        "{again}"
    );
    let creates = fx.writes();
    let creates = creates.iter().filter(|line| line.starts_with("create "));
    assert_eq!(creates.count(), 2);

    // The coordinator can end its run. The accepted beads stay.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "handoff"]);
    let report = stdout_of(&output, &["delegate", "handoff"]);
    let first = format!("Delegated run {id} (plan): ended with a handoff\n");
    assert!(report.starts_with(&first), "{report}");
    assert!(
        report.contains("Beads from accepted proposals: 2\n"),
        "{report}"
    );
    assert!(report.contains("  t-new1 (key parser)\n"), "{report}");
    assert!(
        report.contains("no push, no pull request and no merge"),
        "{report}"
    );
    let output = fx.bdm(&["delegate", "apply", "--yes"]);
    assert_refused(
        &output,
        "this project has no delegated run that is not ended",
    );
    assert_eq!(
        fx.json(&["delegate", "status", "--json"])["state"],
        "handed_off"
    );
}

#[test]
fn a_manual_blocker_holds_its_dependent_until_the_operator_releases_its_branch() {
    let fx = Fixture::without_server();
    // The runtime needs a tmux that answers, and it runs `gh`.
    beadmux_testutil::write_executable(fx.base.join("bin/tmux"), NO_TMUX);
    run_record(&fx, RunMode::Implement);
    fx.bdm_ok(&["delegate", "takeover", "t-e.1"]);
    // The operator closed the bead, and its branch has one commit.
    let mut blocker = bead("t-e.1", "task", Some("t-e"), None);
    blocker["status"] = json!("closed");
    let mut dependent = bead("t-e.2", "task", Some("t-e"), None);
    dependent["dependencies"] =
        json!([{"issue_id": "t-e.2", "depends_on_id": "t-e.1", "type": "blocks"}]);
    for bead in [blocker, dependent] {
        let id = bead["id"].as_str().expect("id");
        let file = fx.base.join(format!("bead-{id}.json"));
        std::fs::write(file, bead.to_string()).expect("bead file");
    }
    git(&fx.project, &["checkout", "-q", "-b", "bead/t-e.1"]);
    git(&fx.project, &["commit", "-q", "--allow-empty", "-m", "w"]);
    let commit = git(&fx.project, &["rev-parse", "HEAD"]);
    let commit = commit.trim();
    git(&fx.project, &["checkout", "-q", "main"]);

    let text_of = |gh: &str| {
        beadmux_testutil::write_executable(fx.base.join("bin/gh"), gh);
        let status = fx.json(&["delegate", "status", "--json"]);
        let held = held(&status, "t-e.2");
        assert_eq!(held["reason"], "unmerged");
        assert_eq!(held["needs_operator"], true);
        held["text"].as_str().expect("text").to_owned()
    };
    let text = text_of("#!/bin/sh\necho '[]'\n");
    assert!(
        text.starts_with("the branch bead/t-e.1 of the manual blocker t-e.1 has 1 commit"),
        "{text}"
    );
    assert!(
        text.ends_with("releases it with `bdm delegate release t-e.1`"),
        "{text}"
    );
    let text = text_of("#!/bin/sh\necho 'HTTP 502' >&2\nexit 1\n");
    assert!(text.contains("bdm cannot ask gh for a merge"), "{text}");
    assert!(text.contains("HTTP 502"), "{text}");
    // The merge is on the git host, but not in the local base.
    let merge = "1".repeat(40);
    let pulls = json!([{"headRefOid": commit, "mergeCommit": {"oid": merge}}]);
    let text = text_of(&format!("#!/bin/sh\necho '{pulls}'\n"));
    assert!(text.contains("merged on the git host"), "{text}");
    assert!(text.contains("`git pull`"), "{text}");
    let report = fx.bdm_ok(&["delegate", "status"]);
    assert!(report.contains(&format!("  t-e.2: {text}\n")), "{report}");

    // Only the operator releases a branch, and only of a bead that is manual.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "release", "t-e.1"]);
    assert_refused(&output, "only the operator can release a branch");
    let output = fx.bdm(&["delegate", "release", "t-e.2"]);
    assert_refused(&output, "the delegated run has no entry for the bead t-e.2");
    let released = fx.bdm_ok(&["delegate", "release", "t-e.1"]);
    assert!(
        released.starts_with(&format!(
            "The branch of the bead t-e.1 is released at the commit {commit}."
        )),
        "{released}"
    );
    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["can_start"][0]["bead"], "t-e.2");
    assert!(fx.writes().is_empty());
}

#[test]
fn an_old_branch_with_a_commit_holds_the_bead_until_the_operator_acts() {
    let fx = Fixture::without_server();
    beadmux_testutil::write_executable(fx.base.join("bin/tmux"), NO_TMUX);
    run_record(&fx, RunMode::Implement);
    let free = bead("t-e.1", "task", Some("t-e"), None);
    let file = fx.base.join("bead-t-e.1.json");
    std::fs::write(file, free.to_string()).expect("bead file");
    let ready = json!([free]).to_string();
    std::fs::write(fx.base.join("ready.json"), ready).expect("ready file");
    // A branch without a commit of its own does not hold.
    git(&fx.project, &["branch", "bead/t-e.1"]);
    git(&fx.project, &["commit", "-q", "--allow-empty", "-m", "b"]);
    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["can_start"][0]["bead"], "t-e.1", "{status}");

    git(&fx.project, &["checkout", "-q", "bead/t-e.1"]);
    git(&fx.project, &["commit", "-q", "--allow-empty", "-m", "w"]);
    git(&fx.project, &["checkout", "-q", "main"]);
    let head = git(&fx.project, &["rev-parse", "bead/t-e.1"]);
    let status = fx.json(&["delegate", "status", "--json"]);
    let held = held(&status, "t-e.1");
    assert_eq!(held["reason"], "old_branch");
    assert_eq!(held["needs_operator"], true);
    let text = held["text"].as_str().expect("text");
    assert!(
        text.starts_with("the branch bead/t-e.1 exists and has commits that are not in "),
        "{text}"
    );
    assert!(
        text.ends_with("Take the bead over, or integrate or remove the branch"),
        "{text}"
    );
    assert_eq!(git(&fx.project, &["rev-parse", "bead/t-e.1"]), head);
    assert!(fx.writes().is_empty());
}

#[test]
fn a_merged_blocker_holds_the_dependent_bead_until_the_operator_acts() {
    let fx = Fixture::without_server();
    beadmux_testutil::write_executable(fx.base.join("bin/tmux"), NO_TMUX);
    beadmux_testutil::write_executable(fx.base.join("bin/gh"), "#!/bin/sh\necho '[]'\n");
    let id = run_record(&fx, RunMode::Implement);
    let mut dependent = bead("t-e.3", "task", Some("t-e"), None);
    dependent["dependencies"] = json!([
        {"issue_id": "t-e.3", "depends_on_id": "t-e.1", "type": "blocks"},
        {"issue_id": "t-e.3", "depends_on_id": "t-e.2", "type": "blocks"},
    ]);
    let ready = json!([dependent]).to_string();
    std::fs::write(fx.base.join("ready.json"), ready).expect("ready file");
    let mut beads = vec![dependent];
    let mut commits = Vec::new();
    for blocker in ["t-e.1", "t-e.2"] {
        let mut closed = bead(blocker, "task", Some("t-e"), None);
        closed["status"] = json!("closed");
        beads.push(closed);
        let branch = format!("bead/{blocker}");
        git(&fx.project, &["checkout", "-q", "-b", &branch, "main"]);
        git(
            &fx.project,
            &["commit", "-q", "--allow-empty", "-m", blocker],
        );
        let commit = git(&fx.project, &["rev-parse", "HEAD"]);
        commits.push(commit.trim().to_owned());
    }
    for bead in beads {
        let id = bead["id"].as_str().expect("id");
        let file = fx.base.join(format!("bead-{id}.json"));
        std::fs::write(file, bead.to_string()).expect("bead file");
    }
    git(&fx.project, &["checkout", "-q", "main"]);
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store = RunStore::for_workspace(&paths, &fx.project.join(".beads"));
    let verified = commits.clone();
    store
        .update(&id, Utc::now(), |record| {
            for (blocker, commit) in ["t-e.1", "t-e.2"].into_iter().zip(verified) {
                let mut entry = BeadEntry::new(BeadState::Verified, Utc::now());
                entry.commit = Some(commit);
                record.beads.insert(blocker.to_owned(), entry);
            }
            Ok(())
        })
        .expect("verified beads");

    let text_of = || {
        let status = fx.json(&["delegate", "status", "--json"]);
        let held = held(&status, "t-e.3");
        assert_eq!(held["reason"], "separate_blockers");
        assert_eq!(held["needs_operator"], true);
        held["text"].as_str().expect("text").to_owned()
    };
    let text = text_of();
    assert!(
        text.starts_with("the blockers t-e.1, t-e.2 are on separate branches."),
        "{text}"
    );
    git(
        &fx.project,
        &["merge", "-q", "--no-ff", "-m", "m", "bead/t-e.1"],
    );
    let text = text_of();
    let way_out = format!(
        "merges the branch bead/t-e.2 (commit {})",
        &commits[1][..12]
    );
    assert!(text.contains(&way_out), "{text}");
    assert!(
        text.ends_with("without the work of t-e.1 with `bdm delegate release t-e.1`"),
        "{text}"
    );
    let report = fx.bdm_ok(&["delegate", "status"]);
    assert!(report.contains(&format!("  t-e.3: {text}\n")), "{report}");

    let output = fx.bdm_from(COORDINATOR, &["delegate", "release", "t-e.1"]);
    assert_refused(&output, "only the operator can release a branch");
    let released = fx.bdm_ok(&["delegate", "release", "t-e.1"]);
    let expected = format!(
        "The branch of the bead t-e.1 is released at the commit {}.",
        commits[0]
    );
    assert!(released.starts_with(&expected), "{released}");
    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["can_start"][0]["bead"], "t-e.3");
    assert!(fx.writes().is_empty());
}

#[test]
fn the_operator_takes_a_bead_over_and_ends_an_implement_run() {
    let fx = Fixture::without_server();
    let id = run_record(&fx, RunMode::Implement);

    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["id"], id.as_str());
    assert_eq!(status["state"], "active");
    assert_eq!(status["limits"]["max_workers"], 2);
    assert_eq!(status["coordinator_session"], COORDINATOR);
    assert_eq!(status["coordinator_status"], Value::Null);
    assert_eq!(status["beads"].as_array().map(Vec::len), Some(0));
    let can_start: Vec<&Value> = status["can_start"]
        .as_array()
        .expect("can_start")
        .iter()
        .map(|start| &start["bead"])
        .collect();
    assert_eq!(can_start, ["t-e.1", "t-e.2"]);
    assert_eq!(held(&status, "t-e.3")["reason"], "owned");
    assert_eq!(
        held(&status, "t-e.3")["text"],
        "the bead has the assignee alice"
    );

    coordinator_record(&fx);
    // An implement run has no proposal.
    let output = fx.bdm_from_with_input(
        COORDINATOR,
        &["delegate", "propose", "--file", "-"],
        PROPOSAL,
    );
    assert_refused(
        &output,
        &format!("the delegated run {id} is an implement run"),
    );

    // Only the operator takes a bead over, and only a bead of the scope.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "takeover", "t-e.2"]);
    assert_refused(&output, "only the operator can take a bead over");
    let output = fx.bdm(&["delegate", "takeover", "t-9"]);
    assert_refused(
        &output,
        "the bead t-9 is not in the scope of the delegated run",
    );
    let taken = fx.bdm_ok(&["delegate", "takeover", "t-e.2"]);
    let expected = "The bead t-e.2 is now yours. The run does not touch it again.\n\
                    The run started no worker on it.\n";
    assert_eq!(taken, expected);
    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["beads"][0]["bead"], "t-e.2");
    assert_eq!(status["beads"][0]["state"], "manual");
    assert_eq!(held(&status, "t-e.2")["reason"], "manual");

    // The coordinator escalates a bead with a reason from a file.
    std::fs::write(fx.base.join("why.md"), "The bead has two meanings.\n").expect("reason file");
    let why = fx.base.join("why.md").display().to_string();
    let escalate = ["delegate", "escalate", "t-e.1", "--file", &why];
    let output = fx.bdm_from(COORDINATOR, &escalate);
    let text = stdout_of(&output, &escalate);
    assert!(
        text.starts_with("The bead t-e.1 now needs the operator."),
        "{text}"
    );
    let report = fx.bdm_ok(&["delegate", "status"]);
    assert!(
        report.contains("  t-e.1  escalated  attempts 0  Title of t-e.1\n      note: The bead has two meanings.\n"),
        "{report}"
    );

    // No command wrote to bd, and the handoff writes nothing.
    let report = fx.bdm_ok(&["delegate", "handoff"]);
    let first = format!("Delegated run {id} (implement): ended with a handoff\n");
    assert!(report.starts_with(&first), "{report}");
    assert!(report.contains(&format!("Claimant: {ACTOR}\n")), "{report}");
    assert!(
        report.contains("no push, no pull request and no merge"),
        "{report}"
    );
    assert!(fx.writes().is_empty());
    let output = fx.bdm(&["delegate", "takeover", "t-e.1"]);
    assert_refused(
        &output,
        "this project has no delegated run that is not ended",
    );
}

#[test]
fn an_implement_run_starts_workers_only_with_the_dispatch_and_in_the_limit() {
    let fx = Fixture::new();
    assert_eq!(
        fx.bdm_ok(&["delegate", "status"]),
        "This project has no delegated run.\n"
    );

    // Without --yes and without a terminal, nothing starts.
    let output = fx.bdm(&["delegate", "implement", "--epic", "t-e"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Give --yes"), "{stderr}");
    let summary = String::from_utf8_lossy(&output.stdout);
    assert!(
        summary.starts_with("Delegated run (implement)\n"),
        "{summary}"
    );
    assert!(
        summary.contains("  Scope:       the epic t-e\n"),
        "{summary}"
    );
    assert!(fx.sessions().is_empty());

    let run = fx.json(&[
        "delegate",
        "implement",
        "--epic",
        "t-e",
        "--max-workers",
        "1",
        "--yes",
        "--json",
        "--size",
        SIZE,
    ]);
    let id = run["id"].as_str().expect("run id").to_owned();
    assert_eq!(run["mode"], "implement");
    assert_eq!(run["state"], "active");
    assert_eq!(run["limits"]["max_workers"], 1);
    assert_eq!(run["coordinator_session"], COORDINATOR);
    assert_eq!(run["coordinator_start"]["name"], COORDINATOR);
    assert!(run["coordinator_start"]["started_at"].is_string(), "{run}");
    assert_eq!(run["claimant"], ACTOR);

    // The coordinator is a project session without an owner. Its first
    // prompt names the brief file of the run.
    assert_eq!(fx.session(COORDINATOR)["owner"], Value::Null);
    let argv = fx.argv(COORDINATOR);
    let prompt = argv.last().expect("prompt");
    let start = format!("You are the coordinator of the delegated run {id} of bdm.");
    assert!(prompt.starts_with(&start), "{prompt}");
    let brief = prompt
        .lines()
        .find(|line| line.ends_with("/brief.md"))
        .expect("the path of the brief file");
    let text = std::fs::read_to_string(brief).expect("brief file");
    assert!(text.contains("`bdm delegate dispatch --json`"), "{text}");

    // A second run cannot start.
    let output = fx.bdm(&["delegate", "plan", "--epic", "t-e", "--yes"]);
    assert_refused(&output, &format!("the delegated run {id} is not ended"));

    // The coordinator cannot start a bead agent or a project session with
    // the manual commands, and bdm claims nothing.
    let output = fx.bdm_from(COORDINATOR, &["start", "t-e.1", "--size", SIZE]);
    assert_refused(&output, "starts a worker only with `bdm delegate dispatch`");
    let output = fx.bdm_from(COORDINATOR, &["start", "--project", "--size", SIZE]);
    assert_refused(&output, "starts no project session");
    assert!(fx.writes().is_empty());

    // The manual start of the operator works as before.
    let started = fx.bdm_ok(&["start", "t-9", "--no-worktree", "--size", SIZE]);
    assert!(
        started.contains("Started agent session bdm-t-9 on bead t-9"),
        "{started}"
    );
    assert_eq!(fx.writes(), ["update --claim -- t-9"]);
    assert_eq!(fx.session("bdm-t-9")["owner"], Value::Null);

    // The dispatch claims one free bead for the claimant and starts one
    // worker in a worktree: the limit is 1.
    let output = fx.bdm_from(
        COORDINATOR,
        &["delegate", "dispatch", "--json", "--size", SIZE],
    );
    let args = ["delegate", "dispatch"];
    let report: Value = serde_json::from_str(&stdout_of(&output, &args)).expect("dispatch json");
    assert_eq!(
        report["started"].as_array().map(Vec::len),
        Some(1),
        "{report}"
    );
    let started = &report["started"][0];
    assert_eq!(started["bead"], "t-e.1");
    assert_eq!(started["attempt"], 1);
    assert_eq!(started["session"], "bdm-t-e_1");
    assert_eq!(started["branch"], "bead/t-e.1");
    let tree = fx.project.join(".bdm/worktrees/bdm-t-e_1");
    assert_eq!(started["worktree"], tree.display().to_string());
    assert!(tree.join("README.md").is_file());
    assert_eq!(held(&report, "t-e.2")["reason"], "no_slot");
    assert_eq!(held(&report, "t-e.3")["reason"], "owned");
    // The record has the identity of the worker and its base commit. A
    // later command knows the worker by this identity.
    let record = Path::new(brief).with_file_name("run.json");
    let record = std::fs::read(record).expect("run record");
    let record: Value = serde_json::from_slice(&record).expect("run record");
    let attempt = &record["beads"]["t-e.1"]["history"][0];
    assert_eq!(attempt["phase"], "launched", "{record}");
    assert_eq!(attempt["session"]["name"], "bdm-t-e_1");
    assert!(attempt["session"]["started_at"].is_string(), "{record}");
    assert!(attempt["base_commit"].is_string(), "{record}");
    let status = fx.json(&["delegate", "status", "--json"]);
    assert!(status["coordinator_status"].is_string(), "{status}");
    assert!(status["beads"][0]["status"].is_string(), "{status}");
    let claim = format!(
        "update --if-assignee  --if-status open --assignee {ACTOR} --status in_progress -- t-e.1"
    );
    assert_eq!(fx.writes()[1..], [claim]);
    // The worker is a helper session of the coordinator, with the bead as
    // its prompt and the result note.
    assert_eq!(fx.session("bdm-t-e_1")["owner"], COORDINATOR);
    let argv = fx.argv("bdm-t-e_1");
    let prompt = argv.last().expect("prompt");
    assert!(prompt.contains("Title of t-e.1"), "{prompt}");
    assert!(prompt.contains("bdm claimed the bead for you."), "{prompt}");
    assert!(
        prompt.contains("write your full result to the file"),
        "{prompt}"
    );

    // A second dispatch starts nothing: the slot is in use.
    let output = fx.bdm_from(
        COORDINATOR,
        &["delegate", "dispatch", "--json", "--size", SIZE],
    );
    let report: Value = serde_json::from_str(&stdout_of(&output, &args)).expect("dispatch json");
    assert_eq!(
        report["started"].as_array().map(Vec::len),
        Some(0),
        "{report}"
    );
    assert_eq!(report["running"], 1);
    assert_eq!(held(&report, "t-e.1")["reason"], "running");
    assert_eq!(held(&report, "t-e.2")["reason"], "no_slot");
    assert_eq!(fx.writes().len(), 2);

    // A worker cannot do the steps of the coordinator, and the coordinator
    // cannot do the commands of the operator.
    let output = fx.bdm_from("bdm-t-e_1", &["delegate", "dispatch", "--size", SIZE]);
    assert_refused(&output, "only the coordinator of the delegated run");
    let output = fx.bdm_from(COORDINATOR, &["delegate", "pause"]);
    assert_refused(&output, "only the operator can pause a delegated run");
    let output = fx.bdm_from(COORDINATOR, &["delegate", "takeover", "t-e.2"]);
    assert_refused(&output, "only the operator can take a bead over");

    // A prompt of the coordinator for its worker goes through the retry.
    std::fs::write(fx.base.join("more.md"), "Add a test.\n").expect("prompt file");
    let more = fx.base.join("more.md").display().to_string();
    let output = fx.bdm_from(COORDINATOR, &["send", "bdm-t-e_1", "--file", &more]);
    assert_refused(&output, "`bdm delegate retry t-e.1 --file <FILE>`");

    // The worker did not complete its work, so a check cannot pass.
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let verify = [
        "delegate", "verify", "t-e.1", "--checks", "passed", "--commit", commit,
    ];
    let output = fx.bdm_from(COORDINATOR, &verify);
    assert_refused(
        &output,
        "the bead t-e.1 is not ready for a check that passed",
    );

    // A paused run starts nothing.
    let paused = fx.bdm_ok(&["delegate", "pause"]);
    assert!(
        paused.contains(&format!("The delegated run {id} is paused.")),
        "{paused}"
    );
    let output = fx.bdm_from(COORDINATOR, &["delegate", "dispatch", "--size", SIZE]);
    assert_refused(&output, &format!("the delegated run {id} is paused"));
    fx.bdm_ok(&["delegate", "resume"]);

    // The operator takes a bead over: the run does not start it.
    let taken = fx.bdm_ok(&["delegate", "takeover", "t-e.2"]);
    assert!(taken.contains("The bead t-e.2 is now yours."), "{taken}");
    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["state"], "active");
    let beads = status["beads"].as_array().expect("beads");
    let state_of = |bead: &str| {
        let row = beads.iter().find(|row| row["bead"] == bead);
        row.expect("bead")["state"].clone()
    };
    assert_eq!(state_of("t-e.1"), "running");
    assert_eq!(state_of("t-e.2"), "manual");
    assert_eq!(
        status["can_start"].as_array().map(Vec::len),
        Some(0),
        "{status}"
    );

    // The handoff ends the run and stops nothing.
    let report = fx.bdm_ok(&["delegate", "handoff"]);
    let first = format!("Delegated run {id} (implement): ended with a handoff\n");
    assert!(report.starts_with(&first), "{report}");
    assert!(
        report.contains("  t-e.1  running  attempts 1  Title of t-e.1\n"),
        "{report}"
    );
    assert!(report.contains("      branch: bead/t-e.1\n"), "{report}");
    assert!(
        report.contains("no push, no pull request and no merge"),
        "{report}"
    );
    assert_ne!(fx.session("bdm-t-e_1")["status"], "exited");
    assert_ne!(fx.session(COORDINATOR)["status"], "exited");
    assert!(tree.is_dir());
    assert_eq!(fx.writes().len(), 2);
    let status = fx.json(&["delegate", "status", &id, "--json"]);
    assert_eq!(status["state"], "handed_off");
    let output = fx.bdm_from(COORDINATOR, &["delegate", "dispatch", "--size", SIZE]);
    assert_refused(
        &output,
        "this project has no delegated run that is not ended",
    );
}

/// The limits of Claude Code with 60 percent left, and the lists. Codex gives
/// no limits: its fake CLI does not know the question.
fn lists_and_limits(fx: &Fixture) {
    let window = |kind: &str, minutes: u32| {
        json!({
            "kind": kind,
            "observed_at": Utc::now(),
            "used_percent": 40.0,
            "duration_minutes": minutes,
            "resets_at": Utc::now() + TimeDelta::hours(4),
        })
    };
    let limit = json!({
        "id": "account",
        "name": "account",
        "reached": false,
        "windows": [window("five_hour", 300), window("seven_day", 10080)],
    });
    let stored = json!({
        "format": 1,
        "checked_at": Utc::now(),
        "problem": null,
        "sample": {
            "observed_at": Utc::now(),
            "ordinary_usage_allowed": null,
            "limits": [limit],
        },
    });
    let dir = fx.base.join("data/capacity");
    std::fs::create_dir_all(&dir).expect("capacity directory");
    std::fs::write(dir.join("claude.json"), stored.to_string()).expect("stored limits");
    let path = fx.base.join("config/config.toml");
    let mut config = std::fs::read_to_string(&path).expect("config file");
    config += "[routing.profiles]\n\
               deep = { agent = \"claude\", model = \"model-a\", effort = \"high\" }\n\
               quick = { agent = \"codex\", model = \"model-b\", effort = \"low\" }\n\
               [routing.preferred]\n\
               fix = [\"quick\", \"deep\"]\n\
               docs = [\"quick\"]\n";
    std::fs::write(&path, config).expect("config file");
}

#[test]
fn a_routed_run_gives_each_worker_its_profile_and_holds_without_capacity() {
    let fx = Fixture::new();
    lists_and_limits(&fx);
    let implement = ["delegate", "implement", "--epic", "t-e", "--route-workers"];
    let start = [&implement[..], &["--yes", "--json", "--size", SIZE]].concat();
    let run = fx.json(&start);
    assert_eq!(run["version"], 3, "{run}");
    assert_eq!(run["routing"]["profiles"]["deep"]["agent"], "claude");

    // The coordinator classifies. A project setting that comes later cannot
    // add a profile.
    let project = "[routing]\nallowed_profiles = [\"deep\", \"quick\", \"other\"]\n";
    std::fs::write(fx.project.join(".bdm.toml"), project).expect("project file");
    let dispatch = ["delegate", "dispatch", "--json", "--size", SIZE];
    let tasks = [
        "--task",
        "t-e.1=docs:routine",
        "--task",
        "t-e.2=fix:complex",
    ];
    let args = [&dispatch[..], &tasks[..]].concat();
    let output = fx.bdm_from(COORDINATOR, &args);
    let report: Value = serde_json::from_str(&stdout_of(&output, &args)).expect("dispatch json");
    let started = report["started"].as_array().expect("started");
    assert_eq!(started.len(), 1, "{report}");
    assert_eq!(started[0]["bead"], "t-e.2");
    assert_eq!(started[0]["route"]["profile"], "deep");
    assert_eq!(started[0]["route"]["code"], "fallback");
    let hold = held(&report, "t-e.1");
    assert_eq!(hold["reason"], "capacity", "{report}");
    assert_eq!(hold["capacity"]["rejected"][0]["profile"], "quick");
    // The held bead has no claim and no entry.
    assert!(fx.writes().iter().all(|line| !line.contains("t-e.1")));
    let record = fx.run();
    assert!(!record.beads.contains_key("t-e.1"));
    let route = record.beads["t-e.2"].route().expect("recorded choice");
    assert_eq!(route.choice.model, "model-a");
    let argv = fx.argv("bdm-t-e_2");
    let has = |flag: &str, value: &str| argv.windows(2).any(|pair| pair == [flag, value]);
    assert!(
        has("--model", "model-a") && has("--effort", "high"),
        "{argv:?}"
    );
}

#[test]
fn a_plan_run_writes_beads_only_at_the_accept_and_starts_no_session() {
    let fx = Fixture::new();
    let run = fx.json(&[
        "delegate",
        "plan",
        "--epic",
        "t-e",
        "--goal",
        "Plan the parser.",
        "--yes",
        "--json",
        "--size",
        SIZE,
    ]);
    let id = run["id"].as_str().expect("run id").to_owned();
    assert_eq!(run["mode"], "plan");
    assert_eq!(run["goal"], "Plan the parser.");
    let argv = fx.argv(COORDINATOR);
    let prompt = argv.last().expect("prompt");
    assert!(prompt.contains("The mode is plan.\n"), "{prompt}");
    assert!(
        prompt.contains("Goal of the operator:\nPlan the parser.\n"),
        "{prompt}"
    );

    // The coordinator of a plan run starts no session and no worker.
    for args in [
        &["start", "t-e.1", "--size", SIZE][..],
        &["start", "--project", "--size", SIZE],
    ] {
        let output = fx.bdm_from(COORDINATOR, args);
        assert_refused(&output, &format!("the delegated run {id} is a plan run"));
    }
    let output = fx.bdm_from(COORDINATOR, &["delegate", "dispatch", "--size", SIZE]);
    assert_refused(&output, &format!("the delegated run {id} is a plan run"));

    // Before the proposal, the operator has nothing to accept.
    let output = fx.bdm(&["delegate", "apply", "--yes"]);
    assert_refused(&output, &format!("the delegated run {id} has no proposal"));

    // A proposal with a problem is refused, and bdm keeps nothing.
    let bad = "[[bead]]\nkey = \"a\"\ntitle = \"A\"\ndepends_on = [\"nope\"]\n";
    let propose = ["delegate", "propose", "--file", "-"];
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, bad);
    assert_refused(&output, "the bead a depends on nope");

    let output = fx.bdm_from_with_input(COORDINATOR, &propose, PROPOSAL);
    let text = stdout_of(&output, &propose);
    assert!(
        text.starts_with("bdm has the proposal. It wrote no bead.\n"),
        "{text}"
    );
    assert!(text.contains("Beads: 2 (2 to make)\n"), "{text}");
    assert!(fx.writes().is_empty());

    let shown = fx.bdm_ok(&["delegate", "proposal"]);
    assert!(shown.starts_with(PROPOSAL), "{shown}");
    assert!(
        shown.contains("  parser [make] P2 task: Parse the list\n"),
        "{shown}"
    );
    assert!(
        shown.contains("Questions: 1\n  1. Which format?\n"),
        "{shown}"
    );
    let path = fx.bdm_ok(&["delegate", "proposal", "--path"]);
    assert!(
        path.trim_end()
            .ends_with(&format!("/runs/{id}/proposal.toml")),
        "{path}"
    );

    // Only the operator accepts.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "apply", "--yes"]);
    assert_refused(&output, "only the operator can accept a proposal");
    assert!(fx.writes().is_empty());

    let applied = fx.bdm_ok(&["delegate", "apply", "--yes"]);
    assert!(applied.contains("Made 2 beads.\n"), "{applied}");
    assert!(applied.contains("  t-new1 (key parser)\n"), "{applied}");
    assert!(applied.contains("  t-new2 waits for t-new1\n"), "{applied}");
    assert!(applied.contains("  t-new2 waits for t-e.1\n"), "{applied}");
    assert!(
        applied.contains("The accept started no session."),
        "{applied}"
    );
    assert_eq!(fx.writes(), PROPOSAL_WRITES);

    // The run started only its coordinator.
    let names: Vec<Value> = fx
        .sessions()
        .iter()
        .map(|row| row["session"].clone())
        .collect();
    assert_eq!(names, [COORDINATOR]);
    let status = fx.json(&["delegate", "status", "--json"]);
    assert_eq!(status["applied"]["parser"], "t-new1");
    assert_eq!(status["applied"]["docs"], "t-new2");

    // The coordinator can end its run.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "handoff"]);
    let report = stdout_of(&output, &["delegate", "handoff"]);
    assert!(report.contains("(plan): ended with a handoff"), "{report}");
    assert!(report.contains("  t-new1 (key parser)\n"), "{report}");
    // After the end, the manual commands of this session work again.
    let output = fx.bdm_from(
        COORDINATOR,
        &["start", "t-9", "--no-worktree", "--size", SIZE],
    );
    stdout_of(&output, &["start", "t-9"]);
}

#[test]
fn only_the_right_caller_runs_the_steps_of_a_deliver_run() {
    let fx = Fixture::without_server();
    beadmux_testutil::write_executable(fx.base.join("bin/tmux"), NO_TMUX);
    let id = run_record(&fx, RunMode::Deliver);
    // A name without a session record is the operator, so the agent has one.
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let session: AgentSession = serde_json::from_value(json!({
        "name": "bdm-t-e_1", "bead_id": "t-e.1", "agent": "claude",
        "agent_session_id": null, "workdir": fx.project, "created_at": Utc::now(),
    }))
    .expect("session record");
    SessionStore::for_workspace(&paths, &fx.project.join(".beads"))
        .update(|all| all.push(session))
        .expect("session store");
    // An agent that is not the coordinator runs no step.
    for args in [
        &["integrate"] as &[&str],
        &["review"],
        &["review", "bdm-review-1"],
        &["check"],
        &["findings", "fixed", "1"],
        &["fix", "t-e.1", "--finding", "1"],
        &["summary"],
        &["publish"],
    ] {
        let args = [&["delegate"], args].concat();
        let output = fx.bdm_from("bdm-t-e_1", &args);
        assert_refused(&output, "only the coordinator of the delegated run");
    }
    // Only the operator rejects, and not without a confirmation.
    let reject = ["delegate", "reject", "--yes"];
    for caller in [COORDINATOR, "bdm-t-e_1"] {
        let output = fx.bdm_from(caller, &reject);
        assert_refused(&output, "only the operator can reject a proposal");
    }
    let output = fx.bdm(&["delegate", "reject"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Give --yes"), "{stderr}");
    // The steps of an implement run do not apply.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "dispatch"]);
    assert_refused(&output, &format!("the delegated run {id} is a deliver run"));

    // Only the operator gives a taken-over bead back.
    let store = RunStore::for_workspace(&paths, &fx.project.join(".beads"));
    let manual = store.update(&id, Utc::now(), |run| {
        let entry = BeadEntry::new(BeadState::Manual, Utc::now());
        run.beads.insert("t-e.1".to_owned(), entry);
        Ok(())
    });
    manual.expect("manual bead");
    let commit = "1".repeat(40);
    let verify = [
        "delegate", "verify", "t-e.1", "--checks", "passed", "--commit", &commit,
    ];
    let refusal = "only the operator can verify a bead that the operator took over";
    assert_refused(&fx.bdm_from(COORDINATOR, &verify), refusal);
    let failed = ["delegate", "verify", "t-e.1", "--checks", "failed"];
    assert_refused(&fx.bdm_from(COORDINATOR, &failed), refusal);
    // The operator gets past the guard. This run has no proposal record.
    // Each refusal changes nothing.
    let file = store.record_file(&id).expect("record file");
    let before = std::fs::read(&file).expect("run record");
    assert_refused(&fx.bdm(&verify), "has no proposal record");
    assert_refused(&fx.bdm(&failed), "a failed check has no effect");
    assert_eq!(std::fs::read(&file).expect("run record"), before);
    assert!(fx.writes().is_empty());

    // The status and the end work also without a proposal record.
    let status = fx.bdm_ok(&["delegate", "status"]);
    let first = format!("Delegated run {id} (deliver): active\n");
    assert!(status.starts_with(&first), "{status}");
    assert!(
        status.contains("bdm cannot read the proposal: "),
        "{status}"
    );
    let text = fx.bdm_ok(&reject);
    assert!(text.contains("All branches, worktrees and sessions stay"));
    let json = fx.bdm_ok(&["delegate", "status", "--json"]);
    let value: Value = serde_json::from_str(&json).expect("one JSON object");
    assert_eq!(value["state"], "handed_off");
    assert_eq!(value["note"], "The operator rejected the proposal.");
    assert!(value["deliver"]["error"].is_string(), "{value}");
    assert!(fx.writes().is_empty());

    // A plan run has no proposal of commits to reject.
    let id = run_record(&fx, RunMode::Plan);
    let expected = format!("the delegated run {id} is not a deliver run");
    assert_refused(&fx.bdm(&reject), &expected);
    assert_refused(&fx.bdm(&["delegate", "integrate"]), &expected);
}

#[test]
fn a_project_can_turn_the_delegated_runs_off() {
    let fx = Fixture::new();
    std::fs::write(
        fx.project.join(".bdm.toml"),
        "[delegate]\nenabled = false\n",
    )
    .expect("project settings");
    let output = fx.bdm(&["delegate", "implement", "--epic", "t-e", "--yes"]);
    assert_refused(&output, "delegated runs are off for this project");
    let output = fx.bdm(&["delegate", "deliver", "--yes"]);
    assert_refused(&output, "delegated runs are off for this project");
    assert!(fx.sessions().is_empty());
    // The manual workflow does not change.
    let started = fx.bdm_ok(&["start", "t-9", "--no-worktree", "--size", SIZE]);
    assert!(
        started.contains("Started agent session bdm-t-9"),
        "{started}"
    );
    let project = fx.bdm_ok(&["start", "--project", "--json", "--size", SIZE]);
    let row: Value = serde_json::from_str(&project).expect("one JSON object");
    assert_eq!(row["session"], COORDINATOR);
    // A project session of the operator is not a coordinator: it starts a
    // helper session as before.
    let output = fx.bdm_from(
        COORDINATOR,
        &["start", "t-e.1", "--no-worktree", "--size", SIZE],
    );
    stdout_of(&output, &["start", "t-e.1"]);
    assert_eq!(fx.session("bdm-t-e_1")["owner"], COORDINATOR);
}

/// `bdm` cannot prove who the caller is, so it refuses the coordinator too.
/// The error names the cause, and the operator can go on.
#[test]
fn a_command_of_the_coordinator_names_session_records_that_bdm_cannot_read() {
    let fx = Fixture::without_server();
    beadmux_testutil::write_executable(fx.base.join("bin/tmux"), NO_TMUX);
    run_record(&fx, RunMode::Plan);
    coordinator_record(&fx);
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let file = paths.sessions_file(&fx.project.join(".beads"));
    let records = std::fs::read(&file).expect("session records");
    std::fs::write(&file, "{").expect("session records");
    let propose = ["delegate", "propose", "--file", "-"];
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, PROPOSAL);
    assert_refused(&output, "cannot find the session record of the caller");
    assert_refused(&output, &file.display().to_string());
    let output = fx.bdm_from(COORDINATOR, &["delegate", "apply", "--yes"]);
    assert_refused(&output, "cannot find the session record of the caller");
    fx.bdm_ok(&["delegate", "pause"]);
    fx.bdm_ok(&["delegate", "resume"]);

    std::fs::write(&file, records).expect("session records");
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, PROPOSAL);
    stdout_of(&output, &propose);
}

#[test]
fn a_caller_with_an_unknown_session_name_is_not_the_operator() {
    let fx = Fixture::new();
    let unknown = "BDM_SESSION has the name \"bdm-nope\"";
    let implement = [
        "delegate",
        "implement",
        "--epic",
        "t-e",
        "--yes",
        "--size",
        SIZE,
    ];
    assert_refused(&fx.bdm_from("bdm-nope", &implement), unknown);
    assert!(fx.sessions().is_empty());
    assert_eq!(fx.bdm_ok(&["delegate", "status", "--json"]), "null\n");

    run_record(&fx, RunMode::Plan);
    let propose = ["delegate", "propose", "--file", "-"];
    let output = fx.bdm_from_with_input("bdm-nope", &propose, PROPOSAL);
    assert_refused(&output, unknown);
    // The name of the coordinator without a session is not the coordinator.
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, PROPOSAL);
    assert_refused(&output, "only the coordinator of the delegated run");
    coordinator_record(&fx);
    let output = fx.bdm_from_with_input(COORDINATOR, &propose, PROPOSAL);
    stdout_of(&output, &propose);
    let output = fx.bdm_from("bdm-nope", &["delegate", "apply", "--yes"]);
    assert_refused(&output, unknown);
    assert!(fx.writes().is_empty());
}

#[test]
fn an_agent_that_changes_bdm_session_is_not_the_operator() {
    let fx = Fixture::new();
    fx.bdm_ok(&["start", "t-9", "--no-worktree", "--size", SIZE]);
    let worker = "bdm-t-9";
    fx.argv(worker);
    let implement = ["delegate", "implement", "--epic", "t-e", "--yes"];
    let output = fx.bdm_in_pane(worker, None, &implement);
    assert_refused(&output, "This command runs in the agent session bdm-t-9");
    assert_eq!(fx.bdm_ok(&["delegate", "status", "--json"]), "null\n");

    let plan = ["delegate", "plan", "--epic", "t-e", "--yes", "--size", SIZE];
    fx.bdm_ok(&plan);
    fx.argv(COORDINATOR);
    let file = fx.base.join("proposal.toml");
    std::fs::write(&file, PROPOSAL).expect("proposal file");
    let file = file.display().to_string();
    let propose = ["delegate", "propose", "--file", &file];
    let apply = ["delegate", "apply", "--yes"];
    let writes = fx.writes();

    // The worker is not the coordinator, also with its name.
    let output = fx.bdm_in_pane(worker, Some(COORDINATOR), &propose);
    assert_refused(&output, "This command runs in the agent session bdm-t-9");
    // The coordinator without its name is still the coordinator.
    let output = fx.bdm_in_pane(COORDINATOR, None, &propose);
    stdout_of(&output, &propose);
    let output = fx.bdm_in_pane(COORDINATOR, None, &apply);
    assert_refused(&output, "This command runs in the coordinator session");
    let output = fx.bdm_in_pane(worker, None, &apply);
    assert_refused(&output, "This command runs in the agent session bdm-t-9");
    for args in ACTIONS {
        let output = fx.bdm_in_pane(COORDINATOR, None, args);
        assert_refused(&output, "This command runs in the coordinator session");
        let output = fx.bdm_in_pane(worker, None, args);
        assert_refused(&output, "This command runs in the agent session bdm-t-9");
    }
    assert_eq!(fx.writes(), writes);
}

#[test]
fn a_failed_check_says_what_bd_shows() {
    let fx = Fixture::without_server();
    let id = run_record(&fx, RunMode::Implement);
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store = RunStore::for_workspace(&paths, &fx.project.join(".beads"));
    let running = store.update(&id, Utc::now(), |run| {
        for bead in ["t-e.1", "t-e.3"] {
            let entry = BeadEntry::new(BeadState::Running, Utc::now());
            run.beads.insert(bead.to_owned(), entry);
        }
        Ok(())
    });
    running.expect("running beads");
    // Another person has the bead.
    let text = fx.bdm_ok(&["delegate", "verify", "t-e.3", "--checks", "failed"]);
    let first = "The check of the bead t-e.3 failed. alice has the bead, so bdm changed nothing \
                 in bd (status in_progress).\n";
    assert!(text.starts_with(first), "{text}");
    assert!(!text.contains("bdm delegate retry"), "{text}");
    // Nobody has the bead, and it is open.
    let text = fx.bdm_ok(&["delegate", "verify", "t-e.1", "--checks", "failed"]);
    let first = "The check of the bead t-e.1 failed. bd shows the bead with the status open.\n";
    assert!(text.starts_with(first), "{text}");
    assert!(fx.writes().is_empty());
}
