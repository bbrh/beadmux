//! Tests of `bdm queue` (ARCHITECTURE 8.30) with the real binary, a fake
//! `bd` and a fake `tmux`. The fake `tmux` gives the panes that a test
//! writes. The process id of a pane is the id of the test process, so each
//! `bdm` of the test runs in this pane. No test starts an agent or a tmux
//! server.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use beadmux_core::queue::{Adder, QueueRecord, QueueStore};
use beadmux_core::{AgentSession, Paths, SessionStore};
use chrono::Utc;
use serde_json::{Value, json};

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
/// A project session, another one, a helper session, and a bead agent.
const ROOT: &str = "bdm-root-project";
const OTHER_ROOT: &str = "bdm-root-project-2";
const HELPER: &str = "bdm-root-project-3";
const WORKER: &str = "bdm-t-6";

/// `list` prints the beads of `--id=<ids>`, else all beads.
const FAKE_BD: &str = r#"#!/bin/sh
dir='@BASE@'
case "$1" in
  where) echo '{"path": "@BASE@/project/.beads", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  list)
    files="$dir"/beads/*.json
    for arg in "$@"; do case "$arg" in --id=*) files="$dir/beads/${arg#--id=}.json" ;; esac; done
    sep=''
    printf '['
    for file in $files; do
      [ -f "$file" ] || continue
      printf '%s' "$sep"
      cat "$file"
      sep=','
    done
    echo ']'
    ;;
  show) printf '['; cat "$dir/beads/$4.json"; echo ']' ;;
  update) echo "$*" >> "$dir/updates"; echo '[]' ;;
  *) echo "fake bd: unknown command $1" >&2; exit 1 ;;
esac
"#;

/// Gives the panes of the file `panes`. Without it, no server runs.
const FAKE_TMUX: &str = r#"#!/bin/sh
if [ "$1" = "-V" ]; then echo 'tmux 3.5a'; exit 0; fi
if [ ! -f '@BASE@/panes' ]; then echo 'no server running on /nowhere' >&2; exit 1; fi
case "$*" in *list-panes*) cat '@BASE@/panes' ;; esac
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    /// A project with the open beads `t-1`, `t-2`, `t-3` and `t-6`, the bead
    /// `t-4` that `t-1` blocks, and the closed bead `t-5`. The sessions of
    /// the constants have records, and no agent runs.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        for name in ["project/.beads", "config", "beads", "bin"] {
            std::fs::create_dir_all(base.join(name)).expect("directory");
        }
        let fx = Self { _dir: dir, base };
        let script = |text: &str| text.replace("@BASE@", &fx.base.display().to_string());
        beadmux_testutil::write_executable(fx.base.join("bin/bd"), &script(FAKE_BD));
        beadmux_testutil::write_executable(fx.base.join("bin/tmux"), &script(FAKE_TMUX));
        beadmux_testutil::fake_bwrap(&fx.base.join("bin"));
        let config = "[[promote.stages]]\nname = \"main\"\nbranch = \"main\"\n\
                      [queue]\nneed_mib = 0\n";
        std::fs::write(fx.base.join("config/config.toml"), config).expect("config");
        for id in ["t-1", "t-2", "t-3", "t-6"] {
            fx.bead(id, &json!({}));
        }
        let blocks = json!([{"issue_id": "t-4", "depends_on_id": "t-1", "type": "blocks"}]);
        fx.bead("t-4", &json!({"dependencies": blocks}));
        fx.bead("t-5", &json!({"status": "closed"}));
        for (name, bead, owner) in [
            (ROOT, "", None),
            (OTHER_ROOT, "", None),
            (HELPER, "", Some(ROOT)),
            (WORKER, "t-6", None),
        ] {
            fx.session(name, bead, owner);
        }
        fx
    }

    fn bead(&self, id: &str, more: &Value) {
        let mut bead = json!({
            "id": id, "title": format!("Title of {id}"), "status": "open", "priority": 2,
            "issue_type": "task",
            "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z",
        });
        let fields = bead.as_object_mut().expect("object");
        fields.extend(more.as_object().expect("object").clone());
        let file = self.base.join(format!("beads/{id}.json"));
        std::fs::write(file, bead.to_string()).expect("bead file");
    }

    fn paths(&self) -> Paths {
        Paths::new(self.base.join("config"), self.base.join("data"))
    }

    fn workspace(&self) -> PathBuf {
        self.base.join("project/.beads")
    }

    fn session(&self, name: &str, bead: &str, owner: Option<&str>) {
        let session: AgentSession = serde_json::from_value(json!({
            "name": name, "bead_id": bead, "agent": "claude", "agent_session_id": null,
            "workdir": self.base.join("project"), "created_at": Utc::now(), "owner": owner,
        }))
        .expect("session record");
        SessionStore::for_workspace(&self.paths(), &self.workspace())
            .update(|all| all.push(session))
            .expect("session store");
    }

    /// Each `bdm` after this call runs in the pane of the live `session`.
    fn enter_pane(&self, session: &str, bead: &str) {
        let line = format!(
            "pane|~|{session}|~|%1|~|0|~||~||~|0|~|{}|~|100|~|30|~|{bead}|~|claude|~|{}\n",
            std::process::id(),
            self.workspace().display()
        );
        std::fs::write(self.base.join("panes"), line).expect("panes");
    }

    fn leave_pane(&self) {
        std::fs::remove_file(self.base.join("panes")).expect("panes");
    }

    /// `bdm queue` with `args`. `caller` is the value of `BDM_SESSION`.
    fn command(&self, caller: Option<&str>, args: &[&str]) -> Command {
        self.bdm(caller, &[&["queue"], args].concat())
    }

    /// `bdm` with `args`.
    fn bdm(&self, caller: Option<&str>, args: &[&str]) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        let mut command = Command::new(BDM);
        command
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .arg("--bd")
            .arg(self.base.join("bin/bd"))
            .args(["--socket", "bdm-test-queue", "-C"])
            .arg(self.base.join("project"))
            .args(args)
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env_remove("BEADS_DIR")
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(caller) = caller {
            command.env("BDM_SESSION", caller);
        }
        command
    }

    fn run(&self, caller: Option<&str>, args: &[&str]) -> Output {
        self.command(caller, args).output().expect("run bdm")
    }

    /// Runs a command that must succeed. Gives stdout and stderr.
    fn ok(&self, caller: Option<&str>, args: &[&str]) -> (String, String) {
        let output = self.run(caller, args);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let (out, err) = (text(&output.stdout), text(&output.stderr));
        assert!(output.status.success(), "{caller:?} {args:?}: {out}\n{err}");
        (out, err)
    }

    /// Runs a command that must fail with `expected` and change nothing.
    fn refused(&self, caller: Option<&str>, args: &[&str], expected: &str) {
        let before = self.record();
        let output = self.run(caller, args);
        let err = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{caller:?} {args:?}: {output:?}"
        );
        assert!(err.contains(expected), "{caller:?} {args:?}: {err}");
        assert_eq!(self.record(), before, "{caller:?} {args:?}");
    }

    /// Runs a command on a new terminal with the answer `answer`. Gives the
    /// text of the terminal.
    #[cfg(target_os = "linux")]
    fn on_terminal(&self, caller: Option<&str>, args: &[&str], answer: &str) -> String {
        let (code, text) = Self::answer(&self.command(caller, args), answer);
        assert_eq!(code, Some(0), "{args:?}: {text}");
        text
    }

    /// The exit status and the text of `inner` on a new terminal.
    #[cfg(target_os = "linux")]
    fn answer(inner: &Command, answer: &str) -> (Option<i32>, String) {
        use std::io::Write as _;

        let words = std::iter::once(inner.get_program()).chain(inner.get_args());
        let words: Vec<String> = words
            .map(|word| format!("'{}'", word.to_str().expect("utf-8")))
            .collect();
        let mut command = Command::new("script");
        command.args(["-qec", &words.join(" "), "/dev/null"]);
        for (name, value) in inner.get_envs() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("run script");
        let mut stdin = child.stdin.take().expect("stdin");
        writeln!(stdin, "{answer}").expect("answer");
        drop(stdin);
        let output = child.wait_with_output().expect("wait for script");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), text)
    }

    /// Makes the project a git repository with the branch `main`, and gives
    /// the beads `ids` the stage `main`.
    fn with_stage(&self, ids: &[&str]) {
        let project = self.base.join("project");
        let user = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let commit = ["commit", "-q", "--allow-empty", "-m", "init"];
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[&user[..], &commit].concat(),
        ] {
            let mut git = Command::new("git");
            let status = git.arg("-C").arg(&project).args(args).status();
            assert!(status.expect("run git").success());
        }
        for id in ids {
            self.bead(id, &json!({"metadata": {"bdm_promote": "main"}}));
        }
    }

    fn record(&self) -> QueueRecord {
        QueueStore::for_workspace(&self.paths(), &self.workspace())
            .load()
            .expect("queue record")
    }

    fn order(&self) -> Vec<String> {
        let entries = self.record().entries;
        entries.into_iter().map(|entry| entry.bead).collect()
    }

    fn list(&self) -> Value {
        let (out, _) = self.ok(None, &["list", "--json"]);
        serde_json::from_str(&out).expect("one JSON value")
    }
}

/// The changes that only the operator can do. `t-1` is an entry that waits
/// for the approval.
const OPERATOR_ONLY: [&[&str]; 4] = [
    &["approve", "t-1"],
    &["move", "t-1", "2"],
    &["pause"],
    &["resume"],
];

#[test]
fn the_operator_can_run_each_command() {
    let fx = Fixture::new();
    assert_eq!(fx.ok(None, &["list"]).0, "The queue is empty.\n");
    for id in ["t-1", "t-2", "t-3"] {
        fx.ok(None, &["add", id]);
    }
    let added = &fx.record().entries[0];
    assert_eq!(added.added_by, Adder::Operator);
    assert!(added.approved_at.is_some());
    fx.refused(None, &["approve", "t-1"], "is approved");

    fx.ok(None, &["move", "t-3", "1"]);
    assert_eq!(fx.order(), ["t-3", "t-1", "t-2"]);
    fx.ok(None, &["remove", "t-1"]);
    assert_eq!(fx.order(), ["t-3", "t-2"]);
    fx.refused(None, &["remove", "t-1"], "is not in the queue");
    fx.ok(None, &["pause"]);
    assert!(fx.ok(None, &["list"]).0.starts_with("The queue is paused."));
    assert_eq!(fx.list()["paused"], true);
    fx.ok(None, &["resume"]);
    assert_eq!(fx.list()["paused"], false);
}

#[test]
fn an_entry_of_a_project_session_waits_and_stays_after_the_session() {
    let fx = Fixture::new();
    let (out, _) = fx.ok(Some(ROOT), &["add", "t-1", "--agent", "codex"]);
    assert!(out.contains("waits for the approval of the operator"));
    fx.ok(None, &["add", "t-2"]);
    for args in OPERATOR_ONLY {
        fx.refused(Some(ROOT), args, "only the operator can");
    }
    fx.refused(Some(ROOT), &["remove", "t-2"], "that added");
    fx.refused(Some(OTHER_ROOT), &["remove", "t-1"], "that added");
    fx.ok(Some(ROOT), &["list"]);

    // The end of the session and the removal of its record.
    SessionStore::for_workspace(&fx.paths(), &fx.workspace())
        .update(|all| all.retain(|session| session.name != ROOT))
        .expect("session store");
    let entry = &fx.list()["entries"][0];
    assert_eq!(entry["bead_id"], "t-1");
    assert_eq!(
        (&entry["agent"], &entry["session"]),
        (&json!("codex"), &json!(ROOT))
    );
    assert_eq!(entry["approved"], false);
    assert_eq!(entry["waits_for"], json!([{"reason": "approval"}]));

    fx.ok(None, &["approve", "t-1"]);
    let entry = &fx.list()["entries"][0];
    assert_eq!(
        (&entry["approved"], &entry["waits_for"]),
        (&json!(true), &json!([]))
    );
}

#[test]
fn a_project_session_removes_its_own_entry() {
    let fx = Fixture::new();
    fx.ok(Some(ROOT), &["add", "t-1"]);
    fx.ok(Some(ROOT), &["remove", "t-1"]);
    assert!(fx.order().is_empty());
}

#[test]
fn a_bead_agent_a_helper_and_an_unknown_caller_only_read() {
    let fx = Fixture::new();
    fx.ok(Some(ROOT), &["add", "t-1"]);
    let agent = "This command runs in the agent session";
    let unknown = "BDM_SESSION has the name \"bdm-nope\"";
    for (caller, expected) in [(WORKER, agent), (HELPER, agent), ("bdm-nope", unknown)] {
        for args in OPERATOR_ONLY {
            fx.refused(Some(caller), args, expected);
        }
        fx.refused(Some(caller), &["add", "t-2"], expected);
        fx.refused(Some(caller), &["remove", "t-1"], expected);
        let (out, _) = fx.ok(Some(caller), &["list"]);
        assert!(out.contains("t-1"), "{out}");
    }
}

#[test]
fn an_agent_that_changes_bdm_session_is_not_the_operator() {
    let fx = Fixture::new();
    fx.ok(Some(ROOT), &["add", "t-1"]);
    let worker = "This command runs in the agent session bdm-t-6";
    fx.enter_pane(WORKER, "t-6");
    for caller in [None, Some(ROOT), Some("bdm-nope")] {
        for args in OPERATOR_ONLY {
            fx.refused(caller, args, worker);
        }
        fx.refused(caller, &["add", "t-2"], worker);
        fx.refused(caller, &["remove", "t-1"], worker);
    }
    // The project session stays itself: its entry waits for the approval.
    fx.enter_pane(ROOT, "");
    for args in OPERATOR_ONLY {
        fx.refused(
            None,
            args,
            "This command runs in the agent session bdm-root",
        );
    }
    fx.ok(None, &["add", "t-2"]);
    assert_eq!(fx.record().entries[1].approved_at, None);
    fx.leave_pane();
    fx.ok(None, &["approve", "t-2"]);
}

#[test]
fn without_readable_session_records_nobody_is_the_operator() {
    let fx = Fixture::new();
    fx.ok(Some(ROOT), &["add", "t-1"]);
    let file = fx.paths().sessions_file(&fx.workspace());
    let records = std::fs::read(&file).expect("session records");
    std::fs::write(&file, "{").expect("session records");
    for caller in [None, Some(ROOT), Some(WORKER), Some("bdm-nope")] {
        for args in OPERATOR_ONLY {
            fx.refused(caller, args, "cannot find the caller of this command");
        }
        fx.refused(caller, &["add", "t-2"], "cannot find the caller");
        fx.refused(caller, &["remove", "t-1"], "cannot find the caller");
    }
    let (out, err) = fx.ok(None, &["list"]);
    assert!(out.contains("t-1") && err.contains("cannot read the agent sessions"));
    std::fs::write(&file, records).expect("session records");
    fx.ok(None, &["approve", "t-1"]);
}

#[test]
fn an_add_refuses_a_bead_that_cannot_start_and_takes_a_blocked_bead() {
    let fx = Fixture::new();
    fx.refused(None, &["add", "t-99"], "bd does not know the bead t-99");
    fx.refused(None, &["add", "t-5"], "the bead t-5 is closed");
    fx.refused(None, &["add", "t-1", "--agent", "nope"], "nope");
    fx.ok(None, &["add", "t-1"]);
    fx.refused(None, &["add", "t-1"], "is in the queue, at position 1");
    fx.refused(Some(ROOT), &["add", "t-1"], "is in the queue");

    // The live agent of `t-6` runs in a pane that is not a parent of `bdm`.
    fx.enter_pane(WORKER, "t-6");
    let panes = std::fs::read_to_string(fx.base.join("panes")).expect("panes");
    let mut other = Command::new("sleep").arg("60").spawn().expect("sleep");
    let own = format!("|~|{}|~|", std::process::id());
    let panes = panes.replace(&own, &format!("|~|{}|~|", other.id()));
    std::fs::write(fx.base.join("panes"), panes).expect("panes");
    fx.refused(None, &["add", "t-6"], "has the live agent session bdm-t-6");
    other.kill().expect("kill");
    other.wait().expect("wait");
    fx.leave_pane();

    fx.ok(None, &["add", "t-4"]);
    let blocked = json!([{"reason": "blocked", "blockers": ["t-1"]}]);
    assert_eq!(fx.list()["entries"][1]["waits_for"], blocked);
    assert!(fx.ok(None, &["list"]).0.contains("blocked by t-1"));
    fx.bead("t-1", &json!({"status": "closed"}));
    assert_eq!(fx.list()["entries"][1]["waits_for"], json!([]));
}

#[test]
fn processes_that_write_at_the_same_time_lose_no_change() {
    let fx = Fixture::new();
    let ids: Vec<String> = (10..18).map(|n| format!("t-{n}")).collect();
    for id in &ids {
        fx.bead(id, &json!({}));
    }
    let spawn = |(index, id): (usize, &String)| {
        // The operator and two project sessions.
        let caller = [None, Some(ROOT), Some(OTHER_ROOT)][index % 3];
        fx.command(caller, &["add", id]).spawn().expect("run bdm")
    };
    let children: Vec<_> = ids.iter().enumerate().map(spawn).collect();
    for child in children {
        let output = child.wait_with_output().expect("wait for bdm");
        assert!(output.status.success(), "{output:?}");
    }
    let mut order = fx.order();
    order.sort();
    assert_eq!(order, ids);
}

#[test]
fn a_stage_that_the_operator_did_not_confirm_is_none_with_a_warning() {
    let fx = Fixture::new();
    fx.with_stage(&["t-1", "t-2"]);
    let warning = "nobody confirmed the stage main for the entry of";
    let (_, err) = fx.ok(Some(ROOT), &["add", "t-1"]);
    assert!(err.contains(warning), "{err}");
    // No terminal, so no question.
    let (_, err) = fx.ok(None, &["add", "t-2"]);
    assert!(err.contains(warning), "{err}");
    let (_, err) = fx.ok(None, &["approve", "t-1"]);
    assert!(err.contains(warning), "{err}");
    let (_, err) = fx.ok(None, &["add", "t-3"]);
    assert!(err.is_empty(), "{err}");
    assert!(fx.record().entries.iter().all(|e| e.confirmed.is_none()));
    assert_eq!(fx.list()["entries"][0]["promote"], "none");
}

#[cfg(target_os = "linux")]
#[test]
fn only_the_operator_confirms_the_stage_on_a_terminal() {
    let fx = Fixture::new();
    fx.with_stage(&["t-1", "t-2", "t-3"]);
    let question = "Permit this plan for";
    // An agent gets no question, also on a terminal.
    let text = fx.on_terminal(Some(ROOT), &["add", "t-1"], "y");
    assert!(!text.contains(question), "{text}");
    assert_eq!(fx.record().entries[0].confirmed, None);

    let text = fx.on_terminal(None, &["approve", "t-1"], "y");
    assert!(text.contains(question) && text.contains(ROOT), "{text}");
    fx.on_terminal(None, &["add", "t-2"], "y");
    let text = fx.on_terminal(None, &["add", "t-3"], "n");
    assert!(text.contains("nobody confirmed the stage main"), "{text}");
    let record = fx.record();
    let stages: Vec<&str> = record.entries.iter().map(|entry| entry.stage()).collect();
    assert_eq!(stages, ["main", "main", "none"]);
}

#[test]
fn an_approval_of_several_beads_approves_each_one_that_it_can() {
    let fx = Fixture::new();
    for id in ["t-1", "t-2", "t-3"] {
        fx.ok(Some(ROOT), &["add", id]);
    }
    let (out, _) = fx.ok(None, &["approve", "t-1", "t-2"]);
    assert!(
        out.contains("Approved t-1.") && out.contains("Approved t-2."),
        "{out}"
    );
    let output = fx.run(None, &["approve", "t-1", "t-9", "t-3"]);
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("t-1") && err.contains("t-9"), "{err}");
    assert!(
        fx.record()
            .entries
            .iter()
            .all(|entry| entry.approved_at.is_some())
    );
    assert_eq!(fx.run(None, &["approve"]).status.code(), Some(2));
}

#[test]
fn an_approval_changes_the_agent_and_keeps_the_position() {
    let fx = Fixture::new();
    for id in ["t-1", "t-2", "t-3"] {
        fx.ok(Some(ROOT), &["add", id, "--agent", "claude"]);
    }
    let before = fx.record().entries;
    fx.refused(None, &["approve", "t-1", "--agent", "nope"], "nope");
    let agent = ["approve", "t-1", "--agent", "codex"];
    fx.refused(Some(ROOT), &agent, "only the operator can");

    let (out, _) = fx.ok(None, &agent);
    assert!(out.contains("agent claude") && out.contains("agent codex"));
    // Without the option, the entry keeps its agent.
    fx.ok(None, &["approve", "t-2"]);
    let after = fx.record().entries;
    assert_eq!(fx.order(), ["t-1", "t-2", "t-3"]);
    let agents: Vec<_> = after.iter().map(|entry| entry.agent.as_deref()).collect();
    assert_eq!(agents, [Some("codex"), Some("claude"), Some("claude")]);
    assert_eq!(after[0].added_by, before[0].added_by);
    assert_eq!(after[0].added_at, before[0].added_at);
    assert!(after[0].approved_at.is_some());
    assert_eq!(after[2], before[2]);
}

#[test]
fn a_full_machine_shows_in_the_list_and_warns_at_a_start_that_continues() {
    let fx = Fixture::new();
    beadmux_testutil::fake_tmux(&fx.base.join("bin"));
    let config = std::fs::read_to_string(fx.base.join("config/config.toml")).expect("config");
    let agent = fx.base.join("bin/agent");
    beadmux_testutil::write_executable(&agent, "#!/bin/sh\nexit 0\n");
    let config = format!(
        "{config}max_agents = 1\n[agent]\nsandbox = false\n[agents.claude]\ncommand = {:?}\n",
        agent.display().to_string()
    );
    std::fs::write(fx.base.join("config/config.toml"), config).expect("config");
    let slots = || -> Value {
        let output = fx.bdm(Some(ROOT), &["slots", "--json"]).output();
        serde_json::from_slice(&output.expect("run bdm").stdout).expect("one JSON value")
    };
    let start = |id: &str| {
        let output = fx.bdm(None, &["start", id]).output().expect("run bdm");
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        assert!(output.status.success(), "{output:?}");
        text(&output.stderr)
    };
    fx.ok(None, &["add", "t-3"]);
    let free = slots();
    assert_eq!(
        (&free["advice"], &free["used"]),
        (&json!("start"), &json!(0))
    );
    assert_eq!(fx.list()["entries"][0]["waits_for"], json!([]));

    let err = start("t-1");
    assert!(!err.contains("agent slot"), "{err}");
    let full = slots();
    assert_eq!(
        (&full["advice"], &full["used"]),
        (&json!("queue"), &json!(1))
    );
    assert_eq!(full["agents"][0]["session"], "bdm-t-1");
    let reason = json!([{"reason": "slot", "kind": "machine", "used": 1, "limit": 1}]);
    assert_eq!(fx.list()["entries"][0]["waits_for"], reason);

    let err = start("t-2");
    assert!(err.contains("the machine has no free agent slot"), "{err}");
    assert_eq!(slots()["used"], 2);
    // `bdm capacity` gives the same count.
    let output = fx
        .bdm(Some(ROOT), &["capacity", "--cached", "--json"])
        .output();
    let output = output.expect("run bdm");
    let capacity: Value = serde_json::from_slice(&output.stdout).expect("one JSON value");
    let count = json!({"used": 2, "starting": 0, "by_agent": {"claude": 2}});
    let workers = json!({"project": count, "machine": count});
    assert_eq!(
        (&capacity["workers"], &capacity["unavailable"]),
        (&workers, &json!([]))
    );
    let updates = std::fs::read_to_string(fx.base.join("updates")).expect("claims");
    assert_eq!(updates.matches("--claim").count(), 2, "{updates}");
}

#[test]
fn a_run_id_selects_its_entry_and_a_pause_holds_one_entry() {
    let fx = Fixture::new();
    for id in ["t-1", "t-2"] {
        fx.ok(None, &["add", id]);
    }
    let list = fx.list();
    let run = list["entries"][1]["run"].as_str().expect("run").to_owned();
    fx.ok(None, &["move", &run, "1"]);
    assert_eq!(fx.order(), ["t-2", "t-1"]);
    fx.refused(Some(ROOT), &["pause", &run], "only the operator can");
    fx.ok(None, &["pause", &run]);
    let list = fx.list();
    assert_eq!(
        list["entries"][0]["waits_for"],
        json!([{"reason": "paused"}])
    );
    assert_eq!(list["entries"][1]["waits_for"], json!([]));
    fx.ok(None, &["resume", &run]);
    fx.refused(None, &["start", &run], "bdm starts");
    fx.ok(None, &["remove", &run]);
    assert_eq!(fx.order(), ["t-1"]);
}

#[test]
fn a_workflow_of_an_agent_waits_for_its_approval_and_starts_nothing() {
    let fx = Fixture::new();
    let add = ["add", "t-1", "--workflow", "Check requirements"];
    let (out, _) = fx.ok(Some(ROOT), &add);
    assert!(out.contains("bdm queue approve t-1"), "{out}");
    let list = fx.list();
    let entry = &list["entries"][0];
    assert_eq!(entry["workflow"], "Check requirements");
    assert_eq!(entry["waits_for"], json!([{"reason": "approval"}]));
    fx.refused(Some(ROOT), &["approve", "t-1"], "only the operator can");
    fx.refused(None, &["approve", "t-1", "--agent", "codex"], "--agent");
    fx.ok(None, &["approve", "t-1"]);
    assert_eq!(fx.list()["entries"][0]["run"], entry["run"]);
    assert!(!fx.base.join("updates").exists());
    fx.refused(None, &["add", "t-2", "--workflow", "nope"], "nope");
}

#[test]
fn the_approval_of_a_workflow_prints_its_plan_and_refuses_one_that_cannot_start() {
    let fx = Fixture::new();
    for id in ["t-1", "t-2"] {
        fx.ok(Some(ROOT), &["add", id, "--step", "implement"]);
    }
    let (out, err) = fx.ok(None, &["approve", "t-1"]);
    for part in ["bead: t-1", "Finish at: local work", "Approved t-1."] {
        assert!(out.contains(part), "{part}: {out}");
    }
    // A script gets no question.
    assert!(!format!("{out}{err}").contains("[y/N]"), "{out}{err}");

    let file = fx.base.join("config/config.toml");
    let config = std::fs::read_to_string(&file).expect("config");
    std::fs::write(&file, format!("{config}[agent]\nsandbox = false\n")).expect("config");
    fx.refused(None, &["approve", "t-2"], "cannot approve t-2");
}

#[cfg(target_os = "linux")]
#[test]
fn the_operator_reads_the_plan_of_a_workflow_on_a_terminal_before_the_approval() {
    let fx = Fixture::new();
    for id in ["t-1", "t-2"] {
        fx.ok(Some(ROOT), &["add", id, "--step", "implement"]);
    }
    let before = fx.record();
    let run = before.entries[1].run();
    let of_run = fx.bdm(None, &["run", "approve", &run]);
    for (command, input) in [
        (fx.command(None, &["approve", "t-1"]), "bead: t-1"),
        (of_run, "bead: t-2"),
    ] {
        for answer in ["n", ""] {
            let (code, text) = Fixture::answer(&command, answer);
            assert_eq!(code, Some(0), "{text}");
            for part in [
                input,
                "Finish at: local work",
                "Approve this plan for the queue? [y/N]",
                "Nothing changed",
            ] {
                assert!(text.contains(part), "{part}: {text}");
            }
            assert!(!text.contains("Approved"), "{text}");
        }
    }
    assert_eq!(fx.record(), before);
    fx.on_terminal(None, &["approve", "t-1"], "y");
    let (code, text) = Fixture::answer(&fx.bdm(None, &["run", "approve", &run]), "y");
    assert_eq!(code, Some(0), "{text}");
    let entries = fx.record().entries;
    assert!(entries.iter().all(|entry| entry.approved_at.is_some()));
}

#[test]
fn an_action_of_bdm_run_has_the_checks_of_the_queue_command() {
    let fx = Fixture::new();
    fx.ok(Some(ROOT), &["add", "t-1"]);
    let run = fx.list()["entries"][0]["run"]
        .as_str()
        .expect("run")
        .to_owned();
    // The exit status, the text, and if the queue changed.
    let act = |caller: Option<&str>, args: &[&str]| {
        let before = fx.record();
        let output = fx.bdm(caller, &[&["run"], args].concat()).output();
        let output = output.expect("run bdm");
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text).into_owned();
        (output.status.code(), text, fx.record() != before)
    };
    let refused = |caller, args: &[&str], expected: &str| {
        let (code, text, changed) = act(caller, args);
        assert_eq!((code, changed), (Some(1), false), "{args:?}: {text}");
        assert!(text.contains(expected), "{args:?}: {text}");
    };
    let done = |args: &[&str]| {
        let (code, text, changed) = act(None, args);
        assert_eq!((code, changed), (Some(0), true), "{args:?}: {text}");
    };
    let only = "only the operator can";
    refused(Some(ROOT), &["approve", &run], only);
    refused(Some(OTHER_ROOT), &["remove", &run, "--yes"], "that added");
    refused(Some(WORKER), &["remove", &run, "--yes"], "agent session");
    // No option takes the place of the plan.
    refused(None, &["approve", &run, "--yes"], "takes no --yes");
    done(&["approve", &run]);
    refused(None, &["approve", &run], "nothing of this run waits");
    refused(Some(ROOT), &["pause", &run], only);
    done(&["pause", &run]);
    assert_eq!(fx.list()["entries"][0]["paused"], true);
    refused(Some(ROOT), &["resume", &run, "--yes"], only);
    done(&["resume", &run]);
    refused(None, &["take-over", &run, "--yes"], "the run did not start");
    refused(None, &["remove", &run], "--yes");
    refused(None, &["pause", "t-9"], "no run");
    done(&["remove", &run, "--yes"]);
    assert!(fx.order().is_empty());
}
