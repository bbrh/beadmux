//! Tests of `bdm set --path` (ARCHITECTURE 8.26) with the real binary, a fake
//! `bd` and a fake `tmux`. No test starts an agent or a tmux server.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BDM: &str = env!("CARGO_BIN_EXE_bdm");

/// Knows the bead `t-1`, and writes the arguments of each update to a file.
const FAKE_BD: &str = r#"#!/bin/sh
case "$1" in
  where) echo '{"path": "@BASE@/project/sub/.beads", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  list) echo '[{"id": "t-1", "title": "A bead", "status": "open", "priority": 2, "issue_type": "task", "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z"}]' ;;
  *) echo "$*" >> '@BASE@/writes'; echo '[]' ;;
esac
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    /// A workspace in the subdirectory `sub` of the directory `project`.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        for name in ["project/sub/.beads", "project/docs", "config", "bin"] {
            std::fs::create_dir_all(base.join(name)).expect("directory");
        }
        for name in ["sub/a.txt", "docs/b.txt"] {
            std::fs::write(base.join("project").join(name), "text\n").expect("file");
        }
        let bd = FAKE_BD.replace("@BASE@", &base.display().to_string());
        beadmux_testutil::write_executable(base.join("bin/bd"), &bd);
        beadmux_testutil::fake_tmux(&base.join("bin"));
        beadmux_testutil::fake_bwrap(&base.join("bin"));
        // Never the real agent CLI.
        let config = "[agents.claude]\ncommand = \"/nowhere/claude\"\n";
        std::fs::write(base.join("config/config.toml"), config).expect("config");
        Self { _dir: dir, base }
    }

    fn commit(&self) {
        let project = self.base.join("project");
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["add", "sub/a.txt", "docs/b.txt"]);
        git(&project, &["commit", "-q", "-m", "init"]);
    }

    /// The stderr of `bdm set t-1 <args>` in the subdirectory. The command
    /// must succeed and save `saved`.
    fn set(&self, args: &[&str], saved: &str) -> String {
        let writes = self.base.join("writes");
        let _ = std::fs::remove_file(&writes);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        let output = Command::new(BDM)
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .arg("--bd")
            .arg(self.base.join("bin/bd"))
            .args(["--socket", "bdm-test-set", "set", "t-1"])
            .args(args)
            .current_dir(self.base.join("project/sub"))
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env_remove("BEADS_DIR")
            .env_remove("BDM_SOCKET")
            .env_remove("BDM_BD")
            .env_remove("BDM_SESSION")
            .env_remove("BDM_LOG")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .output()
            .expect("run bdm");
        assert!(output.status.success(), "{args:?}: {output:?}");
        let written = std::fs::read_to_string(&writes).expect("an update");
        assert!(written.contains(saved), "{args:?}: {written}");
        String::from_utf8(output.stderr).expect("UTF-8")
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .status();
    assert!(status.expect("run git").success(), "git {args:?}");
}

#[test]
fn a_path_that_the_repository_does_not_have_gives_a_warning_and_is_saved() {
    let fx = Fixture::new();
    fx.commit();
    // The paths start at the top directory, not at the directory of the caller.
    assert_eq!(
        fx.set(&["--path", "docs/", "--path", "sub/a.txt"], "docs"),
        ""
    );
    assert_eq!(fx.set(&["--no-paths"], "bdm_paths"), "");

    let err = fx.set(
        &["--path", "docs", "--path", "dosc", "--path", "a.txt"],
        "dosc",
    );
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 2, "{err}");
    for (line, path) in lines.iter().zip(["a.txt", "dosc"]) {
        let start =
            format!("warning: the last commit of the repository does not have the path {path}.");
        assert!(line.starts_with(&start), "{err}");
    }
}

#[test]
fn a_failed_check_of_the_paths_gives_one_warning_and_the_paths_are_saved() {
    let fx = Fixture::new();
    let err = fx.set(&["--path", "docs", "--path", "dosc"], "dosc");
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(
        err.starts_with("warning: the bead keeps the paths, but bdm cannot check"),
        "{err}"
    );
}
