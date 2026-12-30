//! Tests of the usage counts of the commands (ARCHITECTURE 8.34) with the
//! real binary on a pseudoterminal, a fake `bd`, a fake agent and a fake
//! `tmux`. No test starts a tmux server.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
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

    /// Runs `args` with `answer`. Fails when this does not add one use of each
    /// of `ids` and nothing else.
    fn counts(&self, args: &[&str], answer: &str, ids: &[&str]) -> Shown {
        let before = self.file().map(|_| self.uses()).unwrap_or_default();
        let shown = self.typed(args, answer);
        let new = |(id, count): (String, u64)| {
            let count = count - before.get(&id).copied().unwrap_or_default();
            (count > 0).then_some((id, count))
        };
        let after = self.file().map(|_| self.uses()).unwrap_or_default();
        let uses: Vec<_> = after.into_iter().filter_map(new).collect();
        let expected: Vec<_> = ids.iter().map(|id| ((*id).to_owned(), 1)).collect();
        assert_eq!(
            uses, expected,
            "{args:?}, exit status {:?}, output:\n{}",
            shown.code, shown.text
        );
        shown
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
    assert!(in_time(done), "not in time: {what}");
}

/// Waits for `done`. `false`: it did not come in [`LIMIT`].
fn in_time(done: impl Fn() -> bool) -> bool {
    let begin = Instant::now();
    while !done() {
        if begin.elapsed() >= LIMIT {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn a_command_at_a_terminal_counts_after_its_success_and_the_counts_stay() {
    let fx = Fixture::new(true);
    fx.counts(&["resources"], "", &["machine.resources"]);
    fx.counts(&["resources", "--json"], "", &["machine.resources"]);
    fx.counts(&["beads"], "", &["bead.counts"]);
    fx.counts(&["ls"], "", &["session.list"]);
    fx.counts(&["slots"], "", &["machine.slots"]);
    fx.counts(&["history", "status"], "", &["history.status"]);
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
    // The counts of the first commands are still there.
    let uses = fx.uses();
    assert_eq!(uses.get("machine.resources"), Some(&2), "{uses:?}");
    assert_eq!(uses.get("history.status"), Some(&1), "{uses:?}");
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

/// The limits, the recommendation, and the starts with profiles. No agent of
/// the machine runs: each command is the fake agent, and `--cached` asks no
/// provider.
#[test]
fn the_capacity_and_the_profiles_count_after_a_success() {
    let fx = Fixture::new(true);
    let config = fx.base.join("config/config.toml");
    let mut text = std::fs::read_to_string(&config).expect("config");
    let agent = fx.base.join("bin/agent").display().to_string();
    text.push_str(&format!(
        "[agents.codex]\ncommand = \"{agent}\"\n\
         [routing.profiles]\n\
         deep = {{ agent = \"claude\", model = \"model-a\", effort = \"high\" }}\n\
         [routing.preferred]\nfix = [\"deep\"]\n"
    ));
    std::fs::write(&config, text).expect("config");

    fx.counts(&["capacity", "--cached"], "", &["machine.capacity"]);
    let recommend = ["recommend", "--cached", "--complexity", "routine", "--type"];
    let with = |more: &[&'static str]| [&recommend[..], more].concat();
    // Without a value of the limits, the answer is a hold.
    fx.counts(&with(&["fix"]), "", &["routing.recommend"]);
    fx.counts(&with(&["fix", "--profile", "nope"]), "", &[]);

    let start = ["start", "t-1", "--no-worktree", "--profile"];
    fx.counts(&[&start[..], &["nope"]].concat(), "", &[]);
    fx.counts(
        &[&start[..], &["deep"]].concat(),
        "",
        &["agent.start-in-root", "agent.start-profile"],
    );
    fx.counts(
        &["start", "--project", "--profile", "deep"],
        "",
        &["agent.start-profile", "agent.start-project"],
    );

    let run = ["delegate", "implement", "--bead", "t-2", "--route-workers"];
    fx.counts(&run, "n\n", &[]);
    fx.counts(
        &run,
        "y\n",
        &["delegate.implement", "delegate.route-workers"],
    );
    // A second run is an error.
    fx.counts(&run, "y\n", &[]);

    // The status line of Claude Code never counts, also at a terminal.
    let before = fx.file();
    fx.typed(&["status-line"], "{}\n\u{4}");
    assert_eq!(fx.file(), before);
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
    let uses = || fx.uses().get("session.attach").copied();
    let counted = in_time(|| uses().is_some());
    std::fs::write(bin.join("detach"), "").expect("detach");
    let shown = running.join().expect("no panic");
    let (code, text) = (shown.code, shown.text);
    assert!(counted, "no use, exit status {code:?}, output:\n{text}");
    assert_eq!(code, Some(1), "{text}");
    assert_eq!(uses(), Some(1), "{text}");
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
    // No approval, no use.
    assert_eq!(fx.counts(&args, "", &[]).code, Some(1));
}

#[test]
fn a_heavy_command_counts_when_it_runs() {
    let fx = Fixture::new(true);
    let args = ["heavy", "--", "sh", "-c", "exit 3"];
    assert_eq!(fx.counts(&args, "", &["machine.heavy"]).code, Some(3));
    fx.counts(&["heavy", "--", "/nowhere/secret-program"], "", &[]);
    assert!(!fx.file().expect("a usage file").contains("secret"));
}

#[test]
fn a_program_an_agent_and_a_probe_never_count_and_make_no_file() {
    let fx = Fixture::new(true);
    for args in [
        &["ls", "--json"][..],
        &["beads", "--json"],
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
    let uses = on.uses();
    assert_eq!(uses.get("session.list"), Some(&2), "{uses:?}");
}

/// The TUI on its own terminal. The end of the test stops it.
struct Tui {
    child: Child,
    terminal: File,
    shown: Arc<Mutex<Vec<u8>>>,
}

impl Tui {
    fn open(fx: &Fixture) -> Self {
        let (main, program) = terminal();
        let mut size = Command::new("stty");
        size.args(["rows", "40", "cols", "120"]);
        let status = size.stdin(stdio(&program)).status().expect("run stty");
        assert!(status.success());
        let mut command = fx.command(&[]);
        command
            .env("TERM", "xterm-256color")
            .stdin(stdio(&program))
            .stdout(stdio(&program))
            .stderr(stdio(&program));
        let child = command.spawn().expect("run the TUI");
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (mut reader, copy) = (main.try_clone().expect("copy"), Arc::clone(&shown));
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(size @ 1..) = reader.read(&mut buffer) {
                copy.lock().expect("lock").extend(&buffer[..size]);
            }
        });
        let tui = Self {
            child,
            terminal: main,
            shown,
        };
        wait_until("the first draw", || tui.shows("beads"));
        tui
    }

    fn shows(&self, text: &str) -> bool {
        let shown = self.shown.lock().expect("lock");
        String::from_utf8_lossy(&shown).contains(text)
    }

    fn press(&mut self, key: &str) {
        self.terminal.write_all(key.as_bytes()).expect("a key");
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `args` as a program runs them: no input, and pipes.
fn piped(mut command: Command) -> Output {
    command.stdin(Stdio::null()).output().expect("run bdm")
}

/// The report in a pipe, which is permitted.
fn report(fx: &Fixture, args: &[&str]) -> String {
    let output = piped(fx.command(&[&["usage"], args].concat()));
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).expect("UTF-8")
}

/// The columns of the feature `name` in the report.
fn cells<'a>(report: &'a str, name: &str) -> Vec<&'a str> {
    let rows = report.lines().filter(|line| line.starts_with(name));
    let rows: Vec<&str> = rows.collect();
    assert_eq!(rows.len(), 1, "one row for `{name}`: {report}");
    let cells = rows[0].split("  ").map(str::trim);
    cells.filter(|cell| !cell.is_empty()).collect()
}

#[test]
fn a_key_of_the_tui_and_a_command_are_in_one_row_of_the_report() {
    let fx = Fixture::new(true);
    let mut tui = Tui::open(&fx);
    tui.press("i");
    wait_until("the use of the key", || {
        fx.file().is_some() && fx.uses().contains_key("decisions.open")
    });
    let inbox = "Open the decision inbox";
    assert_eq!(cells(&report(&fx, &[]), inbox)[1..3], ["1 of 1 day", "1"]);
    fx.counts(&["decisions"], "", &["decisions.open"]);
    let both = report(&fx, &[]);
    assert_eq!(cells(&both, inbox)[1..3], ["1 of 1 day", "2"]);
    assert!(!report(&fx, &["--unused"]).contains(inbox));

    // The background of the open TUI, a probe, an agent, a hook, an automatic
    // command and the report itself change nothing.
    let before = fx.file();
    for args in [&["ls", "--json"][..], &["decisions"], &["resources"]] {
        assert!(piped(fx.command(args)).status.success(), "{args:?}");
        let mut agent = fx.command(args);
        agent.env("BDM_SESSION", "bdm-t-1");
        assert_eq!(on_terminal(agent, "").code, Some(0), "{args:?}");
    }
    let mut hook = Command::new(BDM);
    hook.args(["hook", "--event", "Stop"])
        .env("BDM_CONFIG_DIR", fx.base.join("config"))
        .env("BDM_DATA_DIR", fx.base.join("data"))
        .env("BDM_SESSION", "bdm-t-1");
    piped(hook);
    fx.typed(&["usage"], "");
    fx.typed(&["usage", "--unused"], "");
    assert_eq!(fx.file(), before);
    drop(tui);
    assert_eq!(report(&fx, &[]), both);
}

/// The files below `dir` with their content.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(dir).expect("directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            all.extend(files(&path));
            all.insert(path, Vec::new());
        } else {
            let content = std::fs::read(&path).expect("file");
            all.insert(path, content);
        }
    }
    all
}

#[test]
fn the_report_needs_no_project_and_no_program_and_writes_nothing() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let base = dir.path();
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).expect("directory");
    let program = format!("#!/bin/sh\necho \"$0\" >> '{}/called'\n", base.display());
    for name in ["bd", "tmux", "git", "gh", "claude", "codex", "sh", "bwrap"] {
        beadmux_testutil::write_executable(bin.join(name), &program);
    }
    let run = |args: &[&str], session: Option<&str>| {
        let mut command = Command::new(BDM);
        command
            .arg("usage")
            .args(args)
            .current_dir(base)
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", base.join("home"))
            .env("BDM_CONFIG_DIR", base.join("config"))
            .env("BDM_DATA_DIR", base.join("data"));
        if let Some(session) = session {
            command.env("BDM_SESSION", session);
        }
        command
    };
    let check = |expected: &str, success: bool| {
        let before = files(base);
        for args in [&[][..], &["--unused"], &["--days", "366"]] {
            for session in [None, Some("bdm-x-1")] {
                let output = piped(run(args, session));
                assert_eq!(output.status.success(), success, "{output:?}");
                let text = [output.stdout, output.stderr].concat();
                let text = String::from_utf8(text).expect("UTF-8");
                assert!(text.contains(expected), "{expected}: {text}");
                // The same text at a terminal.
                let shown = on_terminal(run(args, session), "");
                assert_eq!(shown.text.replace('\r', ""), text);
            }
        }
        assert_eq!(files(base), before);
    };

    // A fresh install.
    check("\nCollection: off. ", true);
    check("\nThere is no usage data", true);
    // The collection is on, but nothing ran.
    let config = |text: &str| {
        std::fs::create_dir_all(base.join("config")).expect("directory");
        std::fs::write(base.join("config/config.toml"), text).expect("config");
    };
    config("[usage]\nenabled = true\n");
    check("\nCollection: on\n", true);

    let file = base.join("data/usage/usage.json");
    std::fs::create_dir_all(base.join("data/usage")).expect("directory");
    let today = chrono::Local::now().date_naive();
    let write = |text: &str| std::fs::write(&file, text).expect("usage file");
    write(&format!(
        r#"{{"version":1,"days":{{"{today}":{{"tree.sort":0,"tree.filter":3}}}}}}"#
    ));
    check("\nMeasured: 1 of ", true);
    // Old data with the collection off.
    config("");
    check("\nCollection: off. ", true);
    check("\nMeasured: 1 of ", true);
    config("usage = 3");
    check("\nCollection: unknown. ", true);
    check("\nMeasured: 1 of ", true);

    write("{ damaged");
    check("the usage file is damaged", false);
    write(r#"{"version":9,"days":{}}"#);
    check("use a newer bdm", false);

    for days in ["0", "367", "-1", "x"] {
        let output = piped(run(&["--days", days], None));
        assert_eq!(output.status.code(), Some(2), "{days}");
    }
}

#[test]
fn a_reader_that_ends_early_is_no_error() {
    let fx = Fixture::new(true);
    fx.ok(&["resources"]);
    let mut command = fx.command(&["usage"]);
    command.stdin(Stdio::null()).stderr(Stdio::piped());
    // The pipe has no reader.
    let (reader, writer) = std::io::pipe().expect("a pipe");
    drop(reader);
    let output = command.stdout(writer).spawn().expect("run bdm");
    let output = output.wait_with_output().expect("wait for bdm");
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn a_reset_asks_and_starts_the_measurement_again() {
    let fx = Fixture::new(true);
    let nothing = "There are no usage counts. Nothing changed.";
    assert!(fx.ok(&["usage", "reset"]).contains(nothing));
    assert!(!fx.usage_dir().exists());
    fx.counts(&["resources"], "", &["machine.resources"]);
    let before = fx.file();

    for answer in ["n\n", "\n"] {
        let shown = fx.typed(&["usage", "reset"], answer);
        assert_eq!(shown.code, Some(0));
        assert!(shown.text.contains("Nothing changed."), "{}", shown.text);
    }
    let output = piped(fx.command(&["usage", "reset"]));
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(error.contains("Give --yes"), "{error}");
    // An agent cannot remove the data of the operator.
    let mut agent = fx.command(&["usage", "reset", "--yes"]);
    agent.env("BDM_SESSION", "bdm-t-1");
    let shown = on_terminal(agent, "");
    assert_eq!(shown.code, Some(1));
    assert!(shown.text.contains("only the operator"), "{}", shown.text);
    assert_eq!(fx.file(), before);

    // A reset does not measure the day, and the next command does.
    let shown = fx.typed(&["usage", "reset"], "y\n");
    assert!(
        shown.text.contains("The collection stays on"),
        "{}",
        shown.text
    );
    assert_eq!(fx.file(), None);
    assert!(report(&fx, &[]).contains("There is no usage data"));
    fx.counts(&["ls"], "", &["session.list"]);
    let text = report(&fx, &[]);
    assert_eq!(cells(&text, "List the agent sessions")[2], "1");
    let old = cells(&text, "Show the resources of the machine");
    assert_eq!(old[1..3], ["0 of 1 day", "0"]);

    // The collection off keeps the data. Only the reset removes it.
    std::fs::write(fx.base.join("config/config.toml"), "").expect("config");
    fx.counts(&["ls"], "", &[]);
    assert_eq!(
        report(&fx, &[]).lines().skip(2).count(),
        text.lines().skip(2).count()
    );
    let output = piped(fx.command(&["usage", "reset", "--yes"]));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fx.file(), None);

    // Also a file that bdm cannot read.
    for text in ["{ damaged", r#"{"version":9,"days":{}}"#] {
        std::fs::write(fx.usage_dir().join("usage.json"), text).expect("file");
        fx.ok(&["usage", "reset", "--yes"]);
        assert_eq!(fx.file(), None);
    }
}
