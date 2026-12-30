//! Tests of the usage counts of the commands (ARCHITECTURE 8.34) with the
//! real binary on a pseudoterminal, a fake `bd`, a fake agent and a fake
//! `tmux`. No test starts a tmux server.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use beadmux_core::Paths;
use beadmux_core::delegate::SessionIdentity;
use beadmux_core::queue::{Adder, QueueStore};
use beadmux_core::usage::Feature;
use chrono::{NaiveDate, Utc};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use serde_json::Value;

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
/// The limit for an event that comes at once on a free machine.
const LIMIT: Duration = Duration::from_secs(60);

/// Knows each bead that starts with `t-`. The bead `t-3` is ready.
const FAKE_BD: &str = r#"#!/bin/sh
bead() {
  printf '{"id": "%s", "title": "Secret title", "status": "open", "priority": 2, "issue_type": "task", "created_at": "2026-12-04T11:03:30Z", "updated_at": "2026-12-04T11:03:30Z"}' "$1"
}
case "$1" in
  where) echo '{"path": "@BASE@/project/.beads", "prefix": "t"}' ;;
  version) echo '{"version": "1.0.5"}' ;;
  show) printf '['; bead "$4"; echo ']' ;;
  ready) printf '['; bead t-3; echo ']' ;;
  list)
    ids='t-1,t-2,t-3'
    for arg in "$@"; do case "$arg" in --id=*) ids="${arg#--id=}" ;; esac; done
    sep=''
    printf '['
    IFS=','
    for id in $ids; do printf '%s' "$sep"; bead "$id"; sep=','; done
    echo ']'
    ;;
  update) echo '[]' ;;
  *) echo "fake bd: unknown command $1" >&2; exit 1 ;;
esac
"#;

const FAKE_AGENT: &str = "#!/bin/sh\necho '9.9.9 (Fake Agent)'\n";

/// What a command gave on a terminal.
struct Shown {
    code: Option<i32>,
    text: String,
}

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    /// A project in a git repository. `usage` is the value of
    /// `usage.enabled`.
    fn new(usage: bool) -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        for name in ["project/.beads", "config", "bin"] {
            std::fs::create_dir_all(base.join(name)).expect("directory");
        }
        let bin = base.join("bin");
        let bd = FAKE_BD.replace("@BASE@", &base.display().to_string());
        beadmux_testutil::write_executable(bin.join("bd"), &bd);
        beadmux_testutil::write_executable(bin.join("agent"), FAKE_AGENT);
        beadmux_testutil::fake_tmux(&bin);
        beadmux_testutil::fake_bwrap(&bin);
        let agent = bin.join("agent").display().to_string();
        let config = format!(
            "[usage]\nenabled = {usage}\n[agents.claude]\ncommand = \"{agent}\"\n\
             [queue]\nneed_mib = 0\n[heavy]\nneed_mib = 0\nreserve_mib = 0\n"
        );
        std::fs::write(base.join("config/config.toml"), config).expect("config");
        let user = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let commit = ["commit", "-q", "--allow-empty", "-m", "init"];
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[&user[..], &commit].concat(),
        ] {
            let mut git = Command::new("git");
            let status = git.arg("-C").arg(base.join("project")).args(args).status();
            assert!(status.expect("run git").success());
        }
        Self { _dir: dir, base }
    }

    fn command(&self, args: &[&str]) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.base.join("bin")];
        paths.extend(std::env::split_paths(&path));
        let mut command = Command::new(BDM);
        command
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .arg("--bd")
            .arg(self.base.join("bin/bd"))
            .args(["--no-sandbox", "--socket", "bdm-test-usage", "-C"])
            .arg(self.base.join("project"))
            .args(args)
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env("HOME", self.base.join("home"));
        for name in [
            "BDM_SESSION",
            "BDM_LOG",
            "BEADS_DIR",
            "TMUX",
            "BDM_HEAVY_SLOT",
        ] {
            command.env_remove(name);
        }
        command
    }

    /// Runs a command of the operator on a new terminal. `answer` goes to the
    /// terminal at the start.
    fn typed(&self, args: &[&str], answer: &str) -> Shown {
        on_terminal(self.command(args), answer)
    }

    /// As [`Fixture::typed`], for a command that must succeed.
    fn ok(&self, args: &[&str]) -> String {
        let shown = self.typed(args, "");
        assert_eq!(shown.code, Some(0), "{args:?}: {}", shown.text);
        shown.text
    }

    fn usage_dir(&self) -> PathBuf {
        self.base.join("data/usage")
    }

    /// The text of the usage file.
    fn file(&self) -> Option<String> {
        std::fs::read_to_string(self.usage_dir().join("usage.json")).ok()
    }

    /// The features with a use, for all days.
    fn uses(&self) -> BTreeMap<String, u64> {
        let text = self.file().expect("a usage file");
        let data: Value = serde_json::from_str(&text).expect("JSON");
        let mut uses = BTreeMap::new();
        for (_, day) in data["days"].as_object().expect("days") {
            for (id, count) in day.as_object().expect("features") {
                let count = count.as_u64().expect("a number");
                if count > 0 {
                    *uses.entry(id.clone()).or_default() += count;
                }
            }
        }
        uses
    }

    /// Runs `args` with `answer`, and gives the new uses.
    fn new_uses(&self, args: &[&str], answer: &str) -> Vec<(String, u64)> {
        let before = self.file().map(|_| self.uses()).unwrap_or_default();
        self.typed(args, answer);
        let new = |(id, count): (String, u64)| {
            let count = count - before.get(&id).copied().unwrap_or_default();
            (count > 0).then_some((id, count))
        };
        self.uses().into_iter().filter_map(new).collect()
    }

    /// Fails when `args` with `answer` does not add one use of each of `ids`
    /// and nothing else.
    fn counts(&self, args: &[&str], answer: &str, ids: &[&str]) {
        let expected: Vec<_> = ids.iter().map(|id| ((*id).to_owned(), 1)).collect();
        assert_eq!(self.new_uses(args, answer), expected, "{args:?}");
    }
}

/// A new pseudoterminal: the side of the test, and the side of the program.
fn terminal() -> (File, File) {
    let main = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("open a terminal");
    grantpt(&main).expect("grant the terminal");
    unlockpt(&main).expect("unlock the terminal");
    let name = ptsname(&main, Vec::new()).expect("the name of the terminal");
    let program = File::options()
        .read(true)
        .write(true)
        .open(name.to_str().expect("UTF-8"))
        .expect("open the terminal");
    (File::from(main), program)
}

fn stdio(terminal: &File) -> Stdio {
    Stdio::from(terminal.try_clone().expect("copy the descriptor"))
}

fn on_terminal(mut command: Command, answer: &str) -> Shown {
    let (mut main, program) = terminal();
    main.write_all(answer.as_bytes()).expect("answer");
    let mut child = command
        .stdin(stdio(&program))
        .stdout(stdio(&program))
        .stderr(stdio(&program))
        .spawn()
        .expect("run bdm");
    // The command keeps the descriptors of the terminal.
    drop((command, program));
    let mut bytes = Vec::new();
    // On Linux, the end is an error: no program has the terminal.
    let _ = main.read_to_end(&mut bytes);
    let status = child.wait().expect("wait for bdm");
    Shown {
        code: status.code(),
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let begin = Instant::now();
    while !done() {
        assert!(begin.elapsed() < LIMIT, "not in time: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_command_at_a_terminal_counts_after_its_success_and_the_counts_stay() {
    let fx = Fixture::new(true);
    fx.ok(&["resources"]);
    fx.ok(&["resources", "--json"]);
    fx.ok(&["ls"]);
    fx.ok(&["slots"]);
    fx.ok(&["history", "status"]);
    // A failed command of the operator measures the day and has no use.
    fx.counts(&["result", "t-1"], "", &[]);
    fx.counts(&["history", "list"], "", &[]);
    fx.counts(&["queue", "move", "t-1", "2"], "", &[]);
    fx.counts(&["set", "t-1"], "", &[]);
    fx.counts(&["set", "t-1", "--no-paths"], "", &["bead.promotion"]);
    fx.counts(&["queue", "add", "t-1"], "", &["queue.add"]);
    fx.counts(&["queue", "rm", "t-1"], "", &["queue.remove"]);
    fx.counts(&["queue", "pause"], "", &["queue.pause"]);
    fx.counts(&["queue", "pause"], "", &[]);
    fx.counts(&["queue", "resume"], "", &["queue.resume"]);
    fx.counts(&["doctor"], "", &["machine.doctor"]);
    let uses = fx.uses();
    assert_eq!(uses["machine.resources"], 2);
    assert_eq!(uses["session.list"], 1);
    assert_eq!(uses["machine.slots"], 1);
    assert_eq!(uses["history.status"], 1);
}

#[test]
fn the_agent_commands_count_as_the_same_actions_of_the_tui() {
    let fx = Fixture::new(true);
    fx.counts(
        &["start", "t-1", "--no-worktree"],
        "",
        &["agent.start-in-root"],
    );
    fx.counts(&["start", "t-2", "--worktree"], "", &["agent.start"]);
    fx.counts(
        &["start", "--next", "--no-worktree"],
        "",
        &["agent.start-next"],
    );
    fx.counts(
        &["start", "--project", "--unlock"],
        "",
        &["agent.start-project", "session.unlock"],
    );
    // A second start on the bead is an error.
    fx.counts(&["start", "t-1", "--no-worktree"], "", &[]);
    fx.counts(&["attach", "bdm-t-1"], "", &["session.attach"]);
    fx.counts(&["paths", "bdm-t-2"], "", &[]);

    // Without its pane, the project session is exited.
    let project = "bdm-root-project";
    fx.counts(&["stop", project], "", &["session.stop"]);
    let end = || std::fs::remove_file(fx.base.join(format!("bin/{project}.pane"))).expect("end");
    end();
    fx.counts(
        &["resume", project, "--unlock"],
        "",
        &["session.resume", "session.unlock"],
    );
    end();
    fx.counts(&["resume", project], "", &["session.resume"]);

    let exited = |name: &str| {
        std::fs::write(fx.base.join(format!("bin/{name}.dead")), "1").expect("exit");
    };
    exited("bdm-t-1");
    exited("bdm-t-2");
    fx.counts(&["wait", "bdm-t-1"], "", &["session.wait"]);
    fx.counts(&["stop", "bdm-t-1"], "", &[]);
    fx.counts(&["remove", "bdm-t-1"], "n\n", &[]);
    fx.counts(&["remove", "bdm-t-1"], "y\n", &["session.remove"]);
    fx.counts(&["rm", "--yes", "bdm-t-2"], "", &["session.remove"]);

    // The file has only days, ids and counts: no argument, name or path.
    let text = fx.file().expect("a usage file");
    let data: Value = serde_json::from_str(&text).expect("JSON");
    let data = data.as_object().expect("object");
    assert_eq!(data.keys().collect::<Vec<_>>(), ["days", "version"]);
    let ids: Vec<&str> = Feature::ALL.iter().map(|feature| feature.id()).collect();
    for (day, counts) in data["days"].as_object().expect("days") {
        assert!(day.parse::<NaiveDate>().is_ok(), "{day}");
        for (id, count) in counts.as_object().expect("features") {
            assert!(
                ids.contains(&id.as_str()) && count.is_u64(),
                "{id}: {count}"
            );
        }
    }
}

#[test]
fn a_delegated_run_counts_after_the_confirmation() {
    let fx = Fixture::new(true);
    let plan = ["delegate", "plan", "--bead", "t-1"];
    fx.counts(&["delegate", "status"], "", &[]);
    fx.counts(&plan, "n\n", &[]);
    fx.counts(&plan, "y\n", &["delegate.plan"]);
    // A second run is an error.
    fx.counts(&plan, "y\n", &[]);
    fx.counts(&["delegate", "status"], "", &["delegate.show"]);
    fx.counts(&["delegate", "pause"], "", &["delegate.pause"]);
    fx.counts(&["delegate", "resume"], "", &["delegate.resume"]);
    // The end of the run also prints its status. This is no second use.
    fx.counts(&["delegate", "handoff"], "", &["delegate.handoff"]);
    fx.counts(&["delegate", "recover"], "", &[]);
}

#[test]
fn an_attach_counts_while_it_runs() {
    let fx = Fixture::new(true);
    fx.ok(&["start", "t-1", "--no-worktree"]);
    // A `tmux attach` that runs until the test makes the file `detach`.
    let bin = fx.base.join("bin");
    std::fs::rename(bin.join("tmux"), bin.join("tmux-fake")).expect("rename");
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in *attach-session*) while [ ! -e '{0}/detach' ]; do sleep 0.05; done; \
         exit 1 ;; esac\nexec '{0}/tmux-fake' \"$@\"\n",
        bin.display()
    );
    beadmux_testutil::write_executable(bin.join("tmux"), &script);
    let attach = fx.command(&["attach", "bdm-t-1"]);
    let running = std::thread::spawn(move || on_terminal(attach, ""));
    wait_until("the use of the attach", || {
        fx.uses().contains_key("session.attach")
    });
    std::fs::write(bin.join("detach"), "").expect("detach");
    let shown = running.join().expect("no panic");
    assert_eq!(shown.code, Some(1), "{}", shown.text);
    assert_eq!(fx.uses()["session.attach"], 1);
    // An attach that fails at once has no use.
    fx.counts(&["attach", "bdm-t-1"], "", &[]);
}

#[test]
fn one_approval_of_some_beads_is_one_use() {
    let fx = Fixture::new(true);
    let paths = Paths::new(fx.base.join("config"), fx.base.join("data"));
    let store = QueueStore::for_workspace(&paths, &fx.base.join("project/.beads"));
    for id in ["t-1", "t-2"] {
        let adder = Adder::Session(SessionIdentity {
            name: "bdm-root-project".to_owned(),
            started_at: Some(Utc::now()),
            resume_id: None,
        });
        store.add(adder, id, None, None, Utc::now()).expect("add");
    }
    // The bead t-3 is not in the queue, so the exit status is 1.
    let args = ["queue", "approve", "t-1", "t-2", "t-3"];
    fx.counts(&args, "", &["queue.approve"]);
    assert_eq!(fx.typed(&args, "").code, Some(1));
    assert_eq!(fx.uses()["queue.approve"], 1, "no approval, no use");
}

#[test]
fn a_heavy_command_counts_when_it_runs() {
    let fx = Fixture::new(true);
    let args = ["heavy", "--", "sh", "-c", "exit 3"];
    assert_eq!(fx.typed(&args, "").code, Some(3));
    assert_eq!(fx.uses()["machine.heavy"], 1);
    fx.counts(&["heavy", "--", "/nowhere/secret-program"], "", &[]);
    assert!(!fx.file().expect("a usage file").contains("secret"));
}

#[test]
fn a_program_an_agent_and_a_probe_never_count_and_make_no_file() {
    let fx = Fixture::new(true);
    for args in [
        &["ls", "--json"][..],
        &["resources"],
        &["heavy", "--", "true"],
    ] {
        // As `bdm-bridge` runs it: no input, and pipes.
        let mut probe = fx.command(args);
        probe.stdin(Stdio::null());
        for _ in 0..3 {
            let output = probe.output().expect("run bdm");
            assert!(output.status.success(), "{output:?}");
        }
        // One stream that is not a terminal is sufficient.
        for other in 0..3 {
            let (_main, program) = terminal();
            let stream = |number: usize| match number == other {
                true => Stdio::null(),
                false => stdio(&program),
            };
            let status = fx
                .command(args)
                .stdin(stream(0))
                .stdout(stream(1))
                .stderr(stream(2))
                .status()
                .expect("run bdm");
            assert!(status.success(), "{args:?} {other}");
        }
        let mut agent = fx.command(args);
        agent.env("BDM_SESSION", "bdm-t-1");
        let shown = on_terminal(agent, "");
        assert_eq!(shown.code, Some(0), "{}", shown.text);
    }
    // Internal commands, and a wrong command line.
    let mut hook = Command::new(BDM);
    hook.args(["hook", "--event", "Stop"])
        .env("BDM_CONFIG_DIR", fx.base.join("config"))
        .env("BDM_DATA_DIR", fx.base.join("data"))
        .env_remove("BDM_SESSION");
    on_terminal(hook, "\u{4}");
    fx.typed(&["agent-exec", "--plan", "/nowhere"], "");
    fx.typed(&["run-checks"], "");
    assert_eq!(fx.typed(&["ls", "--nothing"], "").code, Some(2));
    assert!(!fx.usage_dir().exists());
}

#[test]
fn the_counts_change_no_output_and_no_exit_status() {
    let (on, off) = (Fixture::new(true), Fixture::new(false));
    // A save cannot work: the directory is a file.
    let broken = Fixture::new(true);
    std::fs::create_dir_all(broken.base.join("data")).expect("data directory");
    std::fs::write(broken.usage_dir(), "").expect("file");
    // A save does not end: the read of a pipe waits for a writer.
    let slow = Fixture::new(true);
    std::fs::create_dir_all(slow.usage_dir()).expect("usage directory");
    let pipe = slow.usage_dir().join("usage.json");
    let made = Command::new("mkfifo").arg(&pipe).status();
    assert!(made.expect("mkfifo").success());

    for args in [
        &["ls"][..],
        &["ls", "--json"],
        &["queue", "list", "--json"],
        &["queue", "remove", "t-9"],
        &["history", "list"],
        &["heavy", "--", "sh", "-c", "echo out; exit 4"],
    ] {
        let run = |fx: &Fixture| {
            let shown = fx.typed(args, "");
            let base = fx.base.display().to_string();
            let text = shown.text.replace(&base, "BASE");
            (shown.code, text)
        };
        let expected = run(&off);
        for fx in [&on, &broken, &slow] {
            assert_eq!(run(fx), expected, "{args:?}");
        }
    }
    assert!(!off.usage_dir().exists());
    assert_eq!(on.uses()["session.list"], 2);
}
