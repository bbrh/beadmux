//! Tests of `bdm heavy` (ARCHITECTURE 8.31) with the real binary. The
//! commands only sleep or write small files, so no test uses much memory.
//! The memory tests ask for more memory than each machine has.

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use beadmux_testutil::until_free;

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
/// The limit for an event that comes at once on a free machine.
const LIMIT: Duration = Duration::from_secs(30);

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    /// Two project directories, and a global configuration with `heavy` as
    /// the section `[heavy]`.
    fn new(heavy: &str) -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        for name in ["one", "two", "config"] {
            std::fs::create_dir_all(base.join(name)).expect("directory");
        }
        let config = format!("[heavy]\n{heavy}\n");
        std::fs::write(base.join("config/config.toml"), config).expect("config");
        Self { _dir: dir, base }
    }

    /// `bdm heavy -- sh -c <script>` in the project `project`.
    fn heavy(&self, project: &str, script: &str) -> Command {
        self.command(project, &["sh", "-c", script])
    }

    fn command(&self, project: &str, args: &[&str]) -> Command {
        let mut command = Command::new(BDM);
        command
            .args(["heavy", "--"])
            .args(args)
            .current_dir(self.base.join(project))
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // The tests can run in `bdm heavy` too.
        for name in ["BDM_HEAVY_SLOT", "CARGO_BUILD_JOBS", "RUST_TEST_THREADS"] {
            command.env_remove(name);
        }
        command
    }

    fn output(&self, project: &str, script: &str) -> Output {
        self.heavy(project, script).output().expect("bdm heavy")
    }

    /// The output of a command after the release of the slot. The processes of
    /// the last command can need a moment for their end.
    fn output_when_free(&self, project: &str, script: &str) -> Output {
        until_free(|| {
            let output = self.output(project, script);
            (output.status.code() != Some(75)).then_some(output)
        })
    }

    /// Starts a command that makes the file `ready` and runs until the test
    /// makes the file `stop`, and waits for its start.
    fn hold(&self) -> Child {
        let script = "touch ../ready; while [ ! -e ../stop ]; do sleep 0.05; done";
        let child = self.heavy("one", script).spawn().expect("bdm heavy");
        self.wait_for("ready");
        child
    }

    fn stop(&self) {
        std::fs::write(self.base.join("stop"), "").expect("stop file");
    }

    fn wait_for(&self, name: &str) {
        let begin = Instant::now();
        while !self.base.join(name).exists() {
            assert!(begin.elapsed() < LIMIT, "no file {name}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn send(signal: &str, child: &Child) {
    let status = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(status.success());
}

#[test]
fn commands_of_two_projects_run_one_after_the_other() {
    let fx = Fixture::new("max_wait_secs = 60");
    let script = "echo begin >> ../log; sleep 0.2; echo end >> ../log";
    let children: Vec<Child> = ["one", "two", "one", "two"]
        .iter()
        .map(|project| fx.heavy(project, script).spawn().expect("bdm heavy"))
        .collect();
    for child in children {
        let output = child.wait_with_output().expect("output");
        assert!(output.status.success(), "{}", stderr(&output));
    }
    let log = std::fs::read_to_string(fx.base.join("log")).expect("log");
    assert_eq!(log, "begin\nend\n".repeat(4));
}

#[test]
fn a_busy_slot_gives_75_and_a_direct_command_still_runs() {
    let fx = Fixture::new("max_wait_secs = 1");
    let mut holder = fx.hold();
    let begin = Instant::now();
    let output = fx.output("two", "touch ../made");
    assert_eq!(output.status.code(), Some(75), "{}", stderr(&output));
    assert!(begin.elapsed() >= Duration::from_secs(1));
    let text = stderr(&output);
    assert!(
        text.contains("the command did not run: another heavy command"),
        "{text}"
    );
    assert!(!fx.base.join("made").exists());
    let direct = Command::new("touch").arg(fx.base.join("made")).status();
    assert!(direct.expect("touch").success());
    fx.stop();
    assert!(holder.wait().expect("holder").success());
}

/// macOS gives no value for the free memory, so there the command runs.
#[test]
fn too_little_memory_gives_75_after_the_wait() {
    let fx = Fixture::new("need_mib = 4000000000\nmax_wait_secs = 1");
    let begin = Instant::now();
    let output = fx.output("one", "touch ../made");
    let text = stderr(&output);
    if cfg!(target_os = "linux") {
        assert_eq!(output.status.code(), Some(75), "{text}");
        assert!(begin.elapsed() >= Duration::from_secs(1));
        assert!(text.contains("the free memory is"), "{text}");
        assert!(!fx.base.join("made").exists());
    } else {
        assert!(output.status.success(), "{text}");
    }
}

#[test]
fn a_killed_owner_frees_the_slot_when_its_command_ends() {
    let fx = Fixture::new("max_wait_secs = 1");
    let mut owner = fx.hold();
    send("-KILL", &owner);
    owner.wait().expect("owner");
    // The command still uses the memory, so it keeps the slot.
    let output = fx.output("two", "true");
    assert_eq!(output.status.code(), Some(75), "{}", stderr(&output));
    fx.stop();
    let begin = Instant::now();
    while !fx.output("two", "true").status.success() {
        assert!(begin.elapsed() < LIMIT, "the slot is not free");
    }
}

#[test]
fn a_signal_stops_the_command_and_frees_the_slot() {
    let fx = Fixture::new("max_wait_secs = 0");
    let mut owner = fx.hold();
    send("-TERM", &owner);
    assert_eq!(owner.wait().expect("owner").code(), Some(143));
    assert!(fx.output_when_free("two", "true").status.success());
}

#[test]
fn a_signal_ends_the_wait() {
    let fx = Fixture::new("max_wait_secs = 600");
    let mut holder = fx.hold();
    let mut waiting = fx.heavy("two", "touch ../made").spawn().expect("bdm heavy");
    // The first line comes after the start of the wait.
    let mut text = String::new();
    let stderr = waiting.stderr.take().expect("stderr");
    std::io::BufRead::read_line(&mut std::io::BufReader::new(stderr), &mut text).expect("line");
    assert!(text.contains("waits, at most 600 seconds"), "{text}");
    send("-TERM", &waiting);
    assert_eq!(waiting.wait().expect("waiting").code(), Some(143));
    assert!(!fx.base.join("made").exists());
    fx.stop();
    assert!(holder.wait().expect("holder").success());
}

#[test]
fn the_exit_code_is_that_of_the_command_and_no_child_keeps_the_slot() {
    let fx = Fixture::new("max_wait_secs = 0");
    let output = fx.output("one", "sleep 600 >/dev/null 2>&1 & exit 7");
    assert_eq!(output.status.code(), Some(7));
    let output = fx.output_when_free("one", "kill -9 $$");
    assert_eq!(output.status.code(), Some(137), "{}", stderr(&output));
    let missing = until_free(|| {
        let mut missing = fx.command("one", &["bdm-no-such-program"]);
        let code = missing.output().expect("output").status.code();
        (code != Some(75)).then_some(code)
    });
    assert_eq!(missing, Some(127));
}

#[test]
fn a_heavy_command_in_a_heavy_command_uses_the_same_slot() {
    let fx = Fixture::new("max_wait_secs = 0");
    let output = fx.output("one", &format!("'{BDM}' heavy -- echo inner"));
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(output.stdout, b"inner\n");
}

#[test]
fn only_the_global_file_sets_the_limits() {
    let fx = Fixture::new("cargo_jobs = 4\ntest_threads = 3");
    let project = "[heavy]\nslots = 9\ncargo_jobs = 64\nneed_mib = 4000000000\nmax_wait_secs = 0\n";
    std::fs::write(fx.base.join("one/.bdm.toml"), project).expect("project file");
    let script = "echo $CARGO_BUILD_JOBS $RUST_TEST_THREADS";
    let output = fx.output("one", script);
    assert_eq!(output.stdout, b"4 3\n", "{}", stderr(&output));
    // A value of the caller stays.
    let mut own = fx.heavy("one", script);
    let output = own.env("CARGO_BUILD_JOBS", "2").output().expect("output");
    assert_eq!(output.stdout, b"2 3\n");
}
