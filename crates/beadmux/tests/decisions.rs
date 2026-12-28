//! Tests of `bdm decisions` with the binary (ARCHITECTURE 8.22). Each
//! command is a new process, so a later command is a restart of `bdm`.
//!
//! The tests with the real `bd` run only when `BDM_CONTRACT_TESTS=1`. Each
//! one makes a temporary workspace. The test with a waiting session uses a
//! fake `bd`, a fake agent and a private tmux server.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
const WAIT: Duration = Duration::from_secs(5);
/// The session that asks.
const ASKER: &str = "bdm-reader-1";

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);

/// A socket name that no other test uses. A test without a tmux server
/// uses it also: `bdm` then finds no server and knows no session.
fn socket_name() -> String {
    let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
    format!("bdm-test-{}-dec-{n}", std::process::id())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("not one JSON value: {err}: {output:?}"))
}

fn assert_code(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
}

/// The error of a `--json` command: the exit code, and the name of the
/// error on stdout.
fn assert_error(output: &Output, code: i32, name: &str) {
    assert_code(output, code);
    assert_eq!(json(output)["error"], name, "{output:?}");
}

fn enabled() -> bool {
    let on = std::env::var("BDM_CONTRACT_TESTS").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set BDM_CONTRACT_TESTS=1 to run the tests with the real bd");
    }
    on
}

/// A temporary workspace of the real `bd`, outside each repository.
struct Workspace {
    dir: tempfile::TempDir,
    socket: String,
}

impl Workspace {
    fn new() -> Self {
        let ws = Self {
            dir: tempfile::tempdir().expect("temporary directory"),
            socket: socket_name(),
        };
        std::fs::create_dir_all(ws.root()).expect("workspace");
        ws.bd(&["init", "--quiet", "--stealth", "--skip-agents"]);
        ws
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("ws")
    }

    /// Runs the real `bd` in the workspace. `BEADS_DIR` names the
    /// workspace, so no command can change a different workspace.
    fn bd(&self, args: &[&str]) -> String {
        let output = Command::new("bd")
            .args(args)
            .env("BEADS_DIR", self.root().join(".beads"))
            .current_dir(self.root())
            .output()
            .expect("run bd");
        assert!(output.status.success(), "bd {args:?}: {output:?}");
        text(&output.stdout)
    }

    fn task(&self, title: &str) -> String {
        let out = self.bd(&["create", "--title", title, "--type", "task", "--json"]);
        let value: Value = serde_json::from_str(&out).expect("bd create json");
        value["id"].as_str().expect("an id").to_owned()
    }

    fn status(&self, id: &str) -> String {
        let value: Value = serde_json::from_str(&self.bd(&["show", id, "--json"])).expect("json");
        value[0]["status"].as_str().expect("a status").to_owned()
    }

    /// The texts of the comments of a bead.
    fn comments(&self, id: &str) -> Vec<String> {
        let out = self.bd(&["comments", id, "--json"]);
        let value: Value = serde_json::from_str(&out).expect("bd comments json");
        let comments = value.as_array().expect("a list");
        let texts = comments
            .iter()
            .filter_map(|comment| comment["text"].as_str());
        texts.map(str::to_owned).collect()
    }

    fn is_ready(&self, id: &str) -> bool {
        let out = self.bd(&["ready", "--limit", "0", "--json"]);
        let value: Value = serde_json::from_str(&out).expect("bd ready json");
        let beads = value.as_array().expect("a list");
        beads.iter().any(|bead| bead["id"] == id)
    }

    /// Runs `bdm decisions <args>` as the operator, or as the agent
    /// session `session`.
    fn decisions(&self, session: Option<&str>, args: &[&str]) -> Output {
        let mut command = Command::new(BDM);
        command
            .args(["--socket", &self.socket, "-C"])
            .arg(self.root())
            .arg("decisions")
            .args(args)
            .current_dir(self.root())
            .env("BEADS_DIR", self.root().join(".beads"))
            .env("BDM_CONFIG_DIR", self.dir.path().join("config"))
            .env("BDM_DATA_DIR", self.dir.path().join("data"))
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .stdin(Stdio::null());
        if let Some(session) = session {
            command.env("BDM_SESSION", session);
        }
        command.output().expect("run bdm")
    }

    fn operator(&self, args: &[&str]) -> Output {
        self.decisions(None, args)
    }

    fn agent(&self, args: &[&str]) -> Output {
        self.decisions(Some(ASKER), args)
    }

    /// Asks a question about `target` as the session [`ASKER`]. Gives the
    /// JSON of the command.
    fn ask(&self, target: &str) -> Value {
        let output = self.agent(&[
            "ask",
            "--kind",
            "trade_off",
            "--title",
            "Use the cache or the database?",
            "--context",
            "The cache is fast.\nThe database is correct.",
            "--target",
            target,
            "--blocks",
            target,
            "--option",
            "cache=Use the cache::A stale value is possible",
            "--option",
            "db=Use the database",
            "--recommend",
            "db",
            "--rationale",
            "A wrong value costs more than a slow value.",
            "--evidence",
            "src/read.rs:40",
            "--json",
        ]);
        assert_code(&output, 0);
        json(&output)
    }

    fn show(&self, id: &str) -> Value {
        let output = self.operator(&["show", id, "--json"]);
        assert_code(&output, 0);
        json(&output)
    }
}

fn id_of(asked: &Value) -> String {
    asked["id"].as_str().expect("an id").to_owned()
}

#[test]
fn the_real_bd_keeps_one_question_one_answer_and_one_delivery_across_processes() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let target = ws.task("Reader");
    assert!(ws.is_ready(&target));

    // The question blocks its target. A second ask gives the same record.
    let asked = ws.ask(&target);
    let id = id_of(&asked);
    assert_eq!(asked["created"], true, "{asked}");
    let again = ws.ask(&target);
    assert_eq!(id_of(&again), id);
    assert_eq!(again["created"], false, "{again}");
    assert!(!ws.is_ready(&target));
    let list = text(&ws.operator(&["list"]).stdout);
    assert!(list.starts_with("Open (1)\n"), "{list}");
    assert!(list.contains(&id), "{list}");

    // An agent session cannot answer, and the asker has no answer yet.
    let output = ws.agent(&["answer", &id, "--option", "cache"]);
    assert_code(&output, 1);
    assert_eq!(
        text(&output.stderr),
        format!(
            "bdm: only the operator answers a decision. \
             `bdm decisions answer` does not run in the agent session {ASKER}\n"
        )
    );
    assert_error(&ws.agent(&["deliver", &id, "--json"]), 5, "not_answered");
    assert_eq!(ws.show(&id)["state"], "open");

    // A deferral keeps the block, and the record keeps the deferral in a
    // new process.
    let output = ws.operator(&["defer", &id, "--reason", "After the release."]);
    assert_code(&output, 0);
    let deferred = ws.show(&id);
    assert_eq!(deferred["state"], "deferred", "{deferred}");
    assert_eq!(deferred["deferred"]["reason"], "After the release.");
    assert!(!ws.is_ready(&target));
    assert_error(&ws.agent(&["deliver", &id, "--json"]), 5, "not_answered");
    let list = text(&ws.operator(&["list", "--state", "deferred"]).stdout);
    assert!(list.starts_with("Deferred (1)\n"), "{list}");

    // The answer closes only the decision record. The target stays open,
    // gets one comment, and is ready again.
    let output = ws.operator(&[
        "answer",
        &id,
        "--option",
        "db",
        "--reason",
        "Correct data first.",
    ]);
    assert_code(&output, 0);
    assert_eq!(ws.status(&id), "closed");
    assert_eq!(ws.status(&target), "open");
    assert!(ws.is_ready(&target));
    let comment = format!(
        "Decision {id} (Use the cache or the database?): option db: Use the database\n\
         Reason: Correct data first."
    );
    assert_eq!(ws.comments(&target), std::slice::from_ref(&comment));

    // One answer: a second answer changes nothing.
    let second = ws.operator(&["answer", &id, "--option", "cache", "--json"]);
    assert_error(&second, 3, "already_answered");
    let answered = ws.show(&id);
    assert_eq!(answered["state"], "answered", "{answered}");
    assert_eq!(answered["answer"]["option"], "db");
    assert_eq!(answered["delivery"]["state"], "pending");
    assert_eq!(ws.comments(&target), [comment]);

    // One delivery: only the session that asked gets the answer, one time.
    let other = ws.decisions(Some("bdm-writer-1"), &["deliver", &id, "--json"]);
    assert_error(&other, 4, "wrong_receiver");
    assert_eq!(ws.show(&id)["delivery"]["state"], "pending");
    let output = ws.agent(&["deliver", &id, "--json"]);
    assert_code(&output, 0);
    let delivered = json(&output);
    assert_eq!(delivered["answer"]["option"], "db", "{delivered}");
    assert_eq!(delivered["answer"]["reason"], "Correct data first.");
    assert_eq!(delivered["delivery"]["state"], "delivered");
    assert_error(
        &ws.agent(&["deliver", &id, "--json"]),
        3,
        "already_delivered",
    );
    let shown = ws.show(&id);
    assert_eq!(shown["delivery"]["state"], "delivered", "{shown}");
    assert_eq!(shown["delivery"]["to"], ASKER);

    // The record is not in the default list after the delivery, and no
    // record waits for the operator.
    let list = text(&ws.operator(&["list", "--state", "open"]).stdout);
    assert_eq!(list, "No decision record matches the filter.\n");
}

#[test]
fn the_real_bd_records_a_stale_answer_for_a_closed_target() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let target = ws.task("Writer");
    let id = id_of(&ws.ask(&target));
    assert_code(&ws.operator(&["answer", &id, "--text", "Use both."]), 0);

    // A different actor closes the target before the asker gets the answer.
    ws.bd(&["close", &target, "--reason", "Done by hand."]);
    let list = text(&ws.operator(&["list", "--state", "answered"]).stdout);
    assert!(list.contains("the target bead is closed"), "{list}");

    // The stale result is final: each later process gets the same result.
    for _ in 0..2 {
        let output = ws.agent(&["deliver", &id, "--json"]);
        assert_error(&output, 4, "stale");
        assert_eq!(
            text(&output.stderr),
            format!("bdm: the answer of the decision {id} is stale: the target bead is closed\n")
        );
    }
    let shown = ws.show(&id);
    assert_eq!(shown["delivery"]["state"], "stale", "{shown}");
    assert_eq!(shown["delivery"]["reason"], "the target bead is closed");
    assert_eq!(shown["answer"]["text"], "Use both.");
    // The answer did not open the target again.
    assert_eq!(ws.status(&target), "closed");
}

/// Answers `where`, `version`, `show` and `list` like `bd`. `@WS@` is the
/// workspace. `list` knows each id that starts with `t-`, and no decision
/// record. `update`, `create`, `close` and `comments` write their
/// arguments to `bd-writes.log`.
const FAKE_BD: &str = r#"#!/bin/sh
case "$1" in
  where) echo '{"path": "@WS@", "prefix": "t"}' ;;
  version) echo '{"version": "1.3.4"}' ;;
  show)
    id="$4"
    printf '[{"id": "%s", "title": "Fake title of %s", "status": "open", "priority": 2, "issue_type": "task", "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z"}]\n' "$id" "$id"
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
  update|comments|create|close) echo "$*" >> "$(dirname "$0")/bd-writes.log" ;;
  *) echo "fake bd: unknown command $1" >&2; exit 1 ;;
esac
"#;

/// Answers `--version`, and `session list` with an empty list. Else writes
/// a start mark and echoes each input line.
const FAKE_AGENT: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Fake Agent)"; exit 0; fi
if [ "$1" = "session" ]; then exit 0; fi
mkdir -p "$BDM_DATA_DIR/started"
: > "$BDM_DATA_DIR/started/$BDM_SESSION"
echo "fake agent ready"
while IFS= read -r line; do
  echo "got: $line"
done
"#;

/// The tests never run the real `gh`: `bin/gh` comes first on the `PATH`
/// of `bdm`.
const FAKE_GH: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "gh version 9.9.9 (fake)"; exit 0; fi
echo "fake gh: unknown command $*" >&2
exit 1
"#;

/// A project with a fake `bd` and a fake agent.
struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    project: PathBuf,
    socket: String,
    server: bool,
}

impl Fixture {
    /// A project without a tmux server: `bdm` knows no session.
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
        beadmux_testutil::write_executable(base.join("bin/gh"), FAKE_GH);
        beadmux_testutil::fake_bwrap(&base.join("bin"));
        std::fs::create_dir_all(base.join("config")).expect("config dir");
        let agent = base.join("agent.sh");
        let config: String = ["claude", "codex", "opencode"]
            .iter()
            .map(|id| format!("[agents.{id}]\ncommand = \"{}\"\n", agent.display()))
            .collect();
        std::fs::write(base.join("config/config.toml"), config).expect("config file");
        Self {
            _dir: dir,
            base,
            project,
            socket: socket_name(),
            server: false,
        }
    }

    /// A project with a private tmux server, without the configuration of
    /// the user.
    fn new() -> Self {
        let mut fx = Self::without_server();
        let status = tmux(&fx.socket)
            .args(["-f", "/dev/null", "new-session", "-d", "-s", "keep"])
            .args(["sleep", "600"])
            .status()
            .expect("start tmux");
        assert!(status.success());
        fx.server = true;
        fx
    }

    fn bdm(&self, args: &[&str]) -> Output {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        Command::new(BDM)
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .arg("--bd")
            .arg(self.base.join("bd"))
            .args(["--socket", &self.socket, "-C"])
            .arg(&self.project)
            .args(args)
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .output()
            .expect("run bdm")
    }

    fn bdm_ok(&self, args: &[&str]) -> String {
        let output = self.bdm(args);
        assert!(output.status.success(), "bdm {args:?}: {output:?}");
        text(&output.stdout)
    }

    /// The write commands that the fake `bd` got.
    fn bd_writes(&self) -> String {
        std::fs::read_to_string(self.base.join("bd-writes.log")).unwrap_or_default()
    }

    /// Waits until the fake agent of `session` runs.
    fn wait_for_agent(&self, session: &str) {
        let mark = self.base.join("data/started").join(session);
        wait_until(|| mark.exists().then_some(()).ok_or("no start mark"));
    }

    fn status_of(&self, session: &str) -> Option<String> {
        let rows: Value = serde_json::from_str(&self.bdm_ok(&["ls", "--json"])).expect("ls json");
        let rows = rows.as_array()?;
        let row = rows.iter().find(|row| row["session"] == session)?;
        row["status"].as_str().map(str::to_owned)
    }

    fn pane_text(&self, session: &str) -> String {
        let output = tmux(&self.socket)
            .args(["capture-pane", "-p", "-t", session])
            .output()
            .expect("tmux capture-pane");
        assert!(output.status.success(), "{output:?}");
        text(&output.stdout)
    }

    /// Types `line` and Enter in the pane, as the operator does.
    fn type_line(&self, session: &str, line: &str) {
        for keys in [&["-l", line][..], &["Enter"]] {
            let status = tmux(&self.socket)
                .args(["send-keys", "-t", session])
                .args(keys)
                .status()
                .expect("tmux send-keys");
            assert!(status.success(), "{keys:?}");
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.server {
            return;
        }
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
    Some(
        Path::new(&dir)
            .join(format!("tmux-{}", uid.trim()))
            .join(socket),
    )
}

fn tmux(socket: &str) -> Command {
    let mut command = Command::new("tmux");
    command
        .args(["-L", socket])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    command
}

/// Calls `check` until it gives `Ok`, for 5 seconds.
fn wait_until<T>(mut check: impl FnMut() -> Result<T, &'static str>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        match check() {
            Ok(value) => return value,
            Err(problem) => assert!(Instant::now() < deadline, "{problem}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The commands that must not change a bead that is not a decision record.
fn refused_commands(id: &str) -> Vec<Vec<&str>> {
    vec![
        vec!["decisions", "answer", id, "--text", "yes"],
        vec!["decisions", "answer", id, "--option", "1"],
        vec!["decisions", "reject", id, "--reason", "No."],
        vec!["decisions", "take-over", id],
        vec!["decisions", "defer", id],
        vec!["decisions", "resume", id],
        vec!["decisions", "deliver", id, "--session", id],
        vec!["decisions", "withdraw", id],
    ]
}

#[test]
fn no_command_changes_a_bead_that_is_not_a_decision_record() {
    let fx = Fixture::without_server();
    // Without a tmux server, the list has no session, and the fake bd has
    // no record.
    assert_eq!(
        fx.bdm_ok(&["decisions"]),
        "No decision waits for the operator.\n"
    );
    let list: Value =
        serde_json::from_str(&fx.bdm_ok(&["decisions", "list", "--json"])).expect("list json");
    assert_eq!(list["decisions"], serde_json::json!([]));
    assert_eq!(list["waiting_sessions"], serde_json::json!([]));

    // `t-9` is a task, and bd does not know `bdm-root-project`.
    for id in ["t-9", "bdm-root-project"] {
        for args in refused_commands(id) {
            let output = fx.bdm(&args);
            assert_code(&output, 1);
            let stderr = text(&output.stderr);
            let expected = if id == "t-9" {
                "bdm: the bead t-9 is not a decision record. \
                 bdm changes only decision records, so the bead did not change\n"
            } else {
                "bdm: bead bdm-root-project not found\n"
            };
            assert_eq!(stderr, expected, "{args:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
        }
    }
    assert_eq!(fx.bd_writes(), "");
}

/// This test needs tmux. It makes a real waiting state: the fake agent
/// shows the text of a dialog, and the pane rules of Codex give the status
/// Waiting (ARCHITECTURE 8.6).
#[test]
fn a_session_at_a_dialog_is_a_link_and_gets_no_key_from_the_inbox_commands() {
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
    let session: Value = serde_json::from_str(&stdout).expect("one JSON object");
    let name = session["session"].as_str().expect("a name").to_owned();
    fx.wait_for_agent(&name);

    // A session that does not wait is not in the list.
    assert_eq!(
        fx.bdm_ok(&["decisions"]),
        "No decision waits for the operator.\n"
    );
    fx.type_line(&name, "press enter to confirm or esc to cancel");
    wait_until(|| {
        (fx.status_of(&name).as_deref() == Some("waiting"))
            .then_some(())
            .ok_or("the session does not wait")
    });
    let before = fx.pane_text(&name);

    // The list shows the session as a link, with the command that opens it.
    let list = fx.bdm_ok(&["decisions", "list"]);
    let attach = format!("bdm attach {name}");
    assert!(
        list.starts_with("Sessions that wait for the operator (1)\n"),
        "{list}"
    );
    assert!(list.contains(&attach), "{list}");
    assert!(
        list.ends_with(
            "A session in this list shows a dialog. \
             Only the operator answers a dialog, in the session.\n"
        ),
        "{list}"
    );
    let json: Value =
        serde_json::from_str(&fx.bdm_ok(&["decisions", "list", "--json"])).expect("list json");
    let waiting = json["waiting_sessions"].as_array().expect("a list");
    assert_eq!(waiting.len(), 1, "{json}");
    assert_eq!(waiting[0]["session"], name.as_str());
    assert_eq!(waiting[0]["attach"], attach.as_str());
    // A session at a dialog waits for the operator, as an open record
    // does: the selections with the open records show the session also.
    for state in ["open", "all"] {
        let list = fx.bdm_ok(&["decisions", "list", "--state", state]);
        assert!(
            list.starts_with("Sessions that wait for the operator (1)\n"),
            "{state}: {list}"
        );
        assert!(list.contains(&attach), "{state}: {list}");
    }
    // The other states, and a filter by a reference, show records only.
    for filter in [
        ["--state", "deferred"],
        ["--state", "answered"],
        ["--state", "closed"],
        ["--session", name.as_str()],
    ] {
        let args = [&["decisions", "list"][..], &filter[..]].concat();
        assert_eq!(
            fx.bdm_ok(&args),
            "No decision record matches the filter.\n",
            "{filter:?}"
        );
        let json_args = [&args[..], &["--json"][..]].concat();
        let json: Value = serde_json::from_str(&fx.bdm_ok(&json_args)).expect("list json");
        assert_eq!(json["waiting_sessions"], Value::Null, "{filter:?}");
    }

    // No command of the inbox answers the dialog: each one fails, the
    // pane gets no key, and the session waits as before.
    for args in refused_commands(&name) {
        let output = fx.bdm(&args);
        assert_code(&output, 1);
        assert_eq!(
            text(&output.stderr),
            format!("bdm: bead {name} not found\n"),
            "{args:?}"
        );
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(fx.pane_text(&name), before);
    assert_eq!(fx.status_of(&name).as_deref(), Some("waiting"));
    assert_eq!(fx.bd_writes(), "");
}
