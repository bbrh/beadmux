//! `bdm beads` with the real binary and a fake `bd`.

use std::path::PathBuf;
use std::process::{Command, Output};

use beadmux_testutil::write_executable;

/// Records each call. The list is in the file `list.json`.
const FAKE_BD: &str = r#"#!/bin/sh
echo "$*" >> '@BASE@/calls'
case "$1" in
  where) echo '{"path": "@BASE@/.beads", "prefix": "t"}' ;;
  list) cat '@BASE@/list.json' ;;
  *) exit 1 ;;
esac
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    fn new(list: &str) -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        std::fs::create_dir(base.join(".beads")).expect("workspace");
        std::fs::write(base.join("list.json"), list).expect("list");
        let bd = FAKE_BD.replace("@BASE@", &base.display().to_string());
        write_executable(base.join("bd"), &bd);
        Self { _dir: dir, base }
    }

    /// The `PATH` has no tmux and no agent CLI.
    fn run(&self, args: &[&str]) -> Output {
        let bin = self.base.join("bin");
        std::fs::create_dir_all(&bin).expect("directory");
        for tool in ["sh", "cat"] {
            let _ = std::os::unix::fs::symlink(format!("/bin/{tool}"), bin.join(tool));
        }
        Command::new(env!("CARGO_BIN_EXE_bdm"))
            .arg("--bd")
            .arg(self.base.join("bd"))
            .arg("-C")
            .arg(&self.base)
            .arg("beads")
            .args(args)
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", self.base.join("home"))
            .output()
            .expect("bdm beads")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).expect("UTF-8")
    }
}

fn bead(id: &str, status: &str, blocker: Option<&str>) -> String {
    let dependency = blocker.map_or_else(String::new, |blocker| {
        format!(r#"{{"issue_id": "{id}", "depends_on_id": "{blocker}", "type": "blocks"}}"#)
    });
    format!(
        r#"{{"id": "{id}", "title": "Secret", "status": "{status}", "priority": 2,
            "issue_type": "task", "created_at": "2026-12-04T11:03:30Z",
            "updated_at": "2026-12-04T11:03:30Z", "dependencies": [{dependency}]}}"#
    )
}

#[test]
fn the_text_and_the_json_have_the_counts_of_the_tree() {
    let list = [
        bead("t-1", "open", None),
        bead("t-2", "open", Some("t-1")),
        bead("t-3", "in_progress", None),
        bead("t-4", "in_progress", Some("t-3")),
        bead("t-5", "deferred", None),
        bead("t-6", "closed", None),
    ];
    let fx = Fixture::new(&format!("[{}]", list.join(",")));
    let json: serde_json::Value = serde_json::from_str(&fx.ok(&["--json"])).expect("JSON");
    let expected = serde_json::json!({
        "version": 1, "ready": 1, "in_progress": 1, "blocked": 2,
        "open": 2, "deferred": 1, "closed": 1,
    });
    assert_eq!(json, expected);
    assert_eq!(
        fx.ok(&[]),
        "STATUS       BEADS\nready        1\nin progress  1\nblocked      2\n\
         open         2\ndeferred     1\nclosed       1\n"
    );
    // The command only reads.
    let calls = std::fs::read_to_string(fx.base.join("calls")).expect("calls");
    let run = "where --json\nlist --all --limit 0 --json\n";
    assert_eq!(calls, run.repeat(2));
}

#[test]
fn a_project_without_beads_has_zeros_and_a_failure_has_no_counts() {
    let fx = Fixture::new("[]");
    let json: serde_json::Value = serde_json::from_str(&fx.ok(&["--json"])).expect("JSON");
    assert_eq!(json["ready"], 0);
    std::fs::remove_file(fx.base.join("list.json")).expect("remove");
    let output = fx.run(&["--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{output:?}");
}
