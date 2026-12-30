//! Tests of the caller checks (ARCHITECTURE 8.20) with the real binary, a
//! fake `bd` and a fake `tmux`. The process id of the pane is the id of the
//! test process, so each `bdm` of the test runs in this pane, as in
//! `queue.rs`. No test starts an agent or a tmux server.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use beadmux_core::{AgentSession, Paths, SessionStore};
use chrono::Utc;
use serde_json::json;

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
const ROOT: &str = "bdm-root-project";
const HELPER: &str = "bdm-root-project-2";
const WORKER: &str = "bdm-t-6";
const SOCKET: &str = "bdm-test-caller";

const FAKE_BD: &str = r#"#!/bin/sh
case "$1" in
  where) echo '{"path": "@BASE@/project/.beads", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  list) echo '[]' ;;
  *) echo "$*" >> '@BASE@/writes'; echo '[]' ;;
esac
"#;

/// Gives the panes of the file `panes`, only on the socket [`SOCKET`]. Without
/// the file, no server runs. With the file `broken`, tmux does not work.
const FAKE_TMUX: &str = r#"#!/bin/sh
if [ -f '@BASE@/broken' ]; then echo 'tmux is broken' >&2; exit 1; fi
if [ "$1" = "-V" ]; then echo 'tmux 3.5a'; exit 0; fi
if [ "$2" != bdm-test-caller ] || [ ! -f '@BASE@/panes' ]; then echo 'no server running on /nowhere' >&2; exit 1; fi
case "$*" in *list-panes*) cat '@BASE@/panes' ;; esac
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    /// A project with the records of a project session, its helper session
    /// and a bead agent. No agent runs.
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
        beadmux_testutil::fake_bwrap(&fx.base.join("bin"));
        // Never the real agent CLI.
        let config = "[agents.claude]\ncommand = \"/nowhere/claude\"\n\
                      [routing.profiles]\n\
                      deep = { agent = \"claude\", model = \"a\", effort = \"high\" }\n";
        std::fs::write(fx.base.join("config/config.toml"), config).expect("config");
        for (name, bead, owner) in [
            (ROOT, "", None),
            (HELPER, "", Some(ROOT)),
            (WORKER, "t-6", None),
        ] {
            let session: AgentSession = serde_json::from_value(json!({
                "name": name, "bead_id": bead, "agent": "claude", "agent_session_id": null,
                "workdir": fx.base.join("project"), "created_at": Utc::now(), "owner": owner,
            }))
            .expect("session record");
            SessionStore::for_workspace(&fx.paths(), &fx.workspace())
                .update(|all| all.push(session))
                .expect("session store");
        }
        fx
    }

    fn paths(&self) -> Paths {
        Paths::new(self.base.join("config"), self.base.join("data"))
    }

    fn workspace(&self) -> PathBuf {
        self.base.join("project/.beads")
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

    fn run(&self, caller: Option<&str>, args: &[&str]) -> Output {
        let bd = self.base.join("bin/bd").display().to_string();
        let mut command = self.command(caller);
        command.args(["--bd", &bd, "--socket", SOCKET]).args(args);
        command.output().expect("run bdm")
    }

    /// `bdm` in the project, without `--bd` and `--socket`.
    fn command(&self, caller: Option<&str>) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        let mut command = Command::new(BDM);
        command
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .arg("-C")
            .arg(self.base.join("project"))
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env_remove("BEADS_DIR")
            .env_remove("BDM_SESSION")
            .env_remove("BDM_SOCKET")
            .env_remove("BDM_BD")
            .env_remove("TMUX")
            .stdin(Stdio::null());
        if let Some(caller) = caller {
            command.env("BDM_SESSION", caller);
        }
        command
    }

    /// The stderr of a command that must fail and not write with `bd`.
    fn fails(&self, caller: Option<&str>, args: &[&str]) -> String {
        let output = self.run(caller, args);
        let err = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(!self.base.join("writes").exists(), "{args:?} wrote: {err}");
        err
    }

    fn refused(&self, caller: Option<&str>, args: &[&str], expected: &str) {
        let err = self.fails(caller, args);
        assert!(err.contains(expected), "{caller:?} {args:?}: {err}");
    }
}

/// The commands that a helper session cannot run.
fn helper_commands(prompt: &str) -> Vec<Vec<&str>> {
    vec![
        vec!["start", "t-1"],
        vec!["start", "t-1", "--profile", "deep"],
        vec!["start", "--project", "--another"],
        vec!["review", "7"],
        vec!["send", WORKER, "--file", prompt],
        vec!["stop", WORKER],
        vec!["resume", WORKER],
        vec!["remove", WORKER, "--yes"],
        vec!["pull-root", "--timeout", "1"],
        vec!["set", "t-1", "--path", "src"],
    ]
}

const DECISIONS: [&[&str]; 5] = [
    &["decisions", "answer", "t-1", "--text", "yes"],
    &["decisions", "defer", "t-1"],
    &["decisions", "resume", "t-1"],
    &["decisions", "reject", "t-1", "--reason", "no"],
    &["decisions", "take-over", "t-1"],
];

#[test]
fn a_helper_session_that_changes_bdm_session_stays_a_helper_session() {
    let fx = Fixture::new();
    let prompt = fx.base.join("prompt.md");
    std::fs::write(&prompt, "Go on.\n").expect("prompt file");
    let prompt = prompt.display().to_string();
    fx.enter_pane(HELPER, "");
    let expected = format!("the agent session {HELPER} is a helper session of {ROOT}");
    for caller in [None, Some(ROOT), Some("bdm-nope")] {
        for args in helper_commands(&prompt) {
            fx.refused(caller, &args, &expected);
        }
    }
}

#[test]
fn an_agent_that_removes_bdm_session_does_no_task_of_the_operator() {
    let fx = Fixture::new();
    fx.enter_pane(WORKER, "t-6");
    for args in DECISIONS {
        let expected = format!("does not run in the agent session {WORKER}");
        fx.refused(None, args, &expected);
    }
    let unlock = ["start", "--project", "--unlock"];
    let resume = ["resume", ROOT, "--unlock"];
    let expected = format!("the agent session {WORKER} runs this command");
    fx.refused(None, &resume, &expected);
    // The caller check of a start comes before the check of the agent CLI.
    fx.enter_pane(HELPER, "");
    fx.refused(None, &unlock, "is a helper session of");
}

/// Only the operator approves the profiles of a routed run.
#[test]
fn an_agent_that_changes_bdm_session_starts_no_routed_run() {
    let fx = Fixture::new();
    fx.enter_pane(WORKER, "t-6");
    let start = ["delegate", "implement", "--bead", "t-1", "--route-workers"];
    let start = [&start[..], &["--yes"]].concat();
    let expected = format!(
        "only the operator can start a delegated run. This command runs in the agent session {WORKER}"
    );
    for caller in [None, Some(ROOT), Some("bdm-nope")] {
        fx.refused(caller, &start, &expected);
    }
}

#[test]
fn an_agent_that_removes_bdm_session_accepts_no_path() {
    let fx = Fixture::new();
    let project = fx.base.join("project");
    let tree = fx.base.join("tree");
    let git = |dir: &PathBuf, args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(dir);
        command.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
        let output = command.args(args).output().expect("run git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let path = tree.display().to_string();
    git(
        &project,
        &["worktree", "add", "-q", "-b", "bead/t-6", &path],
    );
    std::fs::write(tree.join("outside.txt"), "x").expect("change");
    SessionStore::for_workspace(&fx.paths(), &fx.workspace())
        .update(|all| {
            let record = all.iter_mut().find(|record| record.name == WORKER);
            let record = record.expect("the worker");
            let mut value = serde_json::to_value(&*record).expect("record");
            value["worktree"] = json!({"path": tree, "branch": "bead/t-6"});
            value["paths"] = json!({"expected": ["src"]});
            *record = serde_json::from_value(value).expect("record");
        })
        .expect("session store");
    let accept = ["paths", WORKER, "--accept"];
    fx.refused(None, &accept, "--accept needs a terminal");
    fx.enter_pane(ROOT, "");
    let expected = format!("the agent session {ROOT} cannot accept a change");
    fx.refused(None, &accept, &expected);
    // The report only reads.
    assert!(fx.run(None, &["paths", WORKER]).status.success());
}

/// An agent of a different project names this project with `-C`.
#[test]
fn an_agent_of_a_different_project_is_not_the_operator() {
    let fx = Fixture::new();
    fx.enter_pane("bdm-other-1", "other-1");
    let panes = std::fs::read_to_string(fx.base.join("panes")).expect("panes");
    let own = fx.workspace().display().to_string();
    let panes = panes.replace(&own, "/other/.beads");
    std::fs::write(fx.base.join("panes"), panes).expect("panes");
    for args in DECISIONS {
        fx.refused(None, args, "does not run in the agent session bdm-other-1");
    }
    let resume = ["resume", ROOT, "--unlock"];
    fx.refused(
        None,
        &resume,
        "the agent session bdm-other-1 runs this command",
    );
}

#[test]
fn a_change_stops_when_bdm_cannot_look_for_the_agent_pane() {
    let fx = Fixture::new();
    std::fs::write(fx.base.join("broken"), "").expect("broken");
    let reason = "cannot find the caller of this command: tmux does not work";
    for args in DECISIONS {
        fx.refused(None, args, reason);
    }
    fx.refused(None, &["set", "t-1", "--path", "src"], reason);
    // A command that only reads continues.
    let output = fx.run(None, &["decisions", "list"]);
    assert!(output.status.success(), "{output:?}");
    // No bead, but no refusal of the caller.
    fx.refused(None, &["set", "t-1"], "t-1");
}

#[test]
fn the_operator_passes_the_caller_checks() {
    let fx = Fixture::new();
    let prompt = fx.base.join("prompt.md");
    std::fs::write(&prompt, "Go on.\n").expect("prompt file");
    let prompt = prompt.display().to_string();
    // A terminal of bdm has no project, so its shell is of the operator.
    let terminal = || {
        fx.enter_pane("bdm-term-1", "");
        let panes = std::fs::read_to_string(fx.base.join("panes")).expect("panes");
        let own = fx.workspace().display().to_string();
        std::fs::write(fx.base.join("panes"), panes.replace(&own, "")).expect("panes");
    };
    for in_terminal in [false, true] {
        if in_terminal {
            terminal();
        }
        for args in helper_commands(&prompt)
            .into_iter()
            .chain(DECISIONS.map(<[&str]>::to_vec))
        {
            let output = fx.run(None, &args);
            let err = String::from_utf8_lossy(&output.stderr);
            for refusal in ["helper session", "the agent session bdm-term", "the caller"] {
                assert!(!err.contains(refusal), "{args:?}: {err}");
            }
        }
    }
}

/// The stderr of `bdm <options> stop` in the pane of the helper session, with
/// `vars` from the `bdm` that started the agent.
fn stop_from_helper(fx: &Fixture, vars: &[(&str, &str)], options: &[&str]) -> String {
    fx.enter_pane(HELPER, "");
    let mut command = fx.command(None);
    command.envs(vars.iter().copied()).args(options);
    let output = command.args(["stop", WORKER]).output().expect("run bdm");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The TUI got `--socket`. Its agent runs `bdm` without the option.
#[test]
fn an_agent_command_uses_the_socket_of_its_bdm() {
    let fx = Fixture::new();
    let refusal = "is a helper session of";
    let err = stop_from_helper(&fx, &[("BDM_SOCKET", SOCKET)], &[]);
    assert!(err.contains(refusal), "{err}");
    // The option comes before the variable.
    let nowhere = "bdm-test-nowhere";
    let err = stop_from_helper(&fx, &[("BDM_SOCKET", nowhere)], &["--socket", SOCKET]);
    assert!(err.contains(refusal), "{err}");
    let err = stop_from_helper(&fx, &[("BDM_SOCKET", SOCKET)], &["--socket", nowhere]);
    assert!(!err.contains(refusal), "{err}");
}

#[test]
fn an_agent_command_uses_the_bd_of_its_bdm() {
    let fx = Fixture::new();
    let (real, broken) = (fx.base.join("real-bd"), fx.base.join("bin/bd"));
    std::fs::rename(&broken, &real).expect("move bd");
    beadmux_testutil::write_executable(&broken, "#!/bin/sh\nexit 1\n");
    let real = real.display().to_string();
    let socket = ["--socket", SOCKET];
    let err = stop_from_helper(&fx, &[("BDM_BD", &real)], &socket);
    assert!(err.contains("is a helper session of"), "{err}");
    // An empty value counts as not set, and the option comes first.
    let err = stop_from_helper(&fx, &[("BDM_BD", "")], &socket);
    assert!(err.contains("cannot find a beads workspace"), "{err}");
    let broken = broken.display().to_string();
    let options = ["--socket", SOCKET, "--bd", &broken];
    let err = stop_from_helper(&fx, &[("BDM_BD", &real)], &options);
    assert!(err.contains("cannot find a beads workspace"), "{err}");
}
