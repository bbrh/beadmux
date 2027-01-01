//! Tests of `bdm run` (ARCHITECTURE 8.47) with the real binary, a fake `bd`
//! and a fake `tmux`. No test starts an agent or a tmux server.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use beadmux_core::queue::QueueStore;
use beadmux_core::{Paths, SessionStore};
use serde_json::{Value, json};

const BDM: &str = env!("CARGO_BIN_EXE_bdm");

/// It logs each command that is not a read.
const FAKE_BD: &str = r#"#!/bin/sh
case "$1" in
  where) echo '{"path": "@BASE@/project/.beads", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  list) cat '@BASE@/beads.json' ;;
  *) echo "$*" >> '@BASE@/calls'; exit 1 ;;
esac
"#;

/// It logs each command that is not a read.
const FAKE_TMUX: &str = r#"#!/bin/sh
if [ "$1" = -V ]; then echo 'tmux 3.5a'; exit 0; fi
case "$*" in
  *list-panes*) cat '@BASE@/panes' ;;
  *capture-pane*) ;;
  *display-message*) echo 'bdm-t-3|~||~|1797760800|~||~||~|' ;;
  *) echo "$*" >> '@BASE@/calls' ;;
esac
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    /// The agent of t-1 runs, and the agent of t-2 is not in tmux any more.
    /// `bdm-t-3` is in tmux without a record. The bead t-4 is in the queue.
    /// The TUI would write the last two sessions to the records.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        for name in ["project/.beads", "config", "bin"] {
            std::fs::create_dir_all(base.join(name)).expect("directory");
        }
        let fx = Self { _dir: dir, base };
        let script = |text: &str| text.replace("@BASE@", &fx.base.display().to_string());
        beadmux_testutil::write_executable(fx.base.join("bin/bd"), &script(FAKE_BD));
        beadmux_testutil::write_executable(fx.base.join("bin/tmux"), &script(FAKE_TMUX));
        let time = "2026-12-20T10:00:00Z";
        let bead = |n: u32| {
            json!({
                "id": format!("t-{n}"), "title": format!("Title {n}"), "status": "open",
                "priority": 2, "issue_type": "task", "created_at": time, "updated_at": time,
            })
        };
        let beads: Vec<Value> = (1..=4).map(bead).collect();
        fx.write(&fx.base.join("beads.json"), &json!(beads));

        let workspace = fx.base.join("project/.beads");
        let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
        let session = |n: u32| {
            json!({
                "name": format!("bdm-t-{n}"), "bead_id": format!("t-{n}"), "agent": "claude",
                "agent_session_id": null, "workdir": fx.base.join("project"), "created_at": time,
            })
        };
        fx.write(
            SessionStore::for_workspace(&paths, &workspace).path(),
            &json!({ "version": 1, "sessions": [session(1), session(2)] }),
        );
        let entry =
            json!({ "bead": "t-4", "added_by": "operator", "added_at": time, "approved_at": time });
        fx.write(
            &QueueStore::for_workspace(&paths, &workspace).record_file(),
            &json!({ "version": 2, "entries": [entry] }),
        );
        let pane = |n: u32| {
            format!(
                "pane|~|bdm-t-{n}|~|%{n}|~|0|~||~||~|0|~|{}|~|100|~|30|~|t-{n}|~|claude|~|{}\n",
                std::process::id(),
                workspace.display()
            )
        };
        let panes = pane(1) + &pane(3);
        std::fs::write(fx.base.join("panes"), panes).expect("panes");
        fx
    }

    fn write(&self, file: &Path, value: &Value) {
        std::fs::create_dir_all(file.parent().expect("parent")).expect("directory");
        std::fs::write(file, value.to_string()).expect("file");
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(BDM)
            .arg("--bd")
            .arg(self.base.join("bin/bd"))
            .args(["--socket", "bdm-test-runs", "-C"])
            .arg(self.base.join("project"))
            .arg("run")
            .args(args)
            .env("PATH", self.path())
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env_remove("BEADS_DIR")
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .output()
            .expect("run bdm")
    }

    fn path(&self) -> std::ffi::OsString {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = [self.base.join("bin")].into_iter();
        std::env::join_paths(paths.chain(std::env::split_paths(&path))).expect("PATH")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).expect("UTF-8")
    }

    fn json(&self, args: &[&str]) -> Value {
        let text = self.ok(&[args, &["--json"]].concat());
        serde_json::from_str(&text).expect("JSON")
    }

    /// Each file below the base directory with its content.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![self.base.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("directory") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    // A new empty directory is a change too.
                    files.insert(path.clone(), Vec::new());
                    dirs.push(path);
                } else {
                    let content = std::fs::read(&path).expect("file");
                    files.insert(path, content);
                }
            }
        }
        files
    }
}

#[test]
fn the_commands_agree_and_change_nothing() {
    let fx = Fixture::new();
    let before = fx.files();

    let list = fx.json(&["list"]);
    assert_eq!(list, fx.json(&["list"]), "a second process gives the same");
    assert_eq!(list["version"], 1);
    assert_eq!(list["problems"], json!([]));
    let runs = list["runs"].as_array().expect("runs");
    let beads: Vec<&Value> = runs
        .iter()
        .map(|run| &run["scope"]["beads"][0]["id"])
        .collect();
    assert_eq!(runs.len(), 4, "{beads:?}");
    let ended = runs.iter().find(|run| run["state"] == "finished");
    let ended = ended.expect("the run of t-2");
    assert_eq!(ended["scope"]["beads"][0]["id"], "t-2");
    assert_eq!(ended["ended_at"], Value::Null, "no record has the time");
    for run in runs {
        let id = run["id"].as_str().expect("id");
        assert_eq!(fx.json(&["status", id])["run"], *run);
    }
    let summary = fx.json(&["summary"]);
    assert_eq!(summary["counts"], list["counts"]);
    assert_eq!(summary["counts"]["queued"], 1);

    let table = fx.ok(&["list", "--all"]);
    let text = fx.ok(&["status", "bdm-t-1"]);
    let id = runs
        .iter()
        .find(|run| run["agents"][0]["session"] == "bdm-t-1");
    let id = id.expect("the run of t-1")["id"].as_str().expect("id");
    assert!(table.contains(id) && text.contains(id), "{table}\n{text}");
    assert!(text.contains("attach: bdm attach bdm-t-1"), "{text}");
    assert!(text.contains("stop: bdm stop bdm-t-1 --attempt "), "{text}");
    assert!(text.contains("Not now    pause: "), "{text}");
    assert!(fx.ok(&["summary"]).contains("queued 1"));
    assert_eq!(fx.json(&["attention"])["attention"], json!([]));
    assert_eq!(fx.ok(&["attention"]), "nothing waits for you\n");

    let changed: Vec<PathBuf> = {
        let after = fx.files();
        let keys = before.keys().chain(after.keys());
        keys.filter(|path| before.get(*path) != after.get(*path))
            .cloned()
            .collect()
    };
    assert_eq!(changed, Vec::<PathBuf>::new());
}

#[test]
fn an_unknown_run_and_a_bad_record_are_errors() {
    let fx = Fixture::new();
    let output = fx.run(&["status", "voyage-0123456789ab"]);
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("no run voyage-0123456789ab"), "{error}");

    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let queue = QueueStore::for_workspace(&paths, &fx.base.join("project/.beads"));
    fx.write(&queue.record_file(), &json!({ "version": 99 }));
    let output = fx.run(&["list"]);
    assert!(output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("bdm cannot read queue"), "{error}");
    assert_eq!(fx.json(&["list"])["problems"][0]["source"], "queue");
}

/// A question is in the list also when its run is gone.
#[test]
fn the_attention_list_shows_a_question_without_a_run() {
    let fx = Fixture::new();
    let file = fx.base.join("beads.json");
    let mut beads: Value =
        serde_json::from_slice(&std::fs::read(&file).expect("beads")).expect("JSON");
    let time = "2026-12-20T10:00:00Z";
    beads.as_array_mut().expect("beads").push(json!({
        "id": "t-9", "title": "Use A or B?", "status": "open", "priority": 2,
        "issue_type": beadmux_core::decisions::ISSUE_TYPE,
        "labels": [beadmux_core::decisions::LABEL], "created_at": time, "updated_at": time,
        "metadata": {
            beadmux_core::decisions::METADATA_KEY: "{\"v\":1,\"session\":\"bdm-gone\"}",
        },
    }));
    fx.write(&file, &beads);
    let list = fx.json(&["attention"]);
    let [item] = &list["attention"].as_array().expect("list")[..] else {
        panic!("{list}");
    };
    assert_eq!(
        (&item["need"], &item["run"]),
        (&json!("decision"), &Value::Null)
    );
    assert_eq!(item["decision"], "t-9");
    let command = json!(["bdm", "decisions", "show", "t-9"]);
    assert_eq!(item["actions"][0]["command"], command);
    let text = fx.ok(&["attention"]);
    assert!(text.contains("answer: bdm decisions show t-9"), "{text}");
}

#[test]
fn an_action_on_an_agent_has_the_checks_of_the_session_command() {
    let fx = Fixture::new();
    let refused = |args: &[&str], text: &str| {
        let before = fx.files();
        let output = fx.run(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {error}");
        assert!(error.contains(text), "{args:?}: {error}");
        let after = fx.files();
        // Only the log and the records of the ended sessions can change.
        let kept = |files: &BTreeMap<PathBuf, Vec<u8>>| {
            let text = files.values().map(|file| String::from_utf8_lossy(file));
            text.filter(|text| {
                text.contains("\"name\":\"bdm-t-2\"") || text.contains("\"name\": \"bdm-t-2\"")
            })
            .count()
        };
        assert_eq!(kept(&before), kept(&after), "{args:?}");
    };
    refused(&["pause", "bdm-t-1"], "has no pause");
    refused(&["resume", "bdm-t-2"], "no conversation that can continue");
    refused(&["retry", "bdm-t-1", "--yes"], "no run repeats the work");
    refused(&["answer", "bdm-t-1"], "no open question");
    // This process is the agent of t-1, and it is no helper session.
    std::fs::write(fx.base.join("panes"), "").expect("panes");
    refused(&["remove", "bdm-t-2"], "Give --yes");
    refused(
        &["remove", "bdm-t-2", "--yes", "--attempt", "old"],
        "another attempt",
    );
    let text = fx.ok(&["status", "bdm-t-2"]);
    let command = text
        .lines()
        .find_map(|line| line.split_once("remove: bdm run "));
    let (_, command) = command.expect("the action");
    let args: Vec<&str> = command.split(' ').chain(["--yes"]).collect();
    let removed = fx.ok(&args);
    assert!(
        removed.contains("Removed the record of bdm-t-2"),
        "{removed}"
    );
    assert!(!fx.run(&["status", "bdm-t-2"]).status.success());
}
