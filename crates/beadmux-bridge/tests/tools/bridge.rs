//! The real `bdm-bridge` in a pseudoterminal. Its `PATH` has only the fakes.

use std::collections::BTreeSet;
use std::fs;
use std::process::{Child, Command, ExitStatus};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use beadmux_bridge::config::{GuestDirectory, Machine, Target};
use beadmux_bridge::transport::{
    GuestProgram, LimitsFrom, OpenError, RunsFrom, StatusError, StatusLimits, StatusReply,
    Transport,
};
use beadmux_bridge::tui;
use beadmux_testutil::write_executable;
use rustix::process::{Pid, Signal, kill_process};
use vt100::MouseProtocolMode;

use crate::on_terminal;
use crate::world::{Controlling, Pty, World, assert_no_child, target};

/// The modes that a program such as `bdm` sets.
const GUEST_MODES: &str = r"\033[?1049h\033[?25l\033[?1002h\033[?1006h\033[?2004h\033[?1h";

/// The programs of a project. The bridge must run none of them on the host.
/// Their stubs on its `PATH` record a run, and the guest has its own `PATH`.
const PROJECT_TOOLS: [&str; 9] = [
    "bdm", "bd", "git", "gh", "tmux", "claude", "codex", "opencode", "sh",
];

/// A reply of `bdm resources --json`.
const RESOURCES: &str = include_str!("../fixtures/resources.json");

/// A reply of `bdm capacity --json`. Its values are from a fixed time, but only
/// the differences to its `sampled_at` count.
/// No runs, so that the small screen has space for the machine.
const RUNS: &str = r#"{"version": 1, "runs": [], "more": 0, "problems": 0,
    "counts": {"needs_attention": 0, "running": 0, "queued": 0, "finished": 0},
    "recent": {"completed": 0, "ended": 0, "failed": 0, "handed_off": 0}}"#;
const CAPACITY: &str = include_str!("../fixtures/capacity.json");

/// A reply of `bdm beads --json`.
const BEADS: &str = include_str!("../fixtures/beads.json");

/// Both targets. The first has bead counts, and the `bdm` of the second is too
/// old for them. The second has a project session that runs and a bead agent
/// that waits.
struct Setup {
    world: World,
}

impl Setup {
    fn new() -> Self {
        let world = World::new();
        fs::write(world.path("guest/resources.json"), RESOURCES).expect("write the file");
        fs::write(world.path("guest/capacity.json"), CAPACITY).expect("write the file");
        fs::write(world.path("guest/runs.json"), RUNS).expect("write the file");
        fs::write(world.mkdir("alpha").join("ls.json"), "[]").expect("write the file");
        fs::write(world.mkdir("alpha").join("beads.json"), BEADS).expect("write the file");
        fs::write(
            world.mkdir("it's").join("ls.json"),
            r#"[{"status": "waiting", "bead_id": "x-1", "review": null},
                {"status": "running", "bead_id": null, "review": null}]"#,
        )
        .expect("write the file");
        // The program records its directory and arguments, then it answers each
        // line. `die` breaks the connection.
        world.bdm(&format!(
            "echo \"$PWD|$*\" >> '{log}'\n\
             if [ \"$1\" = ls ]; then cat ls.json; exit; fi\n\
             if [ \"$1\" = beads ]; then [ -f beads.json ] || exit 2; cat beads.json; exit; fi\n\
             if [ \"$1\" = run ]; then cat '{runs}'; exit; fi\n\
             if [ \"$1\" = resources ]; then cat '{resources}'; exit; fi\n\
             if [ \"$1\" = capacity ]; then cat '{capacity}'; exit; fi\n\
             echo \"guest bdm in $PWD\"\n\
             while read -r line; do case $line in\n\
             size) stty size ;;\n\
             bye) exit 0 ;;\n\
             fail) exit 3 ;;\n\
             die) printf '{GUEST_MODES}'; stty raw -echo; kill -9 $PPID; exit ;;\n\
             *) echo \"got <$line>\" ;;\n\
             esac; done",
            log = world.path("guest/log").display(),
            runs = world.path("guest/runs.json").display(),
            resources = world.path("guest/resources.json").display(),
            capacity = world.path("guest/capacity.json").display()
        ));
        fs::write(
            world.path("config.toml"),
            "[targets.alpha]\ntransport = \"orb\"\nmachine = \"vm\"\ndirectory = \"~/alpha\"\n\
             [targets.beta]\ntransport = \"ssh\"\nmachine = \"vm\"\ndirectory = \"~/it's\"\n",
        )
        .expect("write the file");
        for name in PROJECT_TOOLS {
            write_executable(
                world.path("host").join(name),
                &format!(
                    "#!/bin/sh\necho {name} >> '{}'\n",
                    world.path("forbidden").display()
                ),
            );
        }
        fs::create_dir(world.path("unrelated")).expect("make the directory");
        Self { world }
    }

    /// Waits until the log of the guest has each of `runs`. The limits have
    /// their own connection, so the other values on the screen do not tell that
    /// they were read. An open target stops a read that did not end.
    async fn wait_runs(&self, runs: &[String]) {
        let start = Instant::now();
        loop {
            let log = fs::read_to_string(self.world.path("guest/log")).unwrap_or_default();
            if runs.iter().all(|run| log.lines().any(|line| line == run)) {
                return;
            }
            let time = start.elapsed();
            assert!(time < Duration::from_secs(60), "no {runs:?}:\n{log}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn start(&self) -> Bridge<'_> {
        self.start_with(Controlling::None)
    }

    fn start_with(&self, controlling: Controlling) -> Bridge<'_> {
        let pty = Pty::open();
        let mode = pty.mode();
        let config = self.world.path("config.toml");
        let call = [
            env!("CARGO_BIN_EXE_bdm-bridge"),
            "--config",
            config.to_str().expect("UTF-8"),
        ];
        let child = pty
            .command(controlling, &call)
            .current_dir(self.world.path("unrelated"))
            .env_clear()
            .env("PATH", self.world.path("host"))
            .env("HOME", self.world.path("host"))
            .env("TERM", "xterm-256color")
            .spawn()
            .expect("start bdm-bridge");
        Bridge {
            setup: self,
            pty,
            mode,
            child,
        }
    }
}

struct Bridge<'a> {
    setup: &'a Setup,
    pty: Pty,
    /// The mode of the terminal before the start.
    mode: String,
    child: Child,
}

impl Drop for Bridge<'_> {
    /// Only a failed test has a process here.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Bridge<'_> {
    /// Waits for the overview with the target `name` selected and with its
    /// own modes. vt100 keeps the text of the alternate screen, so the text
    /// alone can be that of an earlier overview.
    async fn overview(&self, name: &str) {
        self.pty
            .wait(|screen| {
                let text = screen.contents();
                let row = text.lines().find(|line| line.contains('›'));
                row.is_some_and(|row| row.contains(name))
                    && screen.alternate_screen()
                    && screen.hide_cursor()
                    && screen.bracketed_paste()
                    && !screen.application_cursor()
                    && screen.mouse_protocol_mode() == MouseProtocolMode::None
            })
            .await;
    }

    /// Goes to the target `beta` when its count is known.
    async fn select_beta(&self) {
        self.pty.wait(has_counts).await;
        self.overview("alpha").await;
        self.pty.send("j");
        self.overview("beta").await;
    }

    /// Waits for an overview that fills the terminal, or for its text in a
    /// terminal that is too small.
    async fn fills(&self, rows: u16, cols: u16) {
        let corner = usize::from(rows) - 1;
        self.pty
            .wait(|screen| {
                let text = screen.contents();
                let last = text.lines().nth(corner).unwrap_or_default();
                if rows < 8 {
                    text.contains("The terminal is too")
                } else {
                    last.starts_with('╰') && last.chars().count() == usize::from(cols)
                }
            })
            .await;
    }

    /// The number of checks of a target until now.
    fn checks(&self) -> usize {
        let log = fs::read_to_string(self.setup.world.path("guest/log")).unwrap_or_default();
        log.lines().filter(|line| line.contains("|ls ")).count()
    }

    /// Waits until both targets had a good check after `checks` checks.
    async fn checked_after(&self, checks: usize) {
        self.pty
            .wait(|screen| {
                self.checks() >= checks + 2
                    && has_counts(screen)
                    && row(screen, "alpha").contains("no agents")
                    && !screen.contents().contains("last")
            })
            .await;
    }

    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.child), signal).expect("send the signal");
    }

    /// Waits for the end of the bridge, and examines the terminal and the
    /// host after it.
    async fn end(&mut self) -> ExitStatus {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("wait for the bridge") {
                break status;
            }
            let text = self.pty.screen().contents();
            assert!(start.elapsed() < Duration::from_secs(60), "runs:\n{text}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_restored(&self.pty, &self.mode).await;
        assert_no_child(&self.setup.world).await;
        let ran = fs::read_to_string(self.setup.world.path("forbidden"));
        assert!(ran.is_err(), "project tools ran on the host: {ran:?}");
        status
    }
}

async fn assert_restored(pty: &Pty, mode: &str) {
    // The thread can still have output to read.
    pty.wait(|screen| !screen.alternate_screen() && !screen.hide_cursor())
        .await;
    let screen = pty.screen();
    assert!(!screen.bracketed_paste());
    assert!(!screen.application_cursor());
    assert_eq!(screen.mouse_protocol_mode(), MouseProtocolMode::None);
    assert_eq!(pty.mode(), mode);
}

#[tokio::test]
async fn enter_opens_bdm_and_its_end_returns_to_the_same_target() {
    for name in ["alpha", "beta"] {
        let setup = Setup::new();
        let mut bridge = setup.start();
        bridge.select_beta().await;
        let mut directory = "it's";
        if name == "alpha" {
            bridge.pty.send("\x1b[A");
            bridge.overview(name).await;
            directory = "alpha";
        }
        let path = setup.world.path("guest/home").join(directory);

        // Twice, because the second open uses the restored terminal.
        for (count, rows, cols) in [(1, 33, 99), (2, 40, 120)] {
            bridge.pty.send("\r");
            bridge
                .pty
                .wait_count(&format!("guest bdm in {}", path.display()), count)
                .await;
            let screen = bridge.pty.screen();
            assert!(!screen.alternate_screen() && !screen.hide_cursor());
            assert_eq!(bridge.pty.mode(), bridge.mode);
            // The keys of the overview are text for the guest.
            bridge.pty.send("qrtjk\n");
            bridge.pty.wait_count("got <qrtjk>", count).await;
            bridge.pty.resize(rows, cols);
            bridge.pty.send("size\n");
            bridge.pty.wait_text(&format!("{rows} {cols}")).await;

            let checks = bridge.checks();
            // The guest does not read this q, and the overview must not.
            bridge.pty.send("bye\nq");
            bridge.overview(name).await;
            // A late reply of the terminal, and pasted text.
            bridge.pty.send("\x1bP>|q t\x1b\\\x1b[200~q\r\x1b[201~");
            bridge.pty.send("r");
            bridge.checked_after(checks).await;
            assert!(!bridge.pty.screen().contents().contains('✕'));
        }
        bridge.pty.send("q");
        assert_eq!(bridge.end().await.code(), Some(0));
    }
}

/// The line of the target `name` in the list. A target starts at column 6.
fn row(screen: &vt100::Screen, name: &str) -> String {
    line_at(screen, 6, name)
}

/// The row of `beta` has its counts in ROOT and WORKERS.
fn has_counts(screen: &vt100::Screen) -> bool {
    let row = row(screen, "beta");
    let cells: Vec<_> = row.split_whitespace().collect();
    cells.windows(3).any(|cells| cells == ["beta", "■1", "◆1"])
}

/// The line of a machine, for example `ssh vm`, above its targets.
fn machine_row(screen: &vt100::Screen, name: &str) -> String {
    line_at(screen, 4, name)
}

fn line_at(screen: &vt100::Screen, column: usize, name: &str) -> String {
    let text = screen.contents();
    let row = text.lines().find(|line| {
        let start: String = line.chars().skip(column).collect();
        start.starts_with(&format!("{name} "))
    });
    row.unwrap_or_default().to_owned()
}

#[tokio::test]
async fn healthy_targets_work_next_to_unavailable_ones() {
    let setup = Setup::new();
    let world = &setup.world;
    let config = world.path("config.toml");
    let mut targets = fs::read_to_string(&config).unwrap();
    for (name, transport, machine) in [
        ("refused", "ssh", "refused"),
        ("silent", "ssh", "silent"),
        ("stopped", "orb", "other"),
    ] {
        targets.push_str(&format!(
            "[targets.{name}]\ntransport = \"{transport}\"\nmachine = \"{machine}\"\n\
             directory = \"~/alpha\"\n"
        ));
    }
    fs::write(&config, targets).unwrap();

    let mut bridge = setup.start();
    // All machines and targets fit.
    bridge.pty.resize(40, 100);
    bridge
        .pty
        .wait(|screen| {
            // On a slow computer, more than 30 seconds can go by.
            let is_silent = |row: &str| {
                ["not checked yet", "slow", "unresponsive"]
                    .iter()
                    .any(|text| row.contains(text))
            };
            row(screen, "alpha").contains("no agents")
                && row(screen, "alpha").contains("○12 ◐17 ⊘7")
                && has_counts(screen)
                && !row(screen, "beta").contains(['◐', '⊘'])
                && is_silent(&row(screen, "refused"))
                && row(screen, "stopped").contains("✕ stopped  stopped")
                && machine_row(screen, "orb vm").contains("5.9 GiB headroom")
                && machine_row(screen, "ssh vm").contains("5.9 GiB headroom")
                && is_silent(&machine_row(screen, "ssh refused"))
                && machine_row(screen, "orb other").contains("✕ orb other · stopped")
                && !machine_row(screen, "ssh silent").contains("headroom")
                && is_silent(&row(screen, "silent"))
        })
        .await;

    // An older guest has a reason below the list. The screen breaks the line.
    bridge.select_beta().await;
    bridge
        .pty
        .wait(|screen| {
            let text = screen.contents().replace(['│', '\n'], " ");
            let words: Vec<_> = text.split_whitespace().collect();
            words
                .join(" ")
                .contains("bead counts not available: update bdm in the guest")
        })
        .await;
    bridge.pty.send("k");

    let guest = |name| world.path("guest/home").join(name).display().to_string();
    let (alpha, beta) = (guest("alpha"), guest("it's"));
    bridge.overview("alpha").await;
    let limits = [&alpha, &beta].map(|path| format!("/|capacity --json --cached -C {path}"));
    setup.wait_runs(&limits).await;
    bridge.pty.send("t");
    bridge.pty.wait_text("opening a shell").await;
    bridge.pty.send("pwd > ../shell; exit\n");
    bridge.overview("alpha").await;
    let shell = fs::read_to_string(world.path("guest/home/shell")).unwrap();
    assert_eq!(shell, format!("{alpha}\n"));
    for (name, directory) in [("alpha", &alpha), ("beta", &beta)] {
        bridge.overview(name).await;
        bridge.pty.send("\r");
        bridge
            .pty
            .wait_text(&format!("guest bdm in {directory}"))
            .await;
        bridge.pty.send("bye\n");
        bridge.overview(name).await;
        bridge.pty.send("j");
    }
    for (count, key) in [(1, "\r"), (2, "t")] {
        bridge.overview("refused").await;
        bridge.pty.send(key);
        bridge.pty.wait_count("Press Enter to return", count).await;
        bridge.pty.send("\r");
    }
    bridge.overview("refused").await;
    // The lines below the list have the reason at once.
    bridge.pty.wait_text("Check failed: cannot connect").await;
    // After the failures, a healthy target still opens.
    bridge.pty.send("k\r");
    bridge
        .pty
        .wait_count(&format!("guest bdm in {beta}"), 2)
        .await;
    bridge.pty.send("bye\n");
    bridge.overview("beta").await;
    bridge.pty.send("q");
    assert_eq!(bridge.end().await.code(), Some(0));

    let log = fs::read_to_string(world.path("guest/log")).unwrap();
    let runs: BTreeSet<&str> = log.lines().collect();
    let expected = [&alpha, &beta].map(|path| {
        [
            format!("{path}|"),
            format!("{path}|ls --json"),
            format!("{path}|beads --json"),
            format!("{path}|run summary --json"),
            format!("/|resources --json -C {path}"),
            format!("/|capacity --json --cached -C {path}"),
        ]
    });
    assert_eq!(
        runs,
        expected.as_flattened().iter().map(String::as_str).collect()
    );
    let calls = fs::read_to_string(world.path("host/calls")).unwrap();
    assert!(calls.contains("run\n-m\nvm\n"));
    assert!(
        !calls.contains("run\n-m\nother\n"),
        "a check of a stopped machine"
    );

    // The stubs do record a run.
    for name in PROJECT_TOOLS {
        let status = Command::new(world.path("host").join(name)).status();
        assert!(status.unwrap().success());
    }
    let ran = fs::read_to_string(world.path("forbidden")).unwrap();
    assert_eq!(ran.lines().collect::<Vec<_>>(), PROJECT_TOOLS);
}

#[tokio::test]
async fn t_opens_a_shell_in_the_directory() {
    let setup = Setup::new();
    let mut bridge = setup.start();
    bridge.select_beta().await;
    bridge.pty.send("t");
    bridge.pty.wait_text("opening a shell").await;
    bridge.pty.send("echo \"in:$PWD:\"; exit 3\n");
    let path = setup.world.path("guest/home/it's");
    // The screen can break the line of a long directory.
    bridge
        .pty
        .wait(|screen| {
            let text = screen.contents().replace('\n', "");
            text.contains(&format!("in:{}:", path.display())) || screen.alternate_screen()
        })
        .await;
    bridge.overview("beta").await;
    assert!(!bridge.pty.screen().contents().contains('✕'));
    bridge.pty.send("\x03");
    assert_eq!(bridge.end().await.code(), Some(0));
}

#[tokio::test]
async fn a_broken_connection_returns_to_a_good_terminal() {
    let setup = Setup::new();
    let mut bridge = setup.start();
    bridge.select_beta().await;
    bridge.pty.send("\r");
    bridge.pty.wait_text("guest bdm in").await;
    let checks = bridge.checks();
    bridge.pty.send("die\n");
    bridge.pty.wait_count("Press Enter to return", 1).await;
    let screen = bridge.pty.screen();
    assert_eq!(screen.mouse_protocol_mode(), MouseProtocolMode::None);
    assert!(!screen.hide_cursor());
    // Text for the lost guest does not end the message or the bridge.
    bridge.pty.send("q\r");
    bridge.overview("beta").await;
    bridge.pty.wait_text("✕ beta: cannot connect: ").await;

    // The failure stays during a check and ends with the next action.
    bridge.checked_after(checks).await;
    bridge.pty.wait_text("✕ beta: cannot connect: ").await;
    bridge.pty.send("k");
    bridge.overview("alpha").await;
    bridge
        .pty
        .wait(|screen| !screen.contents().contains('✕'))
        .await;

    // A new connection works. A failure of bdm shows its code.
    bridge.pty.send("j\r");
    bridge.pty.wait_text("guest bdm in").await;
    bridge.pty.send("fail\n");
    bridge.pty.wait_text("`bdm` had exit code 3").await;
    bridge.pty.wait_count("Press Enter to return", 1).await;
    bridge.pty.send("\r");
    bridge.overview("beta").await;
    bridge.pty.send("q");
    assert_eq!(bridge.end().await.code(), Some(0));
}

#[tokio::test]
async fn a_failed_launch_shows_the_reason_and_runs_nothing_on_the_host() {
    let setup = Setup::new();
    let mut bridge = setup.start();
    bridge.select_beta().await;
    let refused = "ssh: connect to host vm port 22: Connection refused";
    // Ctrl-C during a connection also goes to the bridge. A check has no
    // `-t` and no Ctrl-C.
    setup.world.tool(
        "ssh",
        &format!(
            "case \"$*\" in *' -t '*) kill -INT $PPID ;; esac; echo '{refused}' >&2; exit 255"
        ),
    );
    for (count, key) in [(1, "\r"), (2, "t")] {
        bridge.pty.send(key);
        bridge.pty.wait_count("Press Enter to return", count).await;
        let screen = bridge.pty.screen();
        assert!(screen.contents().contains(refused));
        assert!(!screen.alternate_screen());
        bridge.pty.send("\r");
        bridge.overview("beta").await;
        bridge.pty.wait_text("✕ beta: cannot connect: ").await;
    }
    // The last counts are not current.
    bridge.pty.send("r");
    bridge
        .pty
        .wait_text("the host refused the connection")
        .await;
    bridge
        .pty
        .wait(|screen| row(screen, "beta").contains("last: ◆1 ■1"))
        .await;

    fs::remove_file(setup.world.path("host/ssh")).unwrap();
    bridge.pty.send("\r");
    bridge.pty.wait_count("Press Enter to return", 3).await;
    bridge.pty.send("\r");
    bridge.overview("beta").await;
    bridge.pty.wait_text("install OpenSSH").await;
    bridge.pty.send("q");
    assert_eq!(bridge.end().await.code(), Some(0));
}

#[tokio::test]
async fn a_signal_restores_the_terminal_and_ends_the_connection() {
    for (signal, code) in [(Signal::TERM, 143), (Signal::HUP, 129)] {
        let setup = Setup::new();
        let mut bridge = setup.start();
        bridge.select_beta().await;
        bridge.signal(signal);
        assert_eq!(bridge.end().await.code(), Some(code));

        let mut bridge = setup.start();
        bridge.select_beta().await;
        bridge.pty.send("\r");
        bridge.pty.wait_text("guest bdm in").await;
        bridge.signal(signal);
        assert_eq!(bridge.end().await.code(), Some(code));
    }
}

#[tokio::test]
async fn the_overview_follows_the_size_of_the_terminal() {
    let setup = Setup::new();
    let mut bridge = setup.start();
    bridge.select_beta().await;
    for (rows, cols) in [(12, 60), (4, 20), (30, 120)] {
        bridge.pty.resize(rows, cols);
        bridge.signal(Signal::WINCH);
        bridge.fills(rows, cols).await;
    }
    bridge.overview("beta").await;
    bridge.pty.send("q");
    assert_eq!(bridge.end().await.code(), Some(0));
}

/// As in a terminal window: the kernel sends the signal for a new size.
#[tokio::test]
async fn the_overview_follows_its_controlling_terminal() {
    let setup = Setup::new();
    let mut bridge = setup.start_with(Controlling::Pty);
    bridge.select_beta().await;
    for (rows, cols) in [(12, 60), (4, 20), (30, 120)] {
        bridge.pty.resize(rows, cols);
        bridge.fills(rows, cols).await;
    }
    bridge.overview("beta").await;
    bridge.pty.send("q");
    assert_eq!(bridge.child.wait().unwrap().code(), Some(0));
}

/// A developer starts the tests from a terminal of any size. That terminal
/// must not change the size of an overview in a [`Pty`].
#[tokio::test]
async fn the_terminal_of_the_caller_does_not_change_the_overview() {
    let caller = Pty::open();
    caller.resize(50, 200);
    let tests = std::env::current_exe().unwrap();
    let call = [
        tests.to_str().unwrap(),
        "--exact",
        "bridge::the_overview_follows_the_size_of_the_terminal",
    ];
    let mut run = caller.command(Controlling::Pty, &call).spawn().unwrap();
    let passed = run.wait().unwrap().success();
    let text = caller.screen().contents();
    assert!(passed, "{text}");
    caller.wait_text("1 passed").await;
}

#[tokio::test]
async fn the_resources_follow_the_machine_and_a_new_oom_kill_shows() {
    let setup = Setup::new();
    let world = &setup.world;
    let mut bridge = setup.start();
    bridge.select_beta().await;
    for machine in ["orb vm", "ssh vm"] {
        bridge
            .pty
            .wait(|screen| {
                let line = machine_row(screen, machine);
                line.contains("5.9 GiB headroom") && line.contains("RAM 5.8/8.0 GiB")
            })
            .await;
    }
    // The two kills of the first sample are old.
    bridge
        .pty
        .wait_text("OOM kills since the start of the counters: 2")
        .await;
    assert!(!bridge.pty.screen().contents().contains("new"));

    let more = RESOURCES
        .replace("\"oom_kills\": 2", "\"oom_kills\": 3")
        .replace("6367760384", "104857600");
    let next = world.path("guest/next.json");
    fs::write(&next, more).unwrap();
    fs::rename(&next, world.path("guest/resources.json")).unwrap();
    bridge.pty.send("r");
    bridge
        .pty
        .wait(|screen| {
            let line = machine_row(screen, "ssh vm");
            line.contains("1 new OOM") && line.contains("LOW 100 MiB headroom")
        })
        .await;
    bridge.overview("beta").await;

    // An older bdm has no such command. The agents and the selection stay.
    world.bdm("if [ \"$1\" = ls ]; then cat ls.json; exit; fi; exit 2");
    bridge.pty.send("r");
    bridge
        .pty
        .wait(|screen| machine_row(screen, "ssh vm").contains("resources not available"))
        .await;
    bridge.pty.wait(has_counts).await;
    bridge.overview("beta").await;
    bridge.pty.send("q");
    assert_eq!(bridge.end().await.code(), Some(0));
}

#[tokio::test]
async fn the_limits_of_a_shared_account_show_one_time() {
    let setup = Setup::new();
    let world = &setup.world;
    let config = world.path("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "[targets.stopped]\ntransport = \"orb\"\nmachine = \"other\"\ndirectory = \"~/alpha\"\n\
         [accounts.claude.home]\ntargets = [\"alpha\", \"beta\"]\n",
    );
    fs::write(&config, text).unwrap();
    let mut bridge = setup.start();
    bridge.pty.resize(60, 120);
    bridge.select_beta().await;
    bridge.pty.send("%");
    bridge
        .pty
        .wait(|screen| {
            let text = screen.contents();
            text.contains("account home: orb vm, ssh vm")
                && text.contains("ssh vm: 3 (2 claude, 1 starting)")
                && text.contains("orb other: no values: the machine is stopped")
                // The shared account has one line, and each other machine has its own.
                && text.matches("41.3% used, 58.7% left").count() == 1
                && text.matches("60% used, 40% left").count() == 2
        })
        .await;
    // Codex gets a question only in this view: one for each account.
    let guest = |name: &str| world.path("guest/home").join(name).display().to_string();
    let asked = ["alpha", "it's"].map(|name| format!("/|capacity --json -C {}", guest(name)));
    setup.wait_runs(&asked).await;
    // No key opens a target from here, and q goes back to the same row.
    bridge.pty.send("\rtq");
    bridge.overview("beta").await;
    bridge.pty.send("\r");
    bridge.pty.wait_text("guest bdm in").await;
    bridge.pty.send("bye\n");
    bridge.overview("beta").await;
    bridge.pty.send("q");
    assert_eq!(bridge.end().await.code(), Some(0));
    let calls = fs::read_to_string(world.path("host/calls")).unwrap();
    assert!(!calls.contains("run\n-m\nother\n"), "a stopped machine");
}

/// A defect in a check.
struct Defect;

#[async_trait]
impl Transport for Defect {
    async fn status(
        &self,
        _: &Target,
        _: RunsFrom,
        _: StatusLimits,
    ) -> Result<StatusReply, StatusError> {
        panic!("a defect in a check");
    }

    async fn resources(
        &self,
        _: &Machine,
        _: &[GuestDirectory],
        _: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        std::future::pending().await
    }

    async fn capacity(
        &self,
        _: &Machine,
        _: &[GuestDirectory],
        _: LimitsFrom,
        _: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        std::future::pending().await
    }

    async fn open(&self, _: &Target, _: GuestProgram) -> Result<(), OpenError> {
        unreachable!("the test opens nothing")
    }
}

/// Not a test of its own: `a_panic_restores_the_terminal` starts it.
pub async fn panic_helper() -> String {
    let run = tokio::spawn(tui::run(vec![target("orb", "/p")], Arc::new(Defect)));
    format!("panic: {}", run.await.is_err_and(|err| err.is_panic()))
}

#[tokio::test]
async fn a_panic_restores_the_terminal() {
    let world = World::new();
    let result = on_terminal(&world, "orb", "panic", async |pty| {
        pty.wait_text("a defect in a check").await;
        assert_restored(pty, &Pty::open().mode()).await;
    })
    .await;
    assert_eq!(result, "panic: true\n");
}
