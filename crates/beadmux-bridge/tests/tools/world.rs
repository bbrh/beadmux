//! The fake tools, the temporary guest and the pseudoterminal of the tests.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beadmux_bridge::config::{Machine, Target, load};
use beadmux_bridge::tools::HostTools;
use beadmux_bridge::transport::{RunsFrom, StatusError, StatusLimits, StatusReply, Transport};
use beadmux_testutil::write_executable;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize};
use tempfile::TempDir;

pub const RUNNING: &str = r#"[{"id":"1","name":"other","state":"stopped"},{"id":"2","name":"vm","image":{"distro":"debian"},"state":"running"}]"#;

/// A host directory with the fakes and a guest home directory.
pub struct World {
    pub dir: TempDir,
}

impl World {
    pub fn new() -> Self {
        let world = Self {
            dir: tempfile::tempdir().expect("a temporary directory"),
        };
        for dir in ["host", "guest/bin", "guest/home"] {
            fs::create_dir_all(world.path(dir)).expect("make the directory");
        }
        // The startup files of the guest give the PATH and print text.
        let profile = format!(
            "PATH='{}:/usr/bin:/bin'; export PATH; echo profile noise\n",
            world.path("guest/bin").display()
        );
        for name in [".profile", ".bash_profile", ".zprofile"] {
            fs::write(world.path("guest/home").join(name), &profile).expect("write the file");
        }
        world.login_shell("/bin/sh");
        world.bdm(r#"printf '%s|' "$PWD" "$@""#);
        world.orb_state("echo Running", RUNNING);
        // Both fakes give the guest only its own environment.
        let guest = format!(
            "cd /; exec env -i HOME='{}' SHELL=/bin/sh PATH='{}:/usr/bin:/bin' TERM=\"$TERM\"",
            world.path("guest/home").display(),
            world.path("guest/bin").display(),
        );
        world.tool(
            "orb",
            &format!(
                "case \"$1\" in\nstatus) . '{state}'; exit ;;\nlist) cat '{list}'; exit ;;\n\
                 run) shift 3 ;;\n*) exit 64 ;;\nesac\n{guest} \"$@\"",
                state = world.path("status").display(),
                list = world.path("list").display(),
            ),
        );
        // The real ssh joins its arguments for the login shell of the guest.
        // Two host names have a failure.
        world.tool(
            "ssh",
            &format!(
                "while :; do case \"$1\" in -*) shift ;; *) break ;; esac; done\n\
                 case \"$1\" in\n\
                 refused) echo 'ssh: connect to host refused port 22: Connection refused' >&2; exit 255 ;;\n\
                 silent) sleep 300; exit 255 ;;\nesac\n\
                 shift\n{guest} sh -c \"$*\""
            ),
        );
        world
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Writes a fake tool that records its arguments, environment and
    /// directory before `body`.
    pub fn tool(&self, name: &str, body: &str) {
        let host = self.path("host");
        write_executable(
            host.join(name),
            &format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\necho $$ >> '{host}/pids'\nenv > '{host}/env'\npwd > '{host}/cwd'\n\
                 {{ printf '%s\\n' {name} \"$@\"; echo; }} >> '{host}/calls'\n{body}\n",
                host = host.display()
            ),
        );
    }

    pub fn bdm(&self, body: &str) {
        // A bridge check can still be starting the previous bdm.
        let next = self.path("guest/bin/bdm.next");
        write_executable(&next, &format!("#!/bin/sh\n{body}\n"));
        fs::rename(next, self.path("guest/bin/bdm")).expect("replace the guest bdm");
    }

    pub fn login_shell(&self, shell: &str) {
        write_executable(
            self.path("guest/bin/getent"),
            &format!("#!/bin/sh\necho user:x:1:1::/home/user:{shell}\n"),
        );
    }

    pub fn orb_state(&self, status: &str, list: &str) {
        fs::write(self.path("status"), status).expect("write the file");
        fs::write(self.path("list"), list).expect("write the file");
    }

    pub fn tools(&self) -> HostTools {
        HostTools::new(self.path("host/orb"), self.path("host/ssh"))
    }

    /// The calls of the fakes: the name of the tool and its arguments.
    pub fn calls(&self) -> Vec<Vec<String>> {
        let text = fs::read_to_string(self.path("host/calls")).unwrap_or_default();
        text.split_terminator("\n\n")
            .map(|call| call.lines().map(str::to_owned).collect())
            .collect()
    }

    pub fn mkdir(&self, name: &str) -> PathBuf {
        let path = self.path("guest/home").join(name);
        fs::create_dir_all(&path).expect("make the directory");
        path
    }

    /// The output of `bdm ls --json`.
    pub async fn status(&self, kind: &str, directory: &str) -> Result<String, StatusError> {
        self.status_in(kind, directory, Duration::from_secs(60))
            .await
    }

    pub async fn status_in(
        &self,
        kind: &str,
        directory: &str,
        timeout: Duration,
    ) -> Result<String, StatusError> {
        self.reply_in(kind, directory, timeout)
            .await
            .map(|reply| String::from_utf8(reply.agents).expect("UTF-8"))
    }

    /// The agents, the bead counts and the runs.
    pub async fn reply_in(
        &self,
        kind: &str,
        directory: &str,
        timeout: Duration,
    ) -> Result<StatusReply, StatusError> {
        self.reply_from(kind, directory, RunsFrom::Any, timeout)
            .await
    }

    pub async fn reply_from(
        &self,
        kind: &str,
        directory: &str,
        runs: RunsFrom,
        timeout: Duration,
    ) -> Result<StatusReply, StatusError> {
        let limits = StatusLimits {
            timeout,
            max_output: 4096,
        };
        let target = target(kind, directory);
        self.tools().status(&target, runs, limits).await
    }
}

/// The machine `vm` of the fakes.
pub fn machine(kind: &str) -> Machine {
    target(kind, "/").on_machine()
}

pub fn target(kind: &str, directory: &str) -> Target {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        format!(
            "[targets.a]\ntransport = {kind:?}\nmachine = \"vm\"\ndirectory = {}\n",
            toml_string(directory)
        ),
    )
    .expect("write the file");
    load(&path).expect("good targets").remove(0)
}

fn toml_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Waits until no process with a recorded id exists. A zombie also counts.
pub async fn assert_no_child(world: &World) {
    let pids = fs::read_to_string(world.path("host/pids")).expect("a recorded process");
    assert!(!pids.is_empty());
    for pid in pids.lines() {
        let pid = rustix::process::Pid::from_raw(pid.trim().parse().expect("a process id"))
            .expect("a process id");
        let start = Instant::now();
        while rustix::process::test_kill_process(pid).is_ok() {
            assert!(start.elapsed() < Duration::from_secs(20), "{pid:?} stays");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Waits until the file has a full line, and returns the text.
pub async fn wait_for(path: &Path) -> String {
    let start = Instant::now();
    loop {
        match fs::read_to_string(path) {
            Ok(text) if text.ends_with('\n') => return text,
            _ => assert!(start.elapsed() < Duration::from_secs(60), "no {path:?}"),
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The controlling terminal (`/dev/tty`) of a program on a [`Pty`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Controlling {
    /// The program has no controlling terminal. The terminal of the caller of
    /// the tests must not be it: crossterm reads the size from `/dev/tty`
    /// before it uses stdout.
    None,
    /// The [`Pty`], as in a terminal window. At the end of the program, macOS
    /// closes the terminal for each process.
    Pty,
}

/// A pseudoterminal with 24 rows and 100 columns, and the screen that its
/// output gives.
pub struct Pty {
    master: File,
    slave: File,
    screen: Arc<Mutex<vt100::Parser>>,
}

impl Pty {
    pub fn open() -> Self {
        let master =
            openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("open a pseudoterminal");
        grantpt(&master).expect("grant the terminal");
        unlockpt(&master).expect("unlock the terminal");
        let name = ptsname(&master, Vec::new()).expect("the name of the terminal");
        let slave = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().expect("UTF-8"))
            .expect("open the terminal");
        let master = File::from(master);
        let screen = Arc::new(Mutex::new(vt100::Parser::default()));
        // The thread ends when each descriptor of the slave is closed.
        let mut output = master.try_clone().expect("copy the descriptor");
        let parser = Arc::clone(&screen);
        std::thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(n @ 1..) = output.read(&mut buffer) {
                let mut parser = parser.lock().expect("no panic with the lock");
                parser.process(&buffer[..n]);
            }
        });
        let pty = Self {
            master,
            slave,
            screen,
        };
        pty.resize(24, 100);
        pty
    }

    /// A command for the program and the arguments in `call`, in a new session
    /// with this terminal as stdin, stdout and stderr. The helper replaces
    /// itself with the program, so the process id stays the same.
    pub fn command(&self, controlling: Controlling, call: &[&str]) -> Command {
        let terminal = || Stdio::from(self.slave.try_clone().expect("copy the descriptor"));
        let mut command = Command::new(std::env::current_exe().expect("the test program"));
        // The one argument after `--` is also a filter, but no test has its name.
        command
            .args(["--exact", "session_helper", "--nocapture", "--"])
            .arg(format!("{controlling:?}\n{}", call.join("\n")))
            .stdin(terminal())
            // The test harness writes to stdout before the program starts.
            .stdout(Stdio::null())
            .stderr(terminal());
        command
    }

    pub fn send(&self, text: &str) {
        (&self.master)
            .write_all(text.as_bytes())
            .expect("write to the terminal");
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        let mut parser = self.screen.lock().expect("no panic with the lock");
        let cells = |count| NonZeroU16::new(count).expect("a size");
        parser.screen_mut().set_size(cells(rows), cells(cols));
        let size = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&self.master, size).expect("change the size");
    }

    /// The mode of the terminal as text, without `PENDIN`. That flag is a
    /// state and not a setting: the macOS kernel sets it at the change from raw
    /// to canonical mode and clears it at the next read.
    pub fn mode(&self) -> String {
        let mut mode = tcgetattr(&self.slave).expect("read the mode");
        mode.local_modes.remove(LocalModes::PENDIN);
        format!("{mode:?}")
    }

    pub fn screen(&self) -> vt100::Screen {
        let parser = self.screen.lock().expect("no panic with the lock");
        parser.screen().clone()
    }

    /// Waits until the screen is as `expected` tells.
    pub async fn wait(&self, expected: impl Fn(&vt100::Screen) -> bool) {
        let start = Instant::now();
        while !expected(&self.screen()) {
            let time = start.elapsed();
            let text = self.screen().contents();
            assert!(time < Duration::from_secs(60), "not on the screen:\n{text}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub async fn wait_text(&self, text: &str) {
        self.wait(|screen| screen.contents().contains(text)).await;
    }

    /// Waits for `text` the given number of times: the normal screen keeps
    /// the text of an earlier program.
    pub async fn wait_count(&self, text: &str, count: usize) {
        self.wait(|screen| screen.contents().matches(text).count() == count)
            .await;
    }
}
