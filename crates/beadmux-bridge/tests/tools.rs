//! `HostTools` with a fake `orb` and a fake `ssh`. The fakes run the command
//! as the real tools do, in a temporary guest with a fake `bdm`. No test can
//! reach a real tool: the paths of the fakes are absolute.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use beadmux_bridge::config::{Target, load};
use beadmux_bridge::tools::HostTools;
use beadmux_bridge::transport::{GuestProgram, OpenError, StatusError, StatusLimits, Transport};
use beadmux_testutil::write_executable;
use tempfile::TempDir;

const KINDS: [&str; 2] = ["orb", "ssh"];
const RUNNING: &str = r#"[{"id":"1","name":"other","state":"stopped"},{"id":"2","name":"vm","image":{"distro":"debian"},"state":"running"}]"#;

/// A host directory with the fakes and a guest home directory.
struct World {
    dir: TempDir,
}

impl World {
    fn new() -> Self {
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
        world.tool(
            "ssh",
            &format!(
                "while :; do case \"$1\" in -*) shift ;; *) break ;; esac; done\n\
                 shift\n{guest} sh -c \"$*\""
            ),
        );
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Writes a fake tool that records its arguments, environment and
    /// directory before `body`.
    fn tool(&self, name: &str, body: &str) {
        let host = self.path("host");
        write_executable(
            host.join(name),
            &format!(
                "#!/bin/sh\necho $$ >> '{host}/pids'\nenv > '{host}/env'\npwd > '{host}/cwd'\n\
                 {{ printf '%s\\n' {name} \"$@\"; echo; }} >> '{host}/calls'\n{body}\n",
                host = host.display()
            ),
        );
    }

    fn bdm(&self, body: &str) {
        write_executable(self.path("guest/bin/bdm"), &format!("#!/bin/sh\n{body}\n"));
    }

    fn login_shell(&self, shell: &str) {
        write_executable(
            self.path("guest/bin/getent"),
            &format!("#!/bin/sh\necho user:x:1:1::/home/user:{shell}\n"),
        );
    }

    fn orb_state(&self, status: &str, list: &str) {
        fs::write(self.path("status"), status).expect("write the file");
        fs::write(self.path("list"), list).expect("write the file");
    }

    fn tools(&self) -> HostTools {
        HostTools::new(self.path("host/orb"), self.path("host/ssh"))
    }

    /// The calls of the fakes: the name of the tool and its arguments.
    fn calls(&self) -> Vec<Vec<String>> {
        let text = fs::read_to_string(self.path("host/calls")).unwrap_or_default();
        text.split_terminator("\n\n")
            .map(|call| call.lines().map(str::to_owned).collect())
            .collect()
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        let path = self.path("guest/home").join(name);
        fs::create_dir_all(&path).expect("make the directory");
        path
    }

    async fn status(&self, kind: &str, directory: &str) -> Result<String, StatusError> {
        self.status_in(kind, directory, Duration::from_secs(60))
            .await
    }

    async fn status_in(
        &self,
        kind: &str,
        directory: &str,
        timeout: Duration,
    ) -> Result<String, StatusError> {
        let limits = StatusLimits {
            timeout,
            max_output: 4096,
        };
        self.tools()
            .status(&target(kind, directory), limits)
            .await
            .map(|out| String::from_utf8(out).expect("UTF-8"))
    }
}

fn target(kind: &str, directory: &str) -> Target {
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

fn reason(result: Result<String, StatusError>) -> String {
    match result.expect_err("a failure") {
        StatusError::Unavailable { reason } => reason,
        other => panic!("not Unavailable: {other:?}"),
    }
}

/// Waits until no process with a recorded id exists. A zombie also counts.
async fn assert_no_child(world: &World) {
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
async fn wait_for(path: &Path) -> String {
    let start = Instant::now();
    loop {
        match fs::read_to_string(path) {
            Ok(text) if text.ends_with('\n') => return text,
            _ => assert!(start.elapsed() < Duration::from_secs(60), "no {path:?}"),
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn status_runs_bdm_in_the_directory_for_each_name() {
    let world = World::new();
    for name in [
        "plain",
        "two  words",
        "it's \"here\"",
        "$(touch pwned)`touch pwned`",
        "a;touch pwned;b",
        "-rf",
        "$HOME/*?[a]{b,c}",
        "~",
        "back\\slash\\\\n\\'!!",
        "ünï#code&|<>",
    ] {
        let path = world.mkdir(name);
        for kind in KINDS {
            for directory in [format!("~/{name}"), path.display().to_string()] {
                assert_eq!(
                    world.status(kind, &directory).await,
                    Ok(format!("{}|ls|--json|", path.display())),
                    "{kind} {directory}"
                );
            }
        }
    }
    assert!(!world.path("guest/home/pwned").exists());
}

#[tokio::test]
async fn status_uses_the_login_shell_of_the_guest() {
    let world = World::new();
    let path = world.mkdir("it's");
    for shell in ["/bin/bash", "/bin/zsh", "/usr/sbin/nologin", "/no/shell"] {
        world.login_shell(shell);
        for kind in KINDS {
            assert_eq!(
                world.status(kind, "~/it's").await,
                Ok(format!("{}|ls|--json|", path.display())),
                "{kind} {shell}"
            );
        }
    }
}

#[tokio::test]
async fn finds_bdm_in_the_directories_of_the_machine_readme() {
    let world = World::new();
    world.mkdir("p");
    fs::create_dir_all(world.path("guest/home/.cargo/bin")).unwrap();
    fs::rename(
        world.path("guest/bin/bdm"),
        world.path("guest/home/.cargo/bin/bdm"),
    )
    .unwrap();
    for kind in KINDS {
        assert!(world.status(kind, "~/p").await.is_ok(), "{kind}");
    }
}

#[tokio::test]
async fn the_calls_have_the_documented_form() {
    let world = World::new();
    world.mkdir("p");
    world.status("orb", "~/p").await.unwrap();
    world.status("ssh", "~/p").await.unwrap();
    let calls = world.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(calls[0], ["orb", "status"]);
    assert_eq!(calls[1], ["orb", "list", "--format", "json"]);
    assert_eq!(calls[2][..6], ["orb", "run", "-m", "vm", "sh", "-c"]);
    assert_eq!(calls[2].len(), 9);
    // No argument is a path that OrbStack could translate.
    assert!(!calls[2][5..].iter().any(|arg| arg.starts_with(['/', '~'])));

    let ssh = &calls[3];
    let host = ssh.iter().position(|arg| arg == "vm").unwrap();
    assert_eq!(ssh.len(), host + 2, "one argument for the guest");
    for option in [
        "-a",
        "-x",
        "-T",
        "-oBatchMode=yes",
        "-oConnectTimeout=30",
        "-oClearAllForwardings=yes",
        "-oControlMaster=no",
        "-oForkAfterAuthentication=no",
        "-oRemoteCommand=none",
    ] {
        assert!(ssh[..host].iter().any(|arg| arg == option), "{option}");
    }
    assert!(!ssh.iter().any(|arg| arg.contains("StrictHostKey")));
}

#[tokio::test]
async fn the_tools_get_no_project_variables_of_the_host() {
    // Cargo sets this variable for each test.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let world = World::new();
    world.mkdir("p");
    for kind in KINDS {
        world.status(kind, "~/p").await.unwrap();
        let env = fs::read_to_string(world.path("host/env")).unwrap();
        for line in env.lines() {
            let name = line.split('=').next().unwrap();
            assert!(
                [
                    "HOME",
                    "PATH",
                    "USER",
                    "LOGNAME",
                    "SHELL",
                    "TMPDIR",
                    "TERM",
                    "COLORTERM",
                    "LANG",
                    "PWD",
                    "OLDPWD",
                    "SHLVL",
                    "_",
                    "SSH_ASKPASS",
                    "SSH_ASKPASS_REQUIRE",
                ]
                .contains(&name)
                    || name.starts_with("LC_")
                    || (kind == "ssh" && name == "SSH_AUTH_SOCK"),
                "{kind}: {name}"
            );
        }
        let cwd = fs::read_to_string(world.path("host/cwd")).unwrap();
        assert_eq!(cwd, "/\n");
    }
}

#[tokio::test]
async fn status_has_no_terminal_and_no_input() {
    let world = World::new();
    world.mkdir("p");
    world.bdm("[ -t 0 ] || [ -t 1 ] || [ -t 2 ] || echo \"none$(cat)\"; echo secret >&2");
    for kind in KINDS {
        assert_eq!(world.status(kind, "~/p").await, Ok("none\n".to_owned()));
    }
}

#[tokio::test]
async fn a_failed_cd_does_not_run_bdm() {
    let world = World::new();
    world.bdm(&format!("touch '{}'", world.path("ran").display()));
    for kind in KINDS {
        for directory in ["~/absent", "/nonexistent/p"] {
            assert_eq!(
                world.status(kind, directory).await,
                Err(StatusError::CommandFailed {
                    code: None,
                    reason: format!("cannot go to the directory {directory}"),
                })
            );
            assert!(matches!(
                world
                    .tools()
                    .open(&target(kind, directory), GuestProgram::Bdm)
                    .await,
                Err(OpenError::CommandFailed { code: None, .. })
            ));
        }
    }
    assert!(!world.path("ran").exists());
}

#[tokio::test]
async fn a_failure_of_bdm_has_its_code_and_no_guest_output() {
    let world = World::new();
    world.mkdir("p");
    for (body, code) in [
        ("exit 1", Some(1)),
        ("exit 2", Some(2)),
        ("exit 97", None),
        ("exit 255", None),
        ("kill -9 $$", None),
    ] {
        world.bdm(&format!(
            "echo secret; echo 'secret Permission denied' >&2; {body}"
        ));
        for kind in KINDS {
            match world.status(kind, "~/p").await.unwrap_err() {
                StatusError::CommandFailed { code: got, reason } => {
                    assert_eq!(got, code, "{kind} {body}");
                    assert!(!reason.contains("secret"), "{reason}");
                    assert!(reason.contains("bdm ls --json"), "{reason}");
                }
                other => panic!("{kind} {body}: {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn a_missing_guest_bdm_is_named() {
    let world = World::new();
    world.mkdir("p");
    fs::remove_file(world.path("guest/bin/bdm")).unwrap();
    for kind in KINDS {
        assert_eq!(
            world.status(kind, "~/p").await,
            Err(StatusError::CommandFailed {
                code: None,
                reason: "no bdm on the PATH of the machine vm".to_owned(),
            })
        );
    }
}

#[tokio::test]
async fn a_missing_tool_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let tools = HostTools::new(dir.path().join("orb"), dir.path().join("ssh"));
    for (kind, package) in [("orb", "OrbStack"), ("ssh", "OpenSSH")] {
        let target = target(kind, "/p");
        let status = tools.status(&target, StatusLimits::default()).await;
        let open = tools.open(&target, GuestProgram::Shell).await;
        for text in [
            status.unwrap_err().to_string(),
            open.unwrap_err().to_string(),
        ] {
            assert!(text.contains("is not on this host"), "{text}");
            assert!(text.contains(package), "{text}");
        }
    }
}

#[tokio::test]
async fn an_ssh_failure_has_a_useful_reason() {
    let world = World::new();
    for (message, part) in [
        (
            "me@vm: Permission denied (publickey).",
            "login was rejected",
        ),
        ("Host key verification failed.", "host key is not accepted"),
        (
            "ssh: Could not resolve hostname vm: Name or service not known",
            "cannot find the host vm",
        ),
        (
            "ssh: connect to host vm port 22: Connection refused",
            "refused the connection",
        ),
        (
            "ssh: connect to host vm port 22: Connection timed out",
            "did not answer",
        ),
        ("secret", "could not connect or lost the connection"),
    ] {
        world.tool("ssh", &format!("echo '{message}' >&2; exit 255"));
        let reason = reason(world.status("ssh", "~/p").await);
        assert!(reason.contains(part), "{reason}");
        assert!(!reason.contains("secret"), "{reason}");
    }
}

#[tokio::test]
async fn a_stopped_machine_gets_no_command() {
    let world = World::new();
    for (status, list) in [
        ("echo Running", r#"[{"name":"vm","state":"stopped"}]"#),
        // `orb list` starts OrbStack, so the test must not see that call.
        ("echo Stopped; exit 1", RUNNING),
    ] {
        world.orb_state(status, list);
        assert_eq!(world.status("orb", "~/p").await, Err(StatusError::Stopped));
    }
    assert_eq!(
        world.calls(),
        [
            vec!["orb", "status"],
            vec!["orb", "list", "--format", "json"],
            vec!["orb", "status"],
        ]
    );
}

#[tokio::test]
async fn an_unknown_state_is_not_stopped() {
    let world = World::new();
    for (status, list, part) in [
        (
            "echo Running",
            r#"[{"name":"vm2","state":"stopped"}]"#,
            "no machine vm",
        ),
        ("echo Running", "[]", "no machine vm"),
        (
            "echo Running",
            r#"[{"name":"vm","state":"paused"}]"#,
            "not running and not stopped",
        ),
        ("echo Running", "NAME STATE", "new format"),
        ("echo Running", r#"[{"name":"vm"}]"#, "new format"),
        ("echo Starting; exit 2", RUNNING, "not ready"),
        ("echo broken >&2; exit 1", RUNNING, "not ready"),
    ] {
        world.orb_state(status, list);
        let reason = reason(world.status("orb", "~/p").await);
        assert!(reason.contains(part), "{status} {list}: {reason}");
    }
    assert!(!world.calls().iter().any(|call| call[1] == "run"));
}

#[tokio::test]
async fn too_much_output_stops_the_request() {
    let world = World::new();
    world.mkdir("p");
    world.bdm("while :; do echo 0123456789; done");
    for kind in KINDS {
        assert_eq!(
            world.status(kind, "~/p").await,
            Err(StatusError::OutputTooLarge)
        );
    }
    // A large stderr is not an error.
    world.bdm("head -c 300000 /dev/zero >&2; echo '[]'");
    for kind in KINDS {
        assert_eq!(world.status(kind, "~/p").await, Ok("[]\n".to_owned()));
    }
    assert_no_child(&world).await;
}

#[tokio::test]
async fn a_timeout_leaves_no_child_and_no_grandchild() {
    for kind in KINDS {
        let world = World::new();
        let body = format!(
            "sleep 300 & echo $! >> '{}'; wait",
            world.path("host/pids").display()
        );
        world.tool(kind, &body);
        assert_eq!(
            world
                .status_in(kind, "~/p", Duration::from_secs(2))
                .await
                .unwrap_err(),
            StatusError::TimedOut
        );
        assert_no_child(&world).await;
    }
}

#[tokio::test]
async fn a_cancelled_request_leaves_no_child() {
    for kind in KINDS {
        let world = World::new();
        let started = world.path("host/started");
        world.tool(
            kind,
            &format!("echo x > '{}'; sleep 300; exit 1", started.display()),
        );
        let request = world.status(kind, "~/p");
        tokio::select! {
            result = request => panic!("{result:?}"),
            _ = wait_for(&started) => {}
        }
        assert_no_child(&world).await;
    }
}

#[tokio::test]
async fn a_grandchild_that_keeps_the_pipes_does_not_delay_the_reply() {
    let world = World::new();
    world.tool(
        "ssh",
        &format!(
            "sleep 300 & echo $! >> '{}'; echo '[]'",
            world.path("host/pids").display()
        ),
    );
    assert_eq!(world.status("ssh", "~/p").await, Ok("[]\n".to_owned()));
    assert_no_child(&world).await;
}

/// macOS has no `setsid` program.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_process_outside_the_group_does_not_delay_the_reply() {
    let world = World::new();
    let pid = world.path("host/daemon");
    world.tool(
        "ssh",
        &format!(
            "setsid sh -c 'echo $$ > \"{0}\"; exec sleep 300' &\n\
             while ! [ -s '{0}' ]; do sleep 0.01; done; echo '[]'",
            pid.display()
        ),
    );
    let reply = world.status("ssh", "~/p").await;
    let pid = wait_for(&pid).await.trim().parse().unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    assert_eq!(reply, Ok("[]\n".to_owned()));
}

/// Not a test of its own: `on_terminal` starts it again with a terminal. The
/// variable has the directory of the world, the transport and the program.
#[tokio::test]
async fn interactive_helper() {
    let Ok(args) = std::env::var("BRIDGE_TEST_OPEN") else {
        return;
    };
    let [root, kind, program] = args.split('\n').collect::<Vec<_>>()[..] else {
        panic!("bad arguments: {args}");
    };
    let root = Path::new(root);
    let program = match program {
        "bdm" => GuestProgram::Bdm,
        _ => GuestProgram::Shell,
    };
    let result = HostTools::new(root.join("host/orb"), root.join("host/ssh"))
        .open(&target(kind, "~/it's"), program)
        .await;
    fs::write(root.join("result"), format!("{result:?}\n")).unwrap();
}

/// Runs `open` in a process with a new pseudoterminal as its stdio. Gives
/// the terminal to `operate` and returns the result of `open` as text.
async fn on_terminal(
    world: &World,
    kind: &str,
    program: &str,
    operate: impl AsyncFnOnce(&mut fs::File),
) -> String {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

    let _ = fs::remove_file(world.path("result"));
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("open a pseudoterminal");
    grantpt(&master).expect("grant the terminal");
    unlockpt(&master).expect("unlock the terminal");
    let name = ptsname(&master, Vec::new()).expect("the name of the terminal");
    let slave = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(name.to_str().expect("UTF-8"))
        .expect("open the terminal");
    let mut child = Command::new(std::env::current_exe().expect("the test program"))
        .args(["--exact", "interactive_helper", "--nocapture"])
        .env(
            "BRIDGE_TEST_OPEN",
            format!("{}\n{kind}\n{program}", world.dir.path().display()),
        )
        .stdin(Stdio::from(slave.try_clone().expect("copy the descriptor")))
        .stdout(Stdio::from(slave.try_clone().expect("copy the descriptor")))
        .stderr(Stdio::from(slave))
        .spawn()
        .expect("start the helper");
    let mut master = fs::File::from(master);
    // The output must not fill the buffer of the terminal.
    let mut output = master.try_clone().expect("copy the descriptor");
    std::thread::spawn(move || {
        let mut buffer = [0; 1024];
        while output.read(&mut buffer).is_ok_and(|n| n > 0) {}
    });
    operate(&mut master).await;
    let result = wait_for(&world.path("result")).await;
    assert!(child.wait().expect("wait for the helper").success());
    result
}

#[tokio::test]
async fn open_gives_the_terminal_to_the_guest() {
    let world = World::new();
    let project = world.mkdir("it's");
    let seen = world.path("seen");
    // The program reports its terminal, then a new size and one line of input.
    let body = format!(
        "[ -t 0 ] && [ -t 1 ] && [ -t 2 ] || exit 9\n\
         {{ pwd; stty size; }} > '{seen}.t'; mv '{seen}.t' '{seen}.1'; read line\n\
         {{ echo \"$line\"; stty size; }} > '{seen}.t'; mv '{seen}.t' '{seen}.2'; exit $line",
        seen = seen.display()
    );
    let size = |rows, cols| rustix::termios::Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    world.bdm(&body);
    for kind in KINDS {
        for (program, input, expected) in [
            ("bdm", "0", "Ok(())"),
            ("bdm", "3", "CommandFailed { code: Some(3)"),
            ("shell", "255", "Ok(())"),
        ] {
            for part in ["1", "2"] {
                let _ = fs::remove_file(seen.with_extension(part));
            }
            let result = on_terminal(&world, kind, program, async |terminal| {
                if program == "shell" {
                    // The guest shell is a real sh: start the program in it.
                    terminal.write_all(b"bdm; exit 255\n").unwrap();
                }
                let first = wait_for(&seen.with_extension("1")).await;
                assert!(first.starts_with(&format!("{}\n", project.display())));
                rustix::termios::tcsetwinsize(&*terminal, size(33, 99)).unwrap();
                terminal.write_all(format!("{input}\n").as_bytes()).unwrap();
                let second = wait_for(&seen.with_extension("2")).await;
                assert_eq!(second, format!("{input}\n33 99\n"));
            })
            .await;
            assert!(result.contains(expected), "{kind} {program}: {result}");
        }
    }
    let last = world.calls().pop().unwrap();
    assert!(last.contains(&"-t".to_owned()), "{last:?}");
    assert!(last.contains(&"-a".to_owned()), "{last:?}");
    assert!(!last.iter().any(|arg| arg.contains("BatchMode")));
}

#[tokio::test]
async fn an_interrupt_during_the_connection_returns_to_the_caller() {
    let world = World::new();
    for kind in KINDS {
        world.tool(kind, "kill -INT $PPID; kill -QUIT $PPID; exit 255");
        let result = on_terminal(&world, kind, "shell", async |_| {}).await;
        assert!(result.contains("Unavailable"), "{kind}: {result}");
    }
}
