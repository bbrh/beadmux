//! End-to-end tests of a deliver run (ARCHITECTURE 8.21) with the real
//! `bdm` binary and temporary git repositories. `bd`, `gh`, `ssh` and the
//! agent are fake scripts. No test starts a real agent CLI, and no test can
//! make a connection: git gets the fake `ssh` from `GIT_SSH_COMMAND`, and
//! the host `github.test` does not exist.
//!
//! The file has two groups of tests:
//!
//! - The tests with [`Fixture::prepared`] start no session. The test writes
//!   the records that a start writes: ended workers, an ended reviewer and
//!   an ended validation session. All steps after that go through the
//!   binary. A small `tmux` script says that no server runs, which is true
//!   for these tests. They prove nothing about a live session.
//! - The tests of the module `live` use a private tmux server and the fake
//!   agent for the full flows. They fail without tmux.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beadmux_beads::Bead;
use beadmux_core::delegate::deliver::{
    CheckRequest, ProposalRecord, ProposalStore, PublishAuthority, ValidationRun, prepare,
};
use beadmux_core::delegate::{
    BeadEntry, BeadState, NewRun, RunAgent, RunLimits, RunMode, RunRecord, RunScope, RunState,
    RunStore,
};
use beadmux_core::pull_request::SystemRunner;
use beadmux_core::{AgentSession, CheckConfig, Paths, SessionStore};
use chrono::Utc;
use serde_json::{Value, json};

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
const WAIT: Duration = Duration::from_secs(20);
const SIZE: &str = "100x30";
const ACTOR: &str = "Operator";
/// The coordinator of the source run.
const SOURCE_COORDINATOR: &str = "bdm-root-project";
/// The coordinator of the deliver run in the tests without a session.
const COORDINATOR: &str = "bdm-root-project-2";
const URL: &str = "git@github.test:acme/app.git";
/// The check that passes in each worktree.
const PASS: (&str, &[&str]) = ("test", &["test", "-f", "README.md"]);

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);

/// `bd` with a state: the directory `bd/<id>` has the fixed fields, the
/// status, the assignee, the comments and the metadata of one bead. It
/// checks the guards of `bd update`. `create` makes only decision records.
const FAKE_BD: &str = r#"#!/bin/sh
dir='@BASE@/bd'
row() {
  printf '{%s, "status": "%s"' "$(cat "$dir/$1/fields")" "$(cat "$dir/$1/status")"
  if [ -s "$dir/$1/assignee" ]; then printf ', "assignee": "%s"' "$(cat "$dir/$1/assignee")"; fi
  if [ -f "$dir/$1/metadata" ]; then printf ', "metadata": %s' "$(cat "$dir/$1/metadata")"; fi
  printf '}'
}
rows() {
  sep=''
  printf '['
  for id in "$@"; do
    [ -d "$dir/$id" ] || continue
    printf '%s' "$sep"
    row "$id"
    sep=','
  done
  echo ']'
}
command="$1"
shift
case "$command" in
  where) echo '{"path": "@WS@", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  list)
    ids="$(ls "$dir")"
    for arg in "$@"; do
      case "$arg" in
        --id=*) ids="$(printf '%s' "${arg#--id=}" | tr ',' ' ')" ;;
        --label=*) ids="$(cd "$dir" && ls -d t-d* 2>/dev/null)" ;;
      esac
    done
    rows $ids
    ;;
  ready)
    open=''
    for id in $(ls "$dir"); do
      case "$id" in t-e | t-d*) continue ;; esac
      if [ "$(cat "$dir/$id/status")" = open ]; then open="$open $id"; fi
    done
    rows $open
    ;;
  show)
    if [ ! -d "$dir/$3" ]; then
      echo "Error: no issue found matching \"$3\"" >&2
      exit 1
    fi
    rows "$3"
    ;;
  comments)
    if [ "$1" = add ]; then
      printf '%s\n' "$4" >> "$dir/$3/comments"
      exit 0
    fi
    sep=''
    printf '['
    if [ -f "$dir/$3/comments" ]; then
      while IFS= read -r text; do
        printf '%s{"id": 1, "issue_id": "%s", "text": "%s", "created_at": "2026-12-29T09:00:00Z"}' "$sep" "$3" "$text"
        sep=','
      done < "$dir/$3/comments"
    fi
    echo ']'
    ;;
  update)
    unset want has new who meta
    while [ $# -gt 0 ]; do
      case "$1" in
        --claim) new=in_progress ;;
        --if-status) want="$2"; shift ;;
        --if-status=*) want="${1#*=}" ;;
        --if-assignee) has="$2"; shift ;;
        --if-assignee=*) has="${1#*=}" ;;
        --status) new="$2"; shift ;;
        --status=*) new="${1#*=}" ;;
        --assignee) who="$2"; shift ;;
        --assignee=*) who="${1#*=}" ;;
        --set-metadata=bdm_decision=*) meta="${1#--set-metadata=bdm_decision=}" ;;
        --append-notes=*) ;;
        --) id="$2"; break ;;
        *) echo "fake bd: unknown flag $1" >&2; exit 1 ;;
      esac
      shift
    done
    if [ -n "$want" ] && [ "$want" != "$(cat "$dir/$id/status")" ]; then exit 13; fi
    if [ -n "${has+set}" ] && [ "$has" != "$(cat "$dir/$id/assignee" 2>/dev/null)" ]; then exit 13; fi
    if [ -n "$new" ]; then echo "$new" > "$dir/$id/status"; fi
    if [ -n "${who+set}" ]; then printf '%s' "$who" > "$dir/$id/assignee"; fi
    if [ -n "$meta" ]; then printf '{"bdm_decision": %s}' "$meta" > "$dir/$id/metadata"; fi
    ;;
  close)
    for id in "$@"; do :; done
    echo closed > "$dir/$id/status"
    ;;
  create)
    n=1
    while [ -d "$dir/t-d$n" ]; do n=$((n + 1)); done
    for arg in "$@"; do
      case "$arg" in
        --title=*) title="${arg#--title=}" ;;
        --type=decision) kind=decision ;;
        --metadata=*) meta="${arg#--metadata=}" ;;
      esac
    done
    if [ "$kind" != decision ]; then echo "fake bd: not a decision" >&2; exit 1; fi
    mkdir "$dir/t-d$n"
    printf '"id": "t-d%s", "title": "%s", "issue_type": "decision", "labels": ["bdm-decision"], "priority": 1, "created_at": "2026-12-29T09:00:00Z", "updated_at": "2026-12-29T09:00:00Z"' "$n" "$title" > "$dir/t-d$n/fields"
    printf '%s' "$meta" > "$dir/t-d$n/metadata"
    echo open > "$dir/t-d$n/status"
    printf '{"id": "t-d%s"}\n' "$n"
    ;;
  *) echo "fake bd: unknown command $command" >&2; exit 1 ;;
esac
"#;

/// The part of GitHub that a publish uses. `github/<n>.json` is one pull
/// request, and `github/<n>.body` is its text. A call that contains the word
/// in the file `github/fail` fails. `github/calls.log` has all calls, but
/// the read of the merged pull requests, which each worktree check of `bdm`
/// makes, is in `github/reads.log`.
const FAKE_GH: &str = r#"#!/bin/sh
dir='@BASE@/github'
case "$*" in
  "pr list --state merged "*) echo "$*" >> "$dir/reads.log"; echo '[]'; exit 0 ;;
esac
echo "$*" >> "$dir/calls.log"
if [ -f "$dir/fail" ]; then
  word="$(cat "$dir/fail")"
  case "$*" in *"$word"*) echo 'HTTP 502' >&2; exit 1 ;; esac
fi
for arg in "$@"; do
  case "$arg" in
    --repo=github.test/acme/app | --hostname=github.test) host=ok ;;
    --head=*) head="${arg#*=}" ;;
    --base=*) base="${arg#*=}" ;;
    --body-file=* | --input=*) file="${arg#*=}" ;;
    repos/acme/app/pulls/*) number="${arg##*/}" ;;
  esac
done
if [ "$host" != ok ]; then echo "fake gh: wrong host: $*" >&2; exit 1; fi
case "$1 $2" in
  "pr list")
    sep=''
    printf '['
    for pull in "$dir"/*.json; do
      grep -q "\"headRefName\": \"$head\"" "$pull" 2>/dev/null || continue
      printf '%s' "$sep"
      cat "$pull"
      sep=','
    done
    echo ']'
    ;;
  "pr create")
    n=1
    while [ -f "$dir/$n.json" ]; do n=$((n + 1)); done
    url="https://github.test/acme/app/pull/$n"
    cp "$file" "$dir/$n.body"
    printf '{"number": %s, "url": "%s", "state": "OPEN", "headRefName": "%s", "baseRefName": "%s", "isCrossRepository": false}' "$n" "$url" "$head" "$base" > "$dir/$n.json"
    echo "$url"
    ;;
  "api --method=PATCH") cp "$file" "$dir/$number.body" ;;
  *) echo "fake gh: unknown call $*" >&2; exit 1 ;;
esac
"#;

/// Runs the git command of the connection on this computer, in the
/// directory with the bare repository. With the file `down`, it fails like a
/// network without a connection. The first argument is an option of git or
/// the host, and the last one is the command.
const FAKE_SSH: &str = r#"#!/bin/sh
echo call >> '@BASE@/ssh.log'
if [ -e '@BASE@/down' ]; then echo 'the network is down' >&2; exit 255; fi
for last; do :; done
cd '@BASE@/remotes' && exec sh -c "$last"
"#;

/// Says that no tmux server runs. Only for the tests that start no session.
const NO_TMUX: &str = r#"#!/bin/sh
if [ "$1" = "-V" ]; then echo 'tmux 3.5a'; exit 0; fi
echo 'no server running on /nowhere' >&2
exit 1
"#;

/// Answers `--version`, writes its arguments, and gives its status with the
/// hook that Claude Code runs at the end of a turn. The line `run <file>`
/// stands for the work of the agent: the agent runs the script in its
/// working directory, and `<file>.done` gets the exit code. Each other line,
/// for example a prompt of `bdm`, goes to the file `argv/<session>.input`.
const FAKE_AGENT: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Fake Agent)"; exit 0; fi
if [ "$1" = "session" ]; then exit 0; fi
idle() { '@BDM@' hook --event Stop --status idle < /dev/null; }
dir="$BDM_DATA_DIR/argv"
mkdir -p "$dir"
for arg in "$@"; do printf '%s\0' "$arg"; done > "$dir/$BDM_SESSION.tmp"
idle
mv "$dir/$BDM_SESSION.tmp" "$dir/$BDM_SESSION"
echo "fake agent ready"
while IFS= read -r line; do
  case "$line" in
    "run "*)
      script="${line#run }"
      sh "$script" > "$script.log" 2>&1
      echo $? > "$script.tmp"
      idle
      mv "$script.tmp" "$script.done"
      ;;
    *) printf '%s\n' "$line" >> "$dir/$BDM_SESSION.input" ;;
  esac
done
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    project: PathBuf,
    socket: String,
    /// The first commit of `main`.
    main: String,
}

impl Fixture {
    /// A project with the epic `t-e` and its open beads `t-e.1` and `t-e.2`,
    /// and the bare remote `acme/app.git`, which has `main`.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        let project = base.join("project");
        let workspace = project.join(".beads");
        for path in ["project/.beads", "bin", "config", "github", "scripts"] {
            std::fs::create_dir_all(base.join(path)).expect("directory");
        }
        let script = |path: &str, text: &str| {
            let text = text
                .replace("@BASE@", &base.display().to_string())
                .replace("@WS@", &workspace.display().to_string())
                .replace("@BDM@", BDM);
            beadmux_testutil::write_executable(base.join(path), &text);
        };
        script("bd.sh", FAKE_BD);
        script("agent.sh", FAKE_AGENT);
        script("ssh.sh", FAKE_SSH);
        script("bin/gh", FAKE_GH);
        beadmux_testutil::fake_bwrap(&base.join("bin"));

        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let mut fx = Self {
            _dir: dir,
            socket: format!("bdm-test-{}-deliver-{n}", std::process::id()),
            main: String::new(),
            base,
            project,
        };
        fx.set_config("", &[PASS]);
        for (id, kind) in [("t-e", "epic"), ("t-e.1", "task"), ("t-e.2", "task")] {
            let parent = if kind == "epic" {
                ""
            } else {
                r#", "parent": "t-e""#
            };
            let fields = format!(
                r#""id": "{id}", "title": "Title of {id}", "description": "Do {id}.", "priority": 2, "issue_type": "{kind}", "created_at": "2026-12-29T09:00:00Z", "updated_at": "2026-12-29T09:00:00Z"{parent}"#
            );
            std::fs::create_dir_all(fx.bead_file(id, "")).expect("bead directory");
            std::fs::write(fx.bead_file(id, "fields"), fields).expect("bead");
            fx.set_bead(id, "open");
        }

        let remote = fx.base.join("remotes/acme/app.git");
        std::fs::create_dir_all(&remote).expect("remote directory");
        fx.git(&remote, &["init", "-q", "--bare", "-b", "main"]);
        fx.git(&fx.project, &["init", "-q", "-b", "main"]);
        // A sandboxed agent does not get the git variables of the test, so
        // the project replaces settings of the user that a commit reads.
        let hooks = fx.project.join(".git/hooks").display().to_string();
        for (key, value) in [
            ("user.name", "test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", &hooks),
            ("remote.origin.url", URL),
        ] {
            fx.git(&fx.project, &["config", key, value]);
        }
        fx.main = fx.commit(&fx.project, "README.md", "one\ntwo\nthree\n");
        let remote = remote.display().to_string();
        fx.git(&fx.project, &["push", "-q", &remote, "main:main"]);
        fx
    }

    /// The global configuration: the fake agent, `extra` and the checks.
    fn set_config(&self, extra: &str, checks: &[(&str, &[&str])]) {
        let agent = self.base.join("agent.sh");
        let mut text = format!("{extra}\n");
        for id in ["claude", "codex", "opencode"] {
            text += &format!("[agents.{id}]\ncommand = \"{}\"\n", agent.display());
        }
        for (name, command) in checks {
            text += &format!(
                "[[delegate.checks]]\nname = \"{name}\"\ncommand = {}\n",
                json!(command)
            );
        }
        std::fs::write(self.base.join("config/config.toml"), text).expect("config file");
    }

    fn bead_file(&self, id: &str, name: &str) -> PathBuf {
        self.base.join("bd").join(id).join(name)
    }

    fn set_bead(&self, id: &str, status: &str) {
        std::fs::write(self.bead_file(id, "status"), format!("{status}\n")).expect("bead status");
    }

    fn bead_status(&self, id: &str) -> String {
        read(&self.bead_file(id, "status")).trim().to_owned()
    }

    fn comments(&self, id: &str) -> String {
        read(&self.bead_file(id, "comments"))
    }

    /// Puts the fakes in the environment of `command`. The user
    /// configuration of git does not apply, because it can change a URL.
    fn environment(&self, command: &mut Command) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        command
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .env("GIT_SSH_COMMAND", self.base.join("ssh.sh"))
            .env("GIT_SSH_VARIANT", "ssh")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env("BEADS_ACTOR", ACTOR);
        for name in [
            "BEADS_DIR",
            "BDM_SESSION",
            "TMUX",
            "TMUX_PANE",
            "GIT_DIR",
            "GIT_WORK_TREE",
        ] {
            command.env_remove(name);
        }
        command.stdin(Stdio::null());
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        self.environment(&mut command);
        let output = command.arg("-C").arg(dir).args(args).output();
        let output = output.expect("run git");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {error}");
        let text = String::from_utf8(output.stdout).expect("utf-8");
        text.trim().to_owned()
    }

    /// Commits `text` as the file `name` in `dir`, and gives the commit.
    fn commit(&self, dir: &Path, name: &str, text: &str) -> String {
        std::fs::write(dir.join(name), text).expect("file");
        self.git(dir, &["add", name]);
        self.git(dir, &["commit", "-q", "-m", &format!("Change {name}")]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    /// The commit of `branch` in the project. `None`: no such branch.
    fn head(&self, branch: &str) -> Option<String> {
        let name = format!("refs/heads/{branch}");
        let format = "--format=%(objectname)";
        let text = self.git(&self.project, &["for-each-ref", format, &name]);
        (!text.is_empty()).then_some(text)
    }

    /// The branches of the remote with their commits.
    fn remote_branches(&self) -> Vec<String> {
        let remote = self.base.join("remotes/acme/app.git");
        let format = "--format=%(refname:short) %(objectname)";
        let text = self.git(&remote, &["for-each-ref", format]);
        text.lines().map(str::to_owned).collect()
    }

    /// Checks that `bdm` made no connection, changed nothing on the remote
    /// and asked GitHub for nothing but its merged pull requests.
    fn assert_no_remote_call(&self) {
        assert_eq!(read(&self.base.join("ssh.log")), "");
        assert_eq!(read(&self.base.join("github/calls.log")), "");
        assert_eq!(self.remote_branches(), [format!("main {}", self.main)]);
    }

    fn pull_requests(&self) -> usize {
        let files = std::fs::read_dir(self.base.join("github")).expect("github");
        files
            .filter_map(|file| file.ok()?.path().extension().map(|e| e == "json"))
            .filter(|json| *json)
            .count()
    }

    fn command(&self, caller: Option<&str>, args: &[&str]) -> Command {
        let mut command = Command::new(BDM);
        self.environment(&mut command);
        command
            .arg("--bd")
            .arg(self.base.join("bd.sh"))
            .args(["--socket", &self.socket, "-C"])
            .arg(&self.project)
            .args(args);
        if let Some(caller) = caller {
            command.env("BDM_SESSION", caller);
        }
        command
    }

    /// `bdm` as the operator.
    fn bdm(&self, args: &[&str]) -> Output {
        self.command(None, args).output().expect("run bdm")
    }

    fn bdm_from(&self, caller: &str, args: &[&str]) -> Output {
        self.command(Some(caller), args).output().expect("run bdm")
    }

    fn bdm_ok(&self, args: &[&str]) -> String {
        stdout_of(&self.bdm(args), args)
    }

    /// One `bdm delegate` command of the coordinator `caller`.
    fn step_of(&self, caller: &str, args: &[&str]) -> String {
        let args = [&["delegate"], args].concat();
        stdout_of(&self.bdm_from(caller, &args), &args)
    }

    fn step(&self, args: &[&str]) -> String {
        self.step_of(COORDINATOR, args)
    }

    fn json_of(&self, caller: &str, args: &[&str]) -> Value {
        let text = self.step_of(caller, &[args, &["--json"]].concat());
        serde_json::from_str(&text).expect("one JSON value")
    }

    fn json(&self, args: &[&str]) -> Value {
        self.json_of(COORDINATOR, args)
    }

    fn status(&self) -> Value {
        let text = self.bdm_ok(&["delegate", "status", "--json"]);
        serde_json::from_str(&text).expect("one JSON value")
    }

    /// The names of the reasons why the proposal is not ready.
    fn reasons(&self) -> Vec<String> {
        let status = self.status();
        let verdict = &status["deliver"]["verdict"];
        let reasons = verdict["reasons"].as_array();
        let reasons: Vec<String> = reasons
            .unwrap_or_else(|| panic!("no verdict: {status}"))
            .iter()
            .map(|reason| text_of(&reason["name"]))
            .collect();
        assert_eq!(verdict["ready"], reasons.is_empty(), "{verdict}");
        reasons
    }

    fn next_steps(&self) -> String {
        let status = self.status();
        let steps = status["deliver"]["next_steps"].as_array().expect("steps");
        let steps: Vec<String> = steps.iter().map(text_of).collect();
        steps.join("\n")
    }

    /// Writes `text` to a file for a command, and gives its path.
    fn file(&self, name: &str, text: &str) -> String {
        let path = self.base.join(name);
        std::fs::write(&path, text).expect("file");
        path.display().to_string()
    }

    fn paths(&self) -> Paths {
        Paths::new(self.base.join("config"), self.base.join("data"))
    }

    fn runs(&self) -> RunStore {
        RunStore::for_workspace(&self.paths(), &self.project.join(".beads"))
    }

    fn tree(&self, session: &str) -> PathBuf {
        self.project.join(".bdm/worktrees").join(session)
    }

    /// The coordinator `caller` asks the question `title`
    /// for the run `run`. Gives the id of the decision.
    fn ask(&self, caller: &str, run: &str, title: &str) -> String {
        let args = [
            "decisions",
            "ask",
            "--kind",
            "trade_off",
            "--title",
            title,
            "--option",
            "one=Keep the first text",
            "--option",
            "two=Keep the second text",
            "--recommend",
            "two",
            "--rationale",
            "It is newer.",
            "--key",
            "conflict",
            "--run",
            run,
            "--json",
        ];
        let text = stdout_of(&self.bdm_from(caller, &args), &args);
        let value: Value = serde_json::from_str(&text).expect("one JSON value");
        text_of(&value["id"])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Without a server, this gives only an error.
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

/// The records of a run without a session.
impl Fixture {
    /// The project after an implement run: the ended workers of the two
    /// beads committed `files` (one file for each bead), and the coordinator
    /// verified the commits. Then the operator started a deliver run.
    fn prepared(files: [(&str, &str); 2], publish: bool) -> Self {
        let fx = Self::new();
        beadmux_testutil::write_executable(fx.base.join("bin/tmux"), NO_TMUX);
        fx.source_run(files);
        fx.deliver_run(publish);
        fx
    }

    fn sessions(&self) -> SessionStore {
        SessionStore::for_workspace(&self.paths(), &self.project.join(".beads"))
    }

    /// Adds the record of an ended session with the fields `more`.
    fn add_session(&self, name: &str, more: &Value) {
        let mut session = json!({
            "name": name, "bead_id": "", "agent": "claude", "agent_session_id": null,
            "workdir": self.tree(name), "created_at": Utc::now(),
        });
        let fields = session.as_object_mut().expect("object");
        fields.extend(more.as_object().expect("object").clone());
        let session: AgentSession = serde_json::from_value(session).expect("session record");
        let added = self.sessions().update(|all| all.push(session));
        added.expect("session store");
        std::fs::create_dir_all(self.paths().session_result_dir(name)).expect("result directory");
    }

    fn write_result(&self, session: &str, text: &str) {
        std::fs::write(self.paths().session_result_file(session), text).expect("result");
    }

    fn new_run(&self, mode: RunMode, source_run: Option<String>) -> NewRun {
        NewRun {
            mode,
            source_run,
            goal: "Make the list command.".to_owned(),
            scope: RunScope {
                epic: None,
                beads: vec!["t-e.1".to_owned(), "t-e.2".to_owned()],
                excluded: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: ACTOR.to_owned(),
            project_root: self.project.clone(),
            routing: None,
        }
    }

    fn change_run(&self, id: &str, change: impl FnOnce(&mut RunRecord)) -> RunRecord {
        let changed = self.runs().update(id, Utc::now(), |run| {
            change(run);
            Ok(run.clone())
        });
        changed.expect("run record")
    }

    fn source_run(&self, files: [(&str, &str); 2]) {
        let id = self
            .runs()
            .create(self.new_run(RunMode::Implement, None), Utc::now())
            .expect("source run")
            .id;
        let mut entries = Vec::new();
        for (bead, (name, text)) in ["t-e.1", "t-e.2"].into_iter().zip(files) {
            let (session, branch) = (worker_of(bead), format!("bead/{bead}"));
            let tree = self.tree(&session);
            let path = tree.display().to_string();
            let add = ["worktree", "add", "-q", "-b", &branch, &path, "main"];
            self.git(&self.project, &add);
            let commit = self.commit(&tree, name, text);
            self.add_session(
                &session,
                &json!({
                    "bead_id": bead, "owner": SOURCE_COORDINATOR, "start_commit": self.main,
                    "worktree": {"path": tree, "branch": branch},
                }),
            );
            self.write_result(&session, "Done.\n");
            self.set_bead(bead, "closed");
            let mut entry = BeadEntry::new(BeadState::Verified, Utc::now());
            entry.session = Some(session);
            entry.branch = Some(branch);
            entry.worktree = Some(tree);
            entry.commit = Some(commit);
            entries.push((bead.to_owned(), entry));
        }
        self.change_run(&id, |run| {
            run.coordinator_session = Some(SOURCE_COORDINATOR.to_owned());
            run.beads.extend(entries);
            run.state = RunState::HandedOff;
        });
    }

    /// Makes the records that the start of a deliver run makes, without its
    /// coordinator session. The binary cannot start a run without tmux.
    fn deliver_run(&self, publish: bool) {
        let runs = self.runs();
        let source = runs.list().expect("runs").remove(0);
        let mut list = Command::new(self.base.join("bd.sh"));
        let beads = list.arg("list").output().expect("run the fake bd").stdout;
        let beads: Vec<Bead> = serde_json::from_slice(&beads).expect("beads");
        // `prepare` only reads the local repository.
        let runner = SystemRunner::default();
        let mut proposal = tokio::runtime::Runtime::new()
            .expect("tokio")
            .block_on(prepare(&runner, &source, &[], &beads, "main"))
            .expect("proposal");
        proposal.authority = publish.then(|| PublishAuthority {
            remote: "origin".to_owned(),
            url: URL.to_owned(),
            target: "main".to_owned(),
        });
        let new = self.new_run(RunMode::Deliver, Some(source.id));
        let run = runs.create(new, Utc::now()).expect("deliver run");
        let run = self.change_run(&run.id, |run| {
            run.coordinator_session = Some(COORDINATOR.to_owned());
        });
        let store = ProposalStore::new(&runs);
        store.create(&run, proposal, Utc::now()).expect("proposal");
    }

    fn run_id(&self) -> String {
        let run = self.runs().open_run().expect("runs").expect("open run");
        run.id
    }

    fn proposal(&self) -> ProposalRecord {
        let store = ProposalStore::new(&self.runs());
        store.load(&self.run_id()).expect("proposal")
    }

    fn proposal_head(&self) -> String {
        self.proposal().head.expect("an integrated proposal")
    }

    /// A detached worktree at `commit` for the evidence session `name`.
    fn detached(&self, name: &str, commit: &str) -> PathBuf {
        let tree = self.tree(name);
        let path = tree.display().to_string();
        let add = ["worktree", "add", "-q", "--detach", &path, commit];
        self.git(&self.project, &add);
        tree
    }

    /// An ended review session `name` of the present head with the result
    /// `text`, recorded and completed with the binary.
    fn review(&self, name: &str, text: &str) -> Value {
        let (proposal, head) = (self.proposal(), self.proposal_head());
        let tree = self.detached(name, &head);
        self.add_session(
            name,
            &json!({
                "owner": COORDINATOR, "worktree": {"path": tree, "branch": ""},
                "branch_review": {
                    "branch": proposal.branch, "base": proposal.base.commit, "head_oid": head,
                },
            }),
        );
        self.write_result(name, text);
        let recorded = self.json(&["review", "--record", name]);
        assert_eq!(recorded["session"], name, "{recorded}");
        assert_eq!(recorded["commit"], head, "{recorded}");
        let report = self.json(&["review", name]);
        assert_eq!(report["outcome"], "completed", "{report}");
        assert_eq!(report["stale"], false, "{report}");
        report
    }

    /// An ended validation session `name` of the present head with the
    /// checks `checks`. The real `bdm run-checks` runs them in the worktree
    /// of the session, but without a sandbox around it. The binary then
    /// records the results.
    fn check(&self, name: &str, checks: &[(&str, &[&str])]) -> Value {
        self.set_config("", checks);
        let (run, head) = (self.run_id(), self.proposal_head());
        let tree = self.detached(name, &head);
        let sandbox = "claude";
        self.add_session(
            name,
            &json!({
                "owner": COORDINATOR, "worktree": {"path": tree, "branch": ""}, "sandbox": true,
                "validation": {"run": run, "head_oid": head, "sandbox": sandbox},
            }),
        );
        let checks: Vec<CheckConfig> = checks
            .iter()
            .map(|(name, command)| {
                let check = json!({"name": name, "command": command});
                serde_json::from_value(check).expect("check")
            })
            .collect();
        let validation = ValidationRun {
            session: name.to_owned(),
            agent: "claude".to_owned(),
            sandbox: sandbox.to_owned(),
            commit: head.clone(),
            checks: checks.clone(),
            started_at: Utc::now(),
            ended_at: None,
        };
        let added = ProposalStore::new(&self.runs()).update(&run, Utc::now(), |record| {
            record.validations.push(validation);
            Ok(())
        });
        added.expect("validation");
        let request = CheckRequest {
            version: 1,
            run,
            commit: head,
            worktree: tree,
            checks,
        };
        let request = serde_json::to_vec(&request).expect("request");
        let dir = self.paths().session_result_dir(name);
        std::fs::write(dir.join("checks-request.json"), request).expect("request file");

        let mut run_checks = Command::new(BDM);
        self.environment(&mut run_checks);
        run_checks.arg("run-checks").env("BDM_SESSION", name);
        let args = ["run-checks"];
        stdout_of(&run_checks.output().expect("run the checks"), &args);
        let report = self.json(&["check", name]);
        assert_eq!(report["outcome"], "recorded", "{report}");
        report
    }

    /// Integrates the beads and gives the new head.
    fn integrate(&self) -> String {
        let report = self.json(&["integrate"]);
        assert_eq!(report["result"], "moved", "{report}");
        let head = text_of(&report["commit"]);
        assert_eq!(self.head(&text_of(&report["branch"])).as_ref(), Some(&head));
        head
    }

    /// A clean proposal with a review and a passed check.
    fn make_ready(&self) -> String {
        let head = self.integrate();
        self.review("bdm-review-a", "No finding.\n");
        self.check("bdm-checks-a", &[PASS]);
        assert_eq!(self.reasons(), [""; 0]);
        head
    }

    /// The ended worker of `bead` made a new commit, wrote a new result and
    /// closed the bead.
    fn worker_commit(&self, bead: &str, name: &str, text: &str) -> String {
        let session = worker_of(bead);
        let commit = self.commit(&self.tree(&session), name, text);
        self.write_result(&session, "Fixed.\n");
        self.set_bead(bead, "closed");
        commit
    }
}

fn read(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => panic!("{}: {error}", path.display()),
    }
}

fn text_of(value: &Value) -> String {
    let text = value.as_str();
    text.unwrap_or_else(|| panic!("not a text: {value}"))
        .to_owned()
}

fn worker_of(bead: &str) -> String {
    format!("bdm-{}", bead.replace('.', "_"))
}

fn tmux(socket: &str) -> Command {
    let mut command = Command::new("tmux");
    command
        .args(["-L", socket])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    command
}

/// tmux keeps its socket file after `kill-server`.
fn socket_path(socket: &str) -> Option<PathBuf> {
    let output = Command::new("id").arg("-u").output().ok()?;
    let uid = String::from_utf8(output.stdout).ok()?;
    let dir = std::env::var_os("TMUX_TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    Some(dir.join(format!("tmux-{}", uid.trim())).join(socket))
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

/// Checks that `output` is a refusal with `expected` in the error.
fn assert_refused(output: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr.starts_with("bdm: "), "{stderr}");
    assert!(stderr.contains(expected), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

const TWO_FILES: [(&str, &str); 2] = [("a.txt", "a\n"), ("b.txt", "b\n")];

#[test]
fn two_independent_beads_give_a_ready_proposal_without_a_remote_call() {
    let fx = Fixture::prepared(TWO_FILES, false);
    assert!(fx.reasons().contains(&"bead_not_integrated".to_owned()));
    assert!(fx.next_steps().contains("`bdm delegate integrate`"));

    let head = fx.integrate();
    let branch = fx.proposal().branch;
    assert_eq!(branch, format!("bdm-deliver/{}", fx.run_id()));
    for (name, text) in TWO_FILES {
        let shown = fx.git(&fx.project, &["show", &format!("{head}:{name}")]);
        assert_eq!(shown, text.trim());
    }
    assert_eq!(fx.json(&["integrate"])["result"], "unchanged");
    assert_eq!(fx.reasons(), ["review_missing", "check_missing"]);

    let review = fx.review("bdm-review-a", "No finding.\u{1b}[31m\n");
    assert_eq!(review["text"], "No finding.");
    assert_eq!(fx.reasons(), ["check_missing"]);
    let check = fx.check("bdm-checks-a", &[PASS]);
    assert_eq!(check["checks"][0]["result"], "passed", "{check}");
    assert_eq!(check["checks"][0]["commit"], head, "{check}");

    let status = fx.status();
    assert_eq!(
        status["deliver"]["verdict"],
        json!({"ready": true, "commit": head, "reasons": []})
    );
    let summary = fx.step(&["summary"]);
    assert!(
        summary.contains(&format!("Verdict: ready at the commit {head}\n")),
        "{summary}"
    );
    for text in ["t-e.1", "t-e.2", "bdm-review-a", "test"] {
        assert!(summary.contains(text), "no {text}: {summary}");
    }

    // The worktree checks of `bdm`, which are not a part of the run, read
    // the merged pull requests. The setting turns this off.
    let reads = fx.base.join("github/reads.log");
    assert_ne!(read(&reads), "");
    std::fs::remove_file(&reads).expect("reads");
    fx.set_config("[ui]\npull_requests = \"off\"", &[PASS]);
    assert_eq!(fx.reasons(), [""; 0]);
    fx.json(&["review", "bdm-review-a"]);
    assert_eq!(read(&reads), "");

    // The run is local only, so it does not publish.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "publish"]);
    assert_refused(&output, "publish");
    let report = fx.step(&["handoff"]);
    assert!(report.contains("(deliver): ended"), "{report}");
    assert_eq!(fx.head(&branch), Some(head));
    assert_eq!(fx.head("main"), Some(fx.main.clone()));
    fx.assert_no_remote_call();
}

#[test]
fn a_finding_needs_a_new_commit_and_a_new_review() {
    let fx = Fixture::prepared(TWO_FILES, false);
    let old = fx.integrate();
    fx.review("bdm-review-a", "The file a.txt has a wrong letter.\n");
    let text = fx.file("finding.md", "The file a.txt has a wrong letter.\n");
    let add = [
        "findings",
        "add",
        "--review",
        "bdm-review-a",
        "--bead",
        "t-e.1",
        "--severity",
        "high",
        "--file",
        &text,
    ];
    let added = fx.step(&add);
    assert!(
        added.contains("The finding 1 (high, t-e.1) is open."),
        "{added}"
    );
    fx.check("bdm-checks-a", &[PASS]);
    assert_eq!(fx.reasons(), ["finding_open"]);
    assert!(fx.next_steps().contains("fix t-e.1 --finding 1"));
    // The review that found the problem does not confirm its fix.
    let fixed = ["delegate", "findings", "fixed", "1"];
    let output = fx.bdm_from(COORDINATOR, &fixed);
    assert_refused(&output, "finding 1");

    let commit = fx.worker_commit("t-e.1", "a.txt", "A\n");
    let reasons = fx.reasons();
    assert!(reasons.contains(&"branch_moved".to_owned()), "{reasons:?}");
    let verify = ["verify", "t-e.1", "--checks", "passed", "--commit", &commit];
    fx.step(&verify);
    let new = fx.integrate();
    assert_ne!(new, old);
    assert_eq!(
        fx.git(&fx.project, &["merge-base", &old, &new]),
        old,
        "the proposal keeps its history"
    );
    assert_eq!(
        fx.reasons(),
        ["review_stale", "finding_open", "check_stale"]
    );
    assert_refused(&fx.bdm_from(COORDINATOR, &fixed), "finding 1");

    fx.review("bdm-review-b", "The letter is right now.\n");
    let text = fx.step(&fixed[1..]);
    assert!(
        text.contains("The finding 1 (high, t-e.1) is fixed."),
        "{text}"
    );
    fx.check("bdm-checks-b", &[PASS]);
    assert_eq!(fx.reasons(), [""; 0]);
    let finding = &fx.status()["deliver"]["proposal"]["findings"][0];
    assert_eq!(finding["fix_review"], "bdm-review-b", "{finding}");
    assert_eq!(finding["fix_commit"], new, "{finding}");
}

#[test]
fn a_failed_check_names_the_other_person_who_has_the_bead() {
    let fx = Fixture::prepared(TWO_FILES, false);
    fx.set_bead("t-e.1", "closed");
    let assignee = fx.bead_file("t-e.1", "assignee");
    let verify = ["delegate", "verify", "t-e.1", "--checks", "failed"];

    std::fs::write(&assignee, "alice").expect("assignee");
    let before = fx.status();
    let output = fx.bdm_from(COORDINATOR, &verify);
    assert_refused(&output, "cannot verify the bead t-e.1: alice has the bead");
    assert_eq!(fx.bead_status("t-e.1"), "closed");
    assert_eq!(fx.status(), before);

    std::fs::write(&assignee, ACTOR).expect("assignee");
    fx.step(&verify[1..]);
    assert_eq!(fx.bead_status("t-e.1"), "in_progress");
}

#[test]
fn a_changed_head_makes_the_review_and_the_checks_stale() {
    let fx = Fixture::prepared(TWO_FILES, true);
    let old = fx.make_ready();

    // Without a verify, the new commit of the worker holds everything.
    let commit = fx.worker_commit("t-e.2", "b.txt", "B\n");
    assert_eq!(fx.reasons(), ["branch_moved"]);
    let output = fx.bdm_from(COORDINATOR, &["delegate", "integrate", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).expect("one JSON value");
    assert_eq!(report["result"], "held", "{report}");
    assert_eq!(report["holds"][0]["kind"], "branch_moved", "{report}");
    assert_eq!(report["commit"], old, "{report}");

    let verify = ["verify", "t-e.2", "--checks", "passed", "--commit", &commit];
    fx.step(&verify);
    let new = fx.integrate();
    assert_eq!(fx.reasons(), ["review_stale", "check_stale"]);
    let output = fx.bdm_from(COORDINATOR, &["delegate", "publish"]);
    assert_refused(&output, "the review bdm-review-a is stale");
    fx.assert_no_remote_call();
    // The old evidence stays, and it names the old commit.
    let review = fx.json(&["review", "bdm-review-a"]);
    assert_eq!(review["stale"], true, "{review}");
    assert_eq!(review["review"]["commit"], old, "{review}");

    fx.review("bdm-review-b", "No finding.\n");
    assert_eq!(fx.reasons(), ["check_stale"]);
    fx.check("bdm-checks-b", &[PASS]);
    assert_eq!(fx.status()["deliver"]["verdict"]["commit"], new);
}

#[test]
fn a_conflict_holds_the_proposal_until_the_operator_decides() {
    let files = [
        ("README.md", "one\nfirst\nthree\n"),
        ("README.md", "one\nsecond\nthree\n"),
    ];
    let fx = Fixture::prepared(files, false);
    let run = fx.run_id();
    let output = fx.bdm_from(COORDINATOR, &["delegate", "integrate", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).expect("one JSON value");
    assert_eq!(report["result"], "held", "{report}");
    assert_eq!(report["commit"], Value::Null, "{report}");
    let hold = &report["holds"][0];
    assert_eq!(hold["kind"], "conflict", "{report}");
    assert_eq!(hold["files"], json!(["README.md"]), "{report}");
    assert_eq!(fx.head(&format!("bdm-deliver/{run}")), None);
    assert!(fx.reasons().contains(&"hold".to_owned()));
    let steps = fx.next_steps();
    assert!(
        steps.contains(&format!("`bdm decisions ask --run {run}`")),
        "{steps}"
    );

    // Without an answer, no worker gets the conflict.
    let bead = text_of(&hold["beads"][0]);
    let decision = fx.ask(COORDINATOR, &run, "Which text stays?");
    let fix = [
        "delegate",
        "fix",
        &bead,
        "--hold",
        "conflict",
        "--decision",
        &decision,
    ];
    let output = fx.bdm_from(COORDINATOR, &fix);
    assert_refused(&output, "the operator did not answer it yet");
    // Only the operator answers.
    let answer = ["decisions", "answer", &decision, "--option", "two"];
    let output = fx.bdm_from(COORDINATOR, &answer);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    fx.bdm_ok(&answer);

    // The worker is gone, so the bead goes to the operator with the reason.
    let output = fx.bdm_from(COORDINATOR, &fix);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("does not run any more"), "{text}");
    assert!(fx.reasons().contains(&"bead_escalated".to_owned()));
    assert_eq!(fx.bead_status(&bead), "closed");

    // The branch then gets the merge that the operator chose.
    let other = if bead == "t-e.1" {
        "bead/t-e.2"
    } else {
        "bead/t-e.1"
    };
    let tree = fx.tree(&worker_of(&bead));
    let merge = ["merge", "-q", "--no-commit", "-X", "ours", other];
    fx.git(&tree, &merge);
    let commit = fx.commit(&tree, "README.md", "one\nsecond\nthree\n");
    let verify = ["verify", &bead, "--checks", "passed", "--commit", &commit];
    fx.step(&verify);
    let head = fx.integrate();
    let shown = fx.git(&fx.project, &["show", &format!("{head}:README.md")]);
    assert_eq!(shown, "one\nsecond\nthree");
    assert_eq!(fx.reasons(), ["review_missing", "check_missing"]);
    assert_eq!(fx.head("main"), Some(fx.main.clone()));
    fx.assert_no_remote_call();
}

#[test]
fn a_check_that_cannot_run_is_not_a_passed_check_and_not_a_failed_one() {
    let fx = Fixture::prepared(TWO_FILES, false);
    fx.integrate();
    fx.review("bdm-review-a", "No finding.\n");
    let refused = "echo 'open: Operation not permitted' >&2; exit 1";
    let checks: [(&str, &[&str]); 3] = [
        PASS,
        ("lint", &["bdm-test-no-such-program"]),
        ("net", &["sh", "-c", refused]),
    ];
    let report = fx.check("bdm-checks-a", &checks);
    let results: Vec<&Value> = (0..3).map(|n| &report["checks"][n]["result"]).collect();
    assert_eq!(
        results,
        ["passed", "could_not_run", "could_not_run"],
        "{report}"
    );
    let reason = text_of(&report["checks"][1]["reason"]);
    assert!(reason.contains("the program did not start"), "{reason}");
    let reason = text_of(&report["checks"][2]["reason"]);
    assert!(reason.contains("a restriction of the sandbox"), "{reason}");
    assert_eq!(fx.reasons(), ["check_could_not_run", "check_could_not_run"]);
    let steps = fx.next_steps();
    assert!(steps.contains("The check lint could not run."), "{steps}");
    let summary = fx.step(&["summary"]);
    assert!(
        summary.contains("Verdict: not ready, 2 reasons"),
        "{summary}"
    );
}

#[test]
fn a_combined_check_fails_although_it_passes_for_each_bead() {
    let fx = Fixture::prepared(TWO_FILES, true);
    fx.integrate();
    fx.review("bdm-review-a", "No finding.\n");
    let both = "test ! -e a.txt || test ! -e b.txt || { echo 'a and b clash'; exit 3; }";
    for bead in ["t-e.1", "t-e.2"] {
        let alone = Command::new("sh")
            .args(["-c", both])
            .current_dir(fx.tree(&worker_of(bead)))
            .status();
        assert!(alone.expect("run the check").success(), "{bead}");
    }
    let report = fx.check("bdm-checks-a", &[("both", &["sh", "-c", both])]);
    let check = &report["checks"][0];
    assert_eq!(check["result"], "failed", "{report}");
    assert_eq!(check["reason"], "exit code 3", "{report}");
    assert_eq!(check["output"], "a and b clash", "{report}");
    assert_eq!(fx.reasons(), ["check_failed"]);
    let steps = fx.next_steps();
    assert!(
        steps.contains("`bdm delegate fix <bead> --check both`"),
        "{steps}"
    );
    let output = fx.bdm_from(COORDINATOR, &["delegate", "publish"]);
    assert_refused(&output, "the required check both failed: exit code 3");
    fx.assert_no_remote_call();
}

#[test]
fn a_failed_publication_goes_on_and_makes_one_pull_request() {
    let fx = Fixture::prepared(TWO_FILES, true);
    let head = fx.make_ready();
    fx.assert_no_remote_call();
    let publish = ["delegate", "publish", "--json"];
    let error = |fx: &Fixture| {
        let status = fx.status();
        text_of(&status["deliver"]["proposal"]["publication"]["error"])
    };

    // The network is down: nothing is on the remote.
    std::fs::write(fx.base.join("down"), "").expect("down");
    assert_refused(&fx.bdm_from(COORDINATOR, &publish), "the network is down");
    assert!(error(&fx).contains("the network is down"));
    assert_eq!(fx.remote_branches(), [format!("main {}", fx.main)]);
    assert_eq!(fx.pull_requests(), 0);
    std::fs::remove_file(fx.base.join("down")).expect("up");

    // The push works, but GitHub makes no pull request.
    let fail = fx.base.join("github/fail");
    std::fs::write(&fail, "pr create").expect("fail");
    assert_refused(&fx.bdm_from(COORDINATOR, &publish), "HTTP 502");
    let branches = [
        format!("bdm-deliver/{} {head}", fx.run_id()),
        format!("main {}", fx.main),
    ];
    assert_eq!(fx.remote_branches(), branches);
    assert_eq!(fx.pull_requests(), 0);
    std::fs::remove_file(&fail).expect("no failure");

    let report = fx.json(&["publish"]);
    assert_eq!(report["result"], "done", "{report}");
    assert_eq!(report["commit"], head, "{report}");
    assert_eq!(report["created"], true, "{report}");
    assert_eq!(report["pushed"], false, "{report}");
    let url = "https://github.test/acme/app/pull/1";
    assert_eq!(
        report["pull_request"],
        json!({"number": 1, "url": url}),
        "{report}"
    );
    // One more publish changes nothing.
    let report = fx.json(&["publish"]);
    assert_eq!(report["created"], false, "{report}");
    assert_eq!(fx.pull_requests(), 1);
    assert_eq!(fx.remote_branches(), branches);
    for bead in ["t-e.1", "t-e.2"] {
        assert_eq!(fx.comments(bead), format!("PR: {url}\n"));
    }
    let publication = &fx.status()["deliver"]["proposal"]["publication"];
    assert_eq!(publication["error"], Value::Null, "{publication}");
    assert_eq!(publication["pushed"], head, "{publication}");

    // A later commit uses the same pull request.
    let commit = fx.worker_commit("t-e.1", "a.txt", "A\n");
    let verify = ["verify", "t-e.1", "--checks", "passed", "--commit", &commit];
    fx.step(&verify);
    let new = fx.integrate();
    fx.review("bdm-review-b", "No finding.\n");
    fx.check("bdm-checks-b", &[PASS]);
    let report = fx.json(&["publish"]);
    assert_eq!(report["pushed"], true, "{report}");
    assert_eq!(report["created"], false, "{report}");
    assert_eq!(fx.pull_requests(), 1);
    assert_eq!(fx.remote_branches()[0], branches[0].replace(&head, &new));
    assert_eq!(fx.remote_branches()[1], branches[1]);
    assert_eq!(fx.comments("t-e.1"), format!("PR: {url}\n"));
    // bdm never merges, never forces and never pushes the target.
    // `mergeCommit` is a field that it reads.
    let calls = read(&fx.base.join("github/calls.log")).replace("mergeCommit", "");
    assert!(!calls.contains("merge"), "{calls}");
}

#[test]
fn a_rejected_proposal_keeps_all_branches_worktrees_and_sessions() {
    let fx = Fixture::prepared(TWO_FILES, true);
    let head = fx.make_ready();
    let run = fx.run_id();
    let refs = |fx: &Fixture| fx.git(&fx.project, &["for-each-ref"]);
    let trees = |fx: &Fixture| fx.git(&fx.project, &["worktree", "list", "--porcelain"]);
    // The age changes with the clock.
    let sessions = |fx: &Fixture| {
        let text = fx.bdm_ok(&["ls", "--json"]);
        let mut rows: Vec<Value> = serde_json::from_str(&text).expect("a JSON list");
        for row in &mut rows {
            let row = row.as_object_mut().expect("a JSON object");
            assert!(row.remove("age_secs").is_some());
        }
        rows
    };
    let before = (refs(&fx), trees(&fx), sessions(&fx));

    let reason = fx.file("reason.md", "The goal changed.\n");
    let reject = ["delegate", "reject", "--reason-file", &reason, "--yes"];
    let output = fx.bdm_from(COORDINATOR, &reject);
    assert_refused(&output, "only the operator can reject a proposal");
    let text = fx.bdm_ok(&reject);
    assert!(
        text.contains("All branches, worktrees and sessions stay"),
        "{text}"
    );
    assert_eq!((refs(&fx), trees(&fx), sessions(&fx)), before);
    assert_eq!(fx.head(&format!("bdm-deliver/{run}")), Some(head));
    for name in ["bdm-t-e_1", "bdm-t-e_2", "bdm-review-a", "bdm-checks-a"] {
        assert!(fx.tree(name).join("README.md").is_file(), "{name}");
    }
    let status = fx.status();
    assert_eq!(status["state"], "handed_off");
    let note = text_of(&status["note"]);
    assert!(note.contains("The goal changed."), "{note}");
    // The authorization ends with the run.
    let output = fx.bdm_from(COORDINATOR, &["delegate", "publish"]);
    assert_refused(&output, "no delegated run that is not ended");
    fx.assert_no_remote_call();
}

#[test]
fn an_escalated_bead_makes_no_remote_call_at_the_publish() {
    let fx = Fixture::prepared(TWO_FILES, true);
    fx.make_ready();
    let why = fx.file("why.md", "The bead has two meanings.\n");
    fx.step(&["escalate", "t-e.1", "--file", &why]);
    assert_eq!(fx.reasons(), ["bead_escalated"]);
    let output = fx.bdm_from(COORDINATOR, &["delegate", "publish"]);
    assert_refused(&output, "the bead t-e.1 needs the operator");
    fx.assert_no_remote_call();
}

/// bdd-qqlz has the recovery of a deliver run. The operator control works.
#[test]
fn no_command_recovers_a_deliver_run_and_the_operator_control_works() {
    let fx = Fixture::prepared(TWO_FILES, false);
    fx.make_ready();
    let id = fx.run_id();
    let run = || fx.runs().load(&id).expect("run record");
    let before = (run(), fx.proposal(), fx.status());
    for args in [
        &["recover"] as &[&str],
        &["recover", "--json"],
        &["recover", &id],
        &["replace-coordinator", "--yes"],
        &["restart", "t-e.1", "--yes"],
        &["adopt", "t-e.1", "--yes"],
        &["settle", "t-e.1", "--yes"],
    ] {
        let output = fx.bdm(&[&["delegate"], args].concat());
        assert_refused(&output, "bdm cannot recover a deliver run for now");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    assert_eq!((run(), fx.proposal(), fx.status()), before);

    let paused = fx.bdm_ok(&["delegate", "pause"]);
    assert!(paused.contains("sends no fix"), "{paused}");
    assert_eq!(fx.status()["state"], "paused");
    fx.bdm_ok(&["delegate", "resume"]);
    assert_eq!(fx.status()["state"], "active");
    fx.bdm_ok(&["delegate", "takeover", "t-e.1"]);
    assert_eq!(fx.reasons(), ["bead_manual"]);
    let ended = fx.bdm_from(COORDINATOR, &["delegate", "handoff"]);
    assert!(stdout_of(&ended, &["delegate", "handoff"]).contains(&id));
    let ended = run();
    assert_eq!(ended.state, RunState::HandedOff);
    assert_eq!(ended.beads["t-e.1"].state, BeadState::Manual);
    assert_eq!((ended.last_visit, ended.replaced), (None, Vec::new()));
}

#[test]
fn only_the_operator_gives_a_bead_back_after_a_takeover() {
    let fx = Fixture::prepared(TWO_FILES, true);
    fx.make_ready();
    let taken = fx.bdm_ok(&["delegate", "takeover", "t-e.1"]);
    assert!(taken.contains("t-e.1"), "{taken}");
    assert_eq!(fx.reasons(), ["bead_manual"]);
    assert_refused(
        &fx.bdm_from(COORDINATOR, &["delegate", "publish"]),
        "the operator took the bead t-e.1 over",
    );
    fx.assert_no_remote_call();

    // The operator does the work in the worktree of the session.
    let commit = fx.commit(&fx.tree("bdm-t-e_1"), "a.txt", "by hand\n");
    let verify = [
        "delegate", "verify", "t-e.1", "--checks", "passed", "--commit", &commit,
    ];
    let refusal = "only the operator can verify a bead that the operator took over";
    assert_refused(&fx.bdm_from(COORDINATOR, &verify), refusal);
    assert!(fx.reasons().contains(&"bead_manual".to_owned()));
    let text = fx.bdm_ok(&verify);
    assert!(
        text.contains(&format!(
            "The bead t-e.1 is verified at the commit {commit}."
        )),
        "{text}"
    );
    let head = fx.integrate();
    let shown = fx.git(&fx.project, &["show", &format!("{head}:a.txt")]);
    assert_eq!(shown, "by hand");
    assert_eq!(fx.reasons(), ["review_stale", "check_stale"]);
}

#[test]
fn the_start_shows_the_publishing_and_starts_nothing_without_a_confirmation() {
    let fx = Fixture::prepared(TWO_FILES, false);
    let deliver = [
        "delegate",
        "deliver",
        "--publish-remote",
        "origin",
        "--publish-target",
        "main",
    ];
    let first = fx.run_id();
    let output = fx.bdm(&deliver);
    assert_refused(&output, &format!("the delegated run {first} is not ended"));
    fx.bdm_ok(&["delegate", "handoff"]);

    let runs = fx.runs().list().expect("runs").len();
    let output = fx.bdm(&deliver);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Give --yes"), "{stderr}");
    let summary = String::from_utf8_lossy(&output.stdout);
    for text in ["(deliver)", "t-e.1", "t-e.2", "origin", URL, "main"] {
        assert!(summary.contains(text), "no {text}: {summary}");
    }
    let output = fx.bdm(&["delegate", "deliver"]);
    let summary = String::from_utf8_lossy(&output.stdout);
    assert!(!summary.contains(URL), "{summary}");
    let output = fx.bdm(&["delegate", "deliver", "--bead", "t-e", "--yes"]);
    assert_refused(&output, "t-e");
    // An agent cannot give the authorization.
    let yes = [&deliver[..], &["--yes"]].concat();
    let output = fx.bdm_from("bdm-t-e_1", &yes);
    assert_refused(&output, "bdm-t-e_1");
    assert_eq!(fx.runs().list().expect("runs").len(), runs);

    let off = "[delegate]\nenabled = false\n";
    std::fs::write(fx.project.join(".bdm.toml"), off).expect("project settings");
    let output = fx.bdm(&["delegate", "deliver", "--yes"]);
    assert_refused(&output, "delegated runs are off for this project");
    assert_eq!(fx.runs().list().expect("runs").len(), runs);
    fx.assert_no_remote_call();
}

/// The full flows with live sessions of the fake agent on a private tmux
/// server.
mod live {
    use super::*;

    impl Fixture {
        /// A project with a private tmux server.
        fn with_server() -> Self {
            let fx = Self::new();
            // A server without the configuration of the user. The sessions
            // of `bdm` get the environment of the server.
            let mut command = tmux(&fx.socket);
            fx.environment(&mut command);
            let status = command
                .args(["-f", "/dev/null", "new-session", "-d", "-s", "keep"])
                .args(["sleep", "600"])
                .status()
                .expect("start tmux");
            assert!(status.success());
            fx
        }

        /// The arguments of the agent of `session`. The agent is then idle.
        fn argv(&self, session: &str) -> Vec<String> {
            let path = self.base.join("data/argv").join(session);
            wait_for("the arguments of the agent", || path.exists());
            let text = read(&path);
            text.split_terminator('\0').map(str::to_owned).collect()
        }

        /// The lines that the agent of `session` got after its start.
        fn input(&self, session: &str) -> String {
            read(&self.base.join(format!("data/argv/{session}.input")))
        }

        /// The agent of `session` runs `script` in its working directory.
        fn work(&self, session: &str, script: &str) {
            self.argv(session);
            let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
            let path = self.base.join(format!("scripts/{n}.sh"));
            std::fs::write(&path, format!("set -e\n{script}\n")).expect("script");
            let line = format!("run {}", path.display());
            for keys in [&["-l", line.as_str()][..], &["Enter"]] {
                let status = tmux(&self.socket)
                    .args(["send-keys", "-t", session])
                    .args(keys)
                    .status();
                assert!(status.expect("send-keys").success(), "{keys:?}");
            }
            let done = path.with_extension("sh.done");
            wait_for("the work of the agent", || done.exists());
            let log = read(&path.with_extension("sh.log"));
            assert_eq!(read(&done), "0\n", "{session}: {script}\n{log}");
        }

        /// The end of the work of a worker: the commit is there, and it
        /// closes the bead and writes its result.
        fn finish(&self, bead: &str, script: &str) {
            let close = format!(
                "{script}\n'{}' close -- {bead}\necho 'Done.' > {RESULT}",
                self.base.join("bd.sh").display()
            );
            self.work(&worker_of(bead), &close);
        }

        /// Runs an implement run to its end. Each worker commits one file of
        /// `files`. The workers stay live.
        fn implement(&self, files: [(&str, &str); 2]) {
            let args = [
                "delegate",
                "implement",
                "--epic",
                "t-e",
                "--max-workers",
                "2",
                "--yes",
                "--json",
                "--size",
                SIZE,
            ];
            let run: Value = serde_json::from_str(&self.bdm_ok(&args)).expect("one JSON value");
            assert_eq!(run["coordinator_session"], SOURCE_COORDINATOR, "{run}");
            self.argv(SOURCE_COORDINATOR);
            let report = self.json_of(SOURCE_COORDINATOR, &["dispatch", "--size", SIZE]);
            assert_eq!(
                report["started"].as_array().map(Vec::len),
                Some(2),
                "{report}"
            );
            for (bead, (name, text)) in ["t-e.1", "t-e.2"].into_iter().zip(files) {
                self.finish(bead, &commit_script(name, text));
                self.verify(SOURCE_COORDINATOR, bead);
            }
            self.step_of(SOURCE_COORDINATOR, &["handoff"]);
        }

        /// The coordinator `caller` checked the present commit of `bead`.
        fn verify(&self, caller: &str, bead: &str) -> String {
            let head = self.head(&format!("bead/{bead}")).expect("branch");
            let args = ["verify", bead, "--checks", "passed", "--commit", &head];
            self.step_of(caller, &args);
            head
        }

        /// The operator starts the deliver run. Gives the run id and the
        /// coordinator session.
        fn deliver(&self, more: &[&str]) -> (String, String) {
            let args = ["delegate", "deliver", "--yes", "--json", "--size", SIZE];
            let text = self.bdm_ok(&[&args, more].concat());
            let run: Value = serde_json::from_str(&text).expect("one JSON value");
            assert_eq!(run["mode"], "deliver", "{run}");
            let session = text_of(&run["coordinator_session"]);
            assert_ne!(session, SOURCE_COORDINATOR);
            let argv = self.argv(&session);
            let id = text_of(&run["id"]);
            assert!(argv.last().expect("prompt").contains(&id), "{argv:?}");
            (id, session)
        }

        /// A new review session of the present head, with the result `text`.
        fn live_review(&self, caller: &str, text: &str) -> String {
            let review = self.json_of(caller, &["review", "--size", SIZE]);
            assert_eq!(review["state"], "running", "{review}");
            let name = text_of(&review["session"]);
            self.argv(&name);
            // Before its result, the reviewer completes nothing.
            let report = self.json_of(caller, &["review", &name]);
            assert_eq!(report["outcome"], "no_result", "{report}");
            // The reviewer sees the combined files in its own worktree.
            let script = format!(
                "test \"$(git rev-parse HEAD)\" = {}\n",
                self.proposal_head()
            );
            self.work(&name, &format!("{script}echo '{text}' > {RESULT}"));
            let report = self.json_of(caller, &["review", &name]);
            assert_eq!(report["outcome"], "completed", "{report}");
            assert_eq!(report["text"], text, "{report}");
            name
        }

        /// A new validation session of the present head. The fake agent has
        /// no real sandbox, so it removes the plan file that a sandbox makes
        /// read-only.
        fn live_check(&self, caller: &str) -> (String, Value) {
            let validation = self.json_of(caller, &["check", "--size", SIZE]);
            let name = text_of(&validation["session"]);
            assert_eq!(validation["commit"], self.proposal_head(), "{validation}");
            self.argv(&name);
            let report = self.json_of(caller, &["check", &name]);
            assert_eq!(report["outcome"], "no_result", "{report}");
            let plan = self.paths().session_plan_file(&name);
            let script = format!("rm '{}'\n'{BDM}' run-checks", plan.display());
            self.work(&name, &script);
            let report = self.json_of(caller, &["check", &name]);
            assert_eq!(report["outcome"], "recorded", "{report}");
            (name, report)
        }
    }

    /// The result file, as the shell of an agent writes it.
    const RESULT: &str = "\"$BDM_DATA_DIR/sessions/$BDM_SESSION/result/result.md\"";

    fn wait_for(what: &str, test: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !test() {
            assert!(Instant::now() < deadline, "no end of the wait for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn commit_script(name: &str, text: &str) -> String {
        format!("printf '%s' '{text}' > {name}\ngit add {name}\ngit commit -q -m 'Change {name}'")
    }

    #[test]
    fn a_deliver_run_reviews_fixes_checks_and_publishes_with_live_sessions() {
        let fx = Fixture::with_server();
        fx.implement(TWO_FILES);
        let publish = ["--publish-remote", "origin", "--publish-target", "main"];
        let (run, coordinator) = fx.deliver(&publish);
        let caller = coordinator.as_str();
        let report = fx.json_of(caller, &["integrate"]);
        assert_eq!(report["result"], "moved", "{report}");

        let first = fx.live_review(caller, "The file a.txt has a wrong letter.");
        let text = fx.file("finding.md", "The file a.txt has a wrong letter.\n");
        fx.step_of(
            caller,
            &[
                "findings",
                "add",
                "--review",
                &first,
                "--bead",
                "t-e.1",
                "--severity",
                "high",
                "--file",
                &text,
            ],
        );

        // Only the fix goes to the worker of the ended source run.
        for (target, expected) in [
            ("bdm-t-e_1", "`bdm delegate fix t-e.1`"),
            (first.as_str(), "gives evidence for the delegated run"),
        ] {
            let output = fx.bdm_from(caller, &["send", target, "--file", &text]);
            assert_refused(&output, expected);
        }
        let sent = fx.step_of(caller, &["fix", "t-e.1", "--finding", "1"]);
        assert!(sent.contains("bdm-t-e_1. This is attempt 1 of"), "{sent}");
        assert_eq!(fx.bead_status("t-e.1"), "in_progress");
        wait_for("the prompt of the fix", || {
            fx.input("bdm-t-e_1")
                .contains("does not read the old result.")
        });
        let input = fx.input("bdm-t-e_1");
        assert!(
            input.contains("| The file a.txt has a wrong letter.\n"),
            "{input}"
        );
        assert!(fx.reasons().contains(&"fix_not_verified".to_owned()));

        // The old result does not count, also with a new commit.
        fx.work("bdm-t-e_1", &commit_script("a.txt", "A"));
        fx.set_bead("t-e.1", "closed");
        let head = fx.head("bead/t-e.1").expect("branch");
        let verify = [
            "delegate", "verify", "t-e.1", "--checks", "passed", "--commit", &head,
        ];
        let output = fx.bdm_from(caller, &verify);
        assert_refused(&output, "no new result file after its last prompt");
        fx.work("bdm-t-e_1", &format!("echo 'Fixed.' > {RESULT}"));
        fx.verify(caller, "t-e.1");
        let report = fx.json_of(caller, &["integrate"]);
        assert_eq!(report["result"], "moved", "{report}");

        let second = fx.live_review(caller, "The letter is right now.");
        assert_ne!(second, first);
        fx.step_of(caller, &["findings", "fixed", "1"]);
        let (_, report) = fx.live_check(caller);
        assert_eq!(report["checks"][0]["result"], "passed", "{report}");
        assert_eq!(fx.reasons(), [""; 0]);
        fx.assert_no_remote_call();

        let report = fx.json_of(caller, &["publish"]);
        assert_eq!(report["result"], "done", "{report}");
        let head = text_of(&report["commit"]);
        assert_eq!(
            fx.remote_branches(),
            [
                format!("bdm-deliver/{run} {head}"),
                format!("main {}", fx.main)
            ]
        );
        assert_eq!(fx.pull_requests(), 1);
        fx.step_of(caller, &["handoff"]);
        // The end stops no session.
        let rows = fx.bdm_ok(&["ls", "--json"]);
        let rows: Value = serde_json::from_str(&rows).expect("one JSON value");
        for name in ["bdm-t-e_1", "bdm-t-e_2", caller, &first, &second] {
            let rows = rows.as_array().expect("rows");
            let row = rows.iter().find(|row| row["session"] == name);
            assert_ne!(row.expect("session")["status"], "exited", "{name}");
        }
    }

    #[test]
    fn a_worker_solves_a_conflict_with_the_decision_of_the_operator() {
        let fx = Fixture::with_server();
        fx.implement([
            ("README.md", "one\nfirst\nthree\n"),
            ("README.md", "one\nsecond\nthree\n"),
        ]);
        let (run, coordinator) = fx.deliver(&[]);
        let caller = coordinator.as_str();
        let output = fx.bdm_from(caller, &["delegate", "integrate", "--json"]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).expect("one JSON value");
        let hold = &report["holds"][0];
        assert_eq!(hold["kind"], "conflict", "{report}");
        let bead = text_of(&hold["beads"][0]);
        let other = ["t-e.1", "t-e.2"].into_iter().find(|id| *id != bead);
        let other = other.expect("the other bead");

        let decision = fx.ask(caller, &run, "Which text stays?");
        fx.bdm_ok(&["decisions", "answer", &decision, "--option", "two"]);
        let fix = ["fix", &bead, "--hold", "conflict", "--decision", &decision];
        fx.step_of(caller, &fix);
        let session = worker_of(&bead);
        wait_for("the prompt of the fix", || {
            fx.input(&session).contains("does not read the old result.")
        });
        let input = fx.input(&session);
        assert!(input.contains("| Question: Which text stays?"), "{input}");
        assert!(input.contains("Keep the second text"), "{input}");
        let theirs = fx.head(&format!("bead/{other}")).expect("branch");
        assert!(input.contains(&theirs), "{input}");

        let merge = format!("git merge -q --no-commit -X ours {theirs}\n");
        let commit = commit_script("README.md", "one\nsecond\nthree\n");
        fx.finish(&bead, &format!("{merge}{commit}"));
        fx.verify(caller, &bead);
        let report = fx.json_of(caller, &["integrate"]);
        assert_eq!(report["result"], "moved", "{report}");
        let file = format!("{}:README.md", fx.proposal_head());
        let shown = fx.git(&fx.project, &["show", &file]);
        assert_eq!(shown, "one\nsecond\nthree");
        fx.assert_no_remote_call();
    }

    #[test]
    fn a_failed_combined_check_goes_to_the_worker_and_runs_again() {
        let fx = Fixture::with_server();
        let both = "test ! -e a.txt || test ! -e b.txt || { echo clash; exit 3; }";
        fx.set_config("", &[("both", &["sh", "-c", both])]);
        fx.implement(TWO_FILES);
        let (_, coordinator) = fx.deliver(&[]);
        let caller = coordinator.as_str();
        fx.json_of(caller, &["integrate"]);
        let (name, report) = fx.live_check(caller);
        assert_eq!(report["checks"][0]["result"], "failed", "{report}");
        assert_eq!(report["checks"][0]["reason"], "exit code 3", "{report}");
        let text = fx.file("more.md", "Run them again.\n");
        let output = fx.bdm_from(caller, &["send", &name, "--file", &text]);
        assert_refused(&output, "gives evidence for the delegated run");

        fx.step_of(caller, &["fix", "t-e.2", "--check", "both"]);
        wait_for("the prompt of the fix", || {
            fx.input("bdm-t-e_2")
                .contains("does not read the old result.")
        });
        let input = fx.input("bdm-t-e_2");
        assert!(input.contains("| exit code 3\n| clash\n"), "{input}");
        fx.finish(
            "t-e.2",
            "git mv b.txt c.txt\ngit commit -q -m 'Rename b.txt'",
        );
        fx.verify(caller, "t-e.2");
        fx.json_of(caller, &["integrate"]);
        let (second, report) = fx.live_check(caller);
        assert_ne!(second, name);
        assert_eq!(report["checks"][0]["result"], "passed", "{report}");
        assert_eq!(fx.reasons(), ["review_missing"]);
        fx.assert_no_remote_call();
    }
}
