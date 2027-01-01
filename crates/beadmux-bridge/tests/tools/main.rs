//! `HostTools` with a fake `orb` and a fake `ssh`. The fakes run the command
//! as the real tools do, in a temporary guest with a fake `bdm`. No test can
//! reach a real tool: the paths of the fakes are absolute.

mod bridge;
mod world;

use std::fs;
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use beadmux_bridge::config::GuestDirectory;
use beadmux_bridge::tools::HostTools;
use beadmux_bridge::transport::{
    GuestProgram, LimitsFrom, OpenError, RunsFrom, RunsReply, StatusError, StatusLimits, Transport,
};

use self::world::{Controlling, Pty, RUNNING, World, assert_no_child, machine, target, wait_for};

const KINDS: [&str; 2] = ["orb", "ssh"];
fn reason(result: Result<String, StatusError>) -> String {
    match result.expect_err("a failure") {
        StatusError::Unavailable { reason } => reason,
        other => panic!("not Unavailable: {other:?}"),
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

#[test]
fn the_guest_can_replace_bdm_while_it_runs() {
    use std::io::{self, Read, Write};

    // The test harness writes to stdout. Use stderr for the ready signal.
    const HELPER: &str = "BRIDGE_TEST_RUNNING_BDM";
    if std::env::var_os(HELPER).is_some() {
        io::stderr().write_all(b"ready").unwrap();
        let mut command = [0];
        io::stdin().read_exact(&mut command).unwrap();
        assert_eq!(&command, b"q");
        return;
    }

    let world = World::new();
    let bdm = world.path("guest/bin/bdm");
    // Linux keeps a native executable busy for the whole run.
    let copy = Command::new("/bin/cp")
        .arg(std::env::current_exe().unwrap())
        .arg(&bdm)
        .status()
        .unwrap();
    assert!(copy.success());
    let mut running = Command::new(&bdm)
        .args([
            "--exact",
            "the_guest_can_replace_bdm_while_it_runs",
            "--nocapture",
        ])
        .env(HELPER, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0; 5];
    running
        .stderr
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(&ready, b"ready");

    world.bdm("exit 2");
    let replacement = Command::new(&bdm).arg("resources").output().unwrap();
    assert_eq!(replacement.status.code(), Some(2));
    assert!(running.try_wait().unwrap().is_none());
    running.stdin.as_mut().unwrap().write_all(b"q").unwrap();
    assert!(running.wait().unwrap().success());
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

const LIMIT: Duration = Duration::from_secs(60);

#[tokio::test]
async fn one_connection_gives_the_agents_the_bead_counts_and_the_runs() {
    let world = World::new();
    let path = world.mkdir("it's");
    for kind in KINDS {
        let before = world.calls().len();
        let reply = world.reply_in(kind, "~/it's", LIMIT).await.unwrap();
        let output = |command| format!("{}|{command}|--json|", path.display()).into_bytes();
        assert_eq!(reply.agents, output("ls"));
        assert_eq!(reply.beads, Ok(output("beads")));
        assert_eq!(reply.runs, Ok(RunsReply::Runs(output("run|summary"))));
        let calls = world.calls().split_off(before);
        let connections = calls
            .iter()
            .filter(|call| call[0] == "ssh" || call[1] == "run");
        assert_eq!(connections.count(), 1, "{calls:?}");
    }
}

#[tokio::test]
async fn a_failure_of_the_bead_counts_keeps_the_agents() {
    let world = World::new();
    world.mkdir("p");
    for (body, code, reason) in [
        // An older guest.
        ("exit 2", Some(2), "`bdm beads --json` had exit code 2"),
        ("exit 1", Some(1), "`bdm beads --json` had exit code 1"),
        (
            "kill -9 $$",
            None,
            "`bdm beads --json` stopped with an error",
        ),
    ] {
        world.bdm(&format!(
            "case $1 in ls) echo '[]'; exit ;; run) echo '{{}}'; exit ;; esac\n\
             echo secret; echo secret >&2; {body}"
        ));
        for kind in KINDS {
            let reply = world.reply_in(kind, "~/p", LIMIT).await.unwrap();
            assert_eq!(reply.agents, b"[]\n");
            let reason = reason.to_owned();
            assert_eq!(
                reply.beads,
                Err(StatusError::CommandFailed { code, reason }),
                "{kind}"
            );
            // One failure does not hide the other values.
            assert_eq!(reply.runs, Ok(RunsReply::Runs(b"{}\n".to_vec())), "{kind}");
        }
    }
}

#[tokio::test]
async fn a_failure_of_the_runs_keeps_the_agents_and_the_beads() {
    let world = World::new();
    world.mkdir("p");
    let failed = |code, reason: &str| {
        Err(StatusError::CommandFailed {
            code,
            reason: reason.to_owned(),
        })
    };
    for (run, course, runs) in [
        (
            "exit 1",
            "exit 0",
            failed(Some(1), "`bdm run summary --json` had exit code 1"),
        ),
        (
            "kill -9 $$",
            "exit 0",
            failed(None, "`bdm run summary --json` stopped with an error"),
        ),
        // Older guests.
        (
            "exit 2",
            "echo old; exit",
            Ok(RunsReply::Voyages(b"old\n".to_vec())),
        ),
        (
            "exit 2",
            "exit 1",
            failed(Some(1), "`bdm course summary --json` had exit code 1"),
        ),
        ("exit 2", "exit 2", Ok(RunsReply::Unsupported)),
    ] {
        world.bdm(&format!(
            "case $1 in run) echo secret >&2; {run} ;; course) {course} ;; *) echo \"$1\" ;; esac"
        ));
        for kind in KINDS {
            let reply = world.reply_in(kind, "~/p", LIMIT).await.unwrap();
            assert_eq!(reply.agents, b"ls\n");
            assert_eq!(reply.beads, Ok(b"beads\n".to_vec()));
            assert_eq!(reply.runs, runs, "{kind} {run} {course}");
        }
    }
}

/// The caller tells what an older guest does not know.
#[tokio::test]
async fn a_known_older_guest_gets_no_unknown_command() {
    let world = World::new();
    world.mkdir("p");
    let log = world.path("guest/log");
    world.bdm(&format!(
        "echo \"$*\" >> '{}'; [ \"$1\" != run ] || exit 2; echo \"$1\"",
        log.display()
    ));
    let voyages = RunsReply::Voyages(b"course\n".to_vec());
    for (from, runs, commands) in [
        (
            RunsFrom::Voyages,
            voyages,
            "ls --json\nbeads --json\ncourse summary --json\n",
        ),
        (
            RunsFrom::Nothing,
            RunsReply::Unsupported,
            "ls --json\nbeads --json\n",
        ),
    ] {
        for kind in KINDS {
            let _ = fs::remove_file(&log);
            let reply = world.reply_from(kind, "~/p", from, LIMIT).await.unwrap();
            assert_eq!(reply.beads, Ok(b"beads\n".to_vec()));
            assert_eq!(reply.runs, Ok(runs.clone()), "{kind}");
            assert_eq!(fs::read_to_string(&log).unwrap(), commands, "{kind}");
        }
    }
}

#[tokio::test]
async fn the_commands_have_one_limit_of_time_and_of_output() {
    for kind in KINDS {
        let world = World::new();
        world.mkdir("p");
        let pids = world.path("host/pids").display().to_string();
        world.bdm(&format!(
            "if [ \"$1\" = ls ]; then echo '[]'; exit; fi\necho $$ >> '{pids}'; exec sleep 300"
        ));
        let limit = Duration::from_secs(3);
        let reply = world.reply_in(kind, "~/p", limit).await.unwrap();
        assert_eq!(reply.agents, b"[]\n");
        assert_eq!(reply.beads, Err(StatusError::TimedOut));
        assert_eq!(reply.runs, Err(StatusError::TimedOut));
        assert_no_child(&world).await;

        // Each output is below the limit of 4096 bytes, but not the sum.
        world.bdm("head -c 3000 /dev/zero | tr '\\0' ' '");
        let reply = world.reply_in(kind, "~/p", LIMIT).await.unwrap();
        assert_eq!(reply.agents.len(), 3000);
        assert_eq!(reply.beads, Err(StatusError::OutputTooLarge));
    }
}

#[tokio::test]
async fn a_failure_of_the_agents_does_not_run_the_bead_counts() {
    let world = World::new();
    world.mkdir("p");
    let ran = world.path("ran");
    world.bdm(&format!(
        "[ \"$1\" = ls ] && exit 1; touch '{}'",
        ran.display()
    ));
    for kind in KINDS {
        assert!(world.reply_in(kind, "~/p", LIMIT).await.is_err());
    }
    assert!(!ran.exists());
}

/// Asks for the resources of the machine with `directories`.
async fn resources(world: &World, kind: &str, directories: &[&str]) -> Result<String, StatusError> {
    let limits = StatusLimits {
        timeout: LIMIT,
        max_output: 4096,
    };
    let (tools, machine) = (world.tools(), machine(kind));
    let directories = guest_paths(directories);
    let reply = tools.resources(&machine, &directories, limits);
    reply
        .await
        .map(|out| String::from_utf8(out).expect("UTF-8"))
}

/// Asks for the usage limits of the machine with `directories`.
async fn capacity(
    world: &World,
    kind: &str,
    directories: &[&str],
    from: LimitsFrom,
    timeout: Duration,
) -> Result<String, StatusError> {
    let limits = StatusLimits {
        timeout,
        max_output: 4096,
    };
    let (tools, machine) = (world.tools(), machine(kind));
    let directories = guest_paths(directories);
    let reply = tools.capacity(&machine, &directories, from, limits);
    reply
        .await
        .map(|out| String::from_utf8(out).expect("UTF-8"))
}

fn guest_paths(directories: &[&str]) -> Vec<GuestDirectory> {
    let paths = directories.iter().map(|directory| (*directory).to_owned());
    paths
        .map(|path| path.try_into().expect("a good directory"))
        .collect()
}

#[tokio::test]
async fn one_connection_gives_the_resources_for_each_directory() {
    let world = World::new();
    world.bdm(r#"echo noise >&2; printf '%s|' "$PWD" "$@"; echo"#);
    let home = world.path("guest/home").display().to_string();
    for kind in KINDS {
        let before = world.calls().len();
        // An absent directory does not stop the request.
        let directories = ["~/it's", "/absent/$(touch pwned) `x`", "~/-rf"];
        assert_eq!(
            resources(&world, kind, &directories).await,
            Ok(format!(
                "/|resources|--json|-C|{home}/it's|\n\
                 /|resources|--json|-C|/absent/$(touch pwned) `x`|\n\
                 /|resources|--json|-C|{home}/-rf|\n"
            ))
        );
        let calls = world.calls().split_off(before);
        let connections = calls
            .iter()
            .filter(|call| call[0] == "ssh" || call[1] == "run");
        assert_eq!(connections.count(), 1, "{calls:?}");
    }
}

#[tokio::test]
async fn one_command_gives_the_limits_and_only_a_question_asks_codex() {
    let world = World::new();
    world.bdm(r#"echo noise >&2; printf '%s|' "$PWD" "$@"; echo"#);
    let project = world.mkdir("it's").display().to_string();
    let absent = world.path("guest/home/b").display().to_string();
    for kind in KINDS {
        for (directories, used) in [
            // The first directory that exists.
            (["~/absent", "~/it's", "~/it's"], &project),
            (["/absent", "~/a", "~/b"], &absent),
        ] {
            for (from, option) in [
                (LimitsFrom::Store, "--cached|"),
                (LimitsFrom::Providers, ""),
            ] {
                assert_eq!(
                    capacity(&world, kind, &directories, from, LIMIT).await,
                    Ok(format!("/|capacity|--json|{option}-C|{used}|\n"))
                );
            }
        }
    }
}

#[tokio::test]
async fn a_failure_of_the_limits_has_its_code_and_starts_no_machine() {
    let world = World::new();
    let ask = LimitsFrom::Providers;
    for (body, code) in [
        ("exit 2", Some(2)),
        ("exit 1", Some(1)),
        ("kill -9 $$", None),
    ] {
        world.bdm(&format!("echo secret; echo secret >&2; {body}"));
        for kind in KINDS {
            let reply = capacity(&world, kind, &["~/p"], ask, LIMIT).await;
            let Err(StatusError::CommandFailed { code: got, reason }) = reply else {
                panic!("{kind} {body}: {reply:?}");
            };
            assert_eq!(got, code, "{kind} {body}");
            assert!(reason.starts_with("`bdm capacity --json`"), "{reason}");
        }
    }
    let pids = world.path("host/pids").display().to_string();
    world.bdm(&format!("echo $$ >> '{pids}'; exec sleep 300"));
    for kind in KINDS {
        let reply = capacity(&world, kind, &["~/p"], ask, Duration::from_secs(3)).await;
        assert_eq!(reply, Err(StatusError::TimedOut));
    }
    assert_no_child(&world).await;

    let runs = |world: &World| world.calls().iter().filter(|call| call[1] == "run").count();
    let before = runs(&world);
    world.orb_state("echo Running", r#"[{"name":"vm","state":"stopped"}]"#);
    let reply = capacity(&world, "orb", &["~/p"], ask, LIMIT).await;
    assert_eq!(reply, Err(StatusError::Stopped));
    assert_eq!(runs(&world), before);
}

#[tokio::test]
async fn the_resources_of_a_stopped_machine_start_nothing() {
    let world = World::new();
    world.orb_state("echo Running", r#"[{"name":"vm","state":"stopped"}]"#);
    assert_eq!(
        resources(&world, "orb", &["~/p"]).await,
        Err(StatusError::Stopped)
    );
    world.orb_state("echo Stopped; exit 1", RUNNING);
    assert_eq!(
        resources(&world, "orb", &["~/p"]).await,
        Err(StatusError::Stopped)
    );
    assert!(!world.calls().iter().any(|call| call[1] == "run"));
}

#[tokio::test]
async fn an_older_guest_gives_the_code_of_an_unknown_command() {
    let world = World::new();
    world.bdm("echo secret; echo \"error: unrecognized subcommand 'resources'\" >&2; exit 2");
    for kind in KINDS {
        assert_eq!(
            resources(&world, kind, &["~/a", "~/b"]).await,
            Err(StatusError::CommandFailed {
                code: Some(2),
                reason: "`bdm resources --json` had exit code 2".to_owned(),
            })
        );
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
        let status = tools
            .status(&target, RunsFrom::Any, StatusLimits::default())
            .await;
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
            "sleep 300 & echo $! >> '{}'; printf '[]\\n\\036'",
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
             while ! [ -s '{0}' ]; do sleep 0.01; done; printf '[]\\n\\036'",
            pid.display()
        ),
    );
    let reply = world.status("ssh", "~/p").await;
    let pid = wait_for(&pid).await.trim().parse().unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    assert_eq!(reply, Ok("[]\n".to_owned()));
}

/// Not a test of its own: [`Pty::command`] starts it again. The argument after
/// `--` has the controlling terminal, the program and its arguments.
#[test]
fn session_helper() {
    use std::os::unix::process::CommandExt;

    let Some(text) = std::env::args().skip_while(|arg| arg != "--").nth(1) else {
        return;
    };
    let mut call = text.split('\n');
    let controlling = call.next().unwrap();
    rustix::process::setsid().unwrap();
    if controlling == format!("{:?}", Controlling::Pty) {
        rustix::process::ioctl_tiocsctty(std::io::stdin()).unwrap();
    }
    let stdout = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    let err = Command::new(call.next().unwrap())
        .args(call)
        .stdout(stdout)
        .exec();
    panic!("cannot start the program: {err}");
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
    if program == "panic" {
        let result = bridge::panic_helper().await;
        fs::write(root.join("result"), format!("{result}\n")).unwrap();
        return;
    }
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
    operate: impl AsyncFnOnce(&Pty),
) -> String {
    let _ = fs::remove_file(world.path("result"));
    let terminal = Pty::open();
    let program_path = std::env::current_exe().expect("the test program");
    let call = [
        program_path.to_str().expect("UTF-8"),
        "--exact",
        "interactive_helper",
        "--nocapture",
    ];
    let mut child = terminal
        .command(Controlling::None, &call)
        .env(
            "BRIDGE_TEST_OPEN",
            format!("{}\n{kind}\n{program}", world.dir.path().display()),
        )
        .spawn()
        .expect("start the helper");
    operate(&terminal).await;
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
                    terminal.send("bdm; exit 255\n");
                }
                let first = wait_for(&seen.with_extension("1")).await;
                assert!(first.starts_with(&format!("{}\n", project.display())));
                terminal.resize(33, 99);
                terminal.send(&format!("{input}\n"));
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
