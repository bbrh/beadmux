//! `bdm run-checks`: runs the checks of a deliver run in the sandbox of a
//! validation session (ARCHITECTURE 8.21).
//!
//! The agent of the session starts this command, so the model does not copy
//! results. The command reads the check list that `bdm` put in the result
//! directory of the session, runs each command as argv elements without a
//! shell, and writes the results file after each check.
//!
//! Each check runs in the slot of the machine for heavy commands
//! (ARCHITECTURE 8.31). The time limit of the check starts after the wait.
//!
//! The commands run code of agents. Thus the command first examines that it
//! is in a sandbox, and refuses to run a check outside one. The results are
//! a report of a sandboxed session, not a proof: `bdm` on the host compares
//! them with its own record.

use std::io::{self, Read};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use beadmux_core::agent::hook::SESSION_ENV;
use beadmux_core::config::CheckConfig;
use beadmux_core::delegate::deliver::{CheckEntry, CheckExit, CheckReport, CheckRequest};
use beadmux_core::heavy::{self, Slot, Step, Waiter};
use beadmux_core::memory::free_memory;
use beadmux_core::{HeavyConfig, Paths, is_valid_session_name, strip_ansi};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

/// The part of the output that the results file keeps, in bytes.
const OUTPUT_LIMIT: usize = 8 * 1024;
/// The part of the raw output that stays in memory, in bytes.
const RAW_LIMIT: usize = 64 * 1024;
/// The time between two looks at a command that runs.
const POLL: Duration = Duration::from_millis(20);
/// The wait for the end of the output after the end of a command. A process
/// that left the process group can hold the output open.
const OUTPUT_WAIT: Duration = Duration::from_secs(2);

/// Runs the checks of the session that `BDM_SESSION` names. The exit code
/// is 0 when the results file is complete, also when a check failed.
pub fn run() -> ExitCode {
    match run_session() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("bdm run-checks: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_session() -> anyhow::Result<()> {
    let session = std::env::var(SESSION_ENV).unwrap_or_default();
    if !is_valid_session_name(&session) {
        bail!("this command runs only in a validation session of bdm");
    }
    let paths = Paths::from_env()?;
    check_sandbox(&paths.session_plan_file(&session))?;
    let dir = paths.session_result_dir(&session);
    let request = CheckRequest::read(&dir)?
        .context("the session has no list of checks. It is not a validation session")?;
    run_all(&request, &dir, &SlotSource::find(&paths))?;
    println!("The results of all checks are in the results file of the session {session}.");
    Ok(())
}

/// Refuses to run outside a sandbox. Each sandbox of `bdm` refuses writes to
/// the plan file of the session, which is outside the result directory. The
/// test opens the file for a write and changes nothing.
fn check_sandbox(plan: &Path) -> anyhow::Result<()> {
    match std::fs::OpenOptions::new().write(true).open(plan) {
        Ok(_) => bail!("this process is not in a sandbox, so bdm runs no check"),
        Err(_) => Ok(()),
    }
}

/// Where a check gets the slot for heavy commands.
enum SlotSource<'a> {
    /// The slot files and their limits.
    Machine(&'a Paths, HeavyConfig),
    /// The checks run without a slot of their own.
    None,
}

impl<'a> SlotSource<'a> {
    /// The slot prevents an overload, and is not a condition for a result.
    /// Thus the checks also run when the slot files cannot open.
    fn find(paths: &'a Paths) -> Self {
        if heavy::in_slot() {
            return Self::None;
        }
        match heavy::limits(paths) {
            Ok(limits) => Self::Machine(paths, limits),
            Err(error) => {
                eprintln!("bdm run-checks: the checks run without the heavy slot: {error}");
                Self::None
            }
        }
    }

    /// Waits for the slot. A validation runs in the background, so a check
    /// can wait longer than `bdm heavy`: as long as its own time limit. `Err`
    /// gives the reason why the check must not run.
    fn wait(&self, check: &CheckConfig) -> Result<Option<Slot>, String> {
        let Self::Machine(paths, limits) = self else {
            return Ok(None);
        };
        let longest = Duration::from_secs(check.timeout_secs.max(limits.max_wait_secs).into());
        let mut waiter = Waiter::new(paths, limits.clone(), longest, free_memory);
        loop {
            match waiter.step().map_err(|error| error.to_string())? {
                Step::Ready(slot) => return Ok(Some(slot)),
                Step::GiveUp(held) => {
                    let waited = longest.as_secs();
                    return Err(format!("no heavy slot after {waited} seconds: {held}"));
                }
                Step::Wait { news, pause } => {
                    if let Some(held) = news {
                        println!("{}: waits: {held}", check.name);
                    }
                    std::thread::sleep(pause);
                }
            }
        }
    }
}

/// Runs the checks of `request` in their order, and writes the report to
/// `dir` before the first check and after each check. A check that changes
/// the worktree stops the later checks: they would examine other files than
/// the files of the commit.
fn run_all(request: &CheckRequest, dir: &Path, slots: &SlotSource<'_>) -> anyhow::Result<()> {
    let mut report = CheckReport {
        version: request.version,
        run: request.run.clone(),
        commit: request.commit.clone(),
        complete: false,
        checks: Vec::new(),
    };
    report.write(dir)?;
    let mut problem = tree_problem(&request.worktree, &request.commit);
    for check in &request.checks {
        let mut entry = match &problem {
            None => run_check(check, &request.worktree, slots),
            Some(reason) => entry(
                check,
                CheckExit::NotRun {
                    reason: format!("the worktree is not at the commit: {reason}"),
                },
            ),
        };
        if problem.is_none() {
            problem = tree_problem(&request.worktree, &request.commit);
            entry.changed_tree = problem.clone();
        }
        println!("{}: {}", check.name, exit_text(&entry.exit));
        report.checks.push(entry);
        report.write(dir)?;
    }
    report.complete = true;
    report.write(dir)?;
    Ok(())
}

fn entry(check: &CheckConfig, exit: CheckExit) -> CheckEntry {
    CheckEntry {
        name: check.name.clone(),
        command: check.command.clone(),
        exit,
        changed_tree: None,
        duration_ms: None,
        output: None,
    }
}

fn exit_text(exit: &CheckExit) -> String {
    match exit {
        CheckExit::Code { code } => format!("exit code {code}"),
        CheckExit::Signal { signal } => format!("signal {signal}"),
        CheckExit::TimedOut => "stopped at the time limit".to_owned(),
        CheckExit::NotStarted { error } => format!("did not start: {error}"),
        CheckExit::NotRun { reason } => format!("not run: {reason}"),
    }
}

/// Why the tracked files in `worktree` are not the files of `commit`.
fn tree_problem(worktree: &Path, commit: &str) -> Option<String> {
    let git = |args: &[&str]| -> Result<String, String> {
        let output = Command::new("git")
            .arg("--no-optional-locks")
            .args(args)
            .current_dir(worktree)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("cannot run git: {error}"))?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(format!("git {} failed: {}", args[0], error.trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let head = match git(&["rev-parse", "HEAD"]) {
        Ok(head) => head,
        Err(error) => return Some(error),
    };
    if head != commit {
        return Some(format!("HEAD is at {head}"));
    }
    match git(&["status", "--porcelain", "--untracked-files=no"]) {
        Ok(changes) if changes.is_empty() => None,
        Ok(changes) => Some(format!(
            "{} tracked files have a change",
            changes.lines().count()
        )),
        Err(error) => Some(error),
    }
}

/// Runs the command of `check` in `worktree` and waits for its end, at most
/// for its time limit. The time limit starts when the command has the slot.
fn run_check(check: &CheckConfig, worktree: &Path, slots: &SlotSource<'_>) -> CheckEntry {
    let mut slot = match slots.wait(check) {
        Ok(slot) => slot,
        Err(reason) => return entry(check, CheckExit::NotRun { reason }),
    };
    let started = Instant::now();
    let limit = Duration::from_secs(u64::from(check.timeout_secs));
    let (exit, output) = match start(&check.command, worktree, slot.as_mut()) {
        Ok((child, output)) => {
            let exit = wait(child, started + limit);
            (exit, Some(output))
        }
        Err(error) => {
            let error = error.to_string();
            (CheckExit::NotStarted { error }, None)
        }
    };
    CheckEntry {
        duration_ms: output
            .is_some()
            .then(|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
        output: output.map(|output| output_text(&output.end())),
        ..entry(check, exit)
    }
}

/// The end of the output of a command that a thread reads.
struct Output {
    bytes: Arc<Mutex<Vec<u8>>>,
    /// Gives an error when the thread has read all output.
    done: Receiver<()>,
}

impl Output {
    fn read(mut reader: impl Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (sender, done) = channel::<()>();
        let shared = Arc::clone(&bytes);
        std::thread::spawn(move || {
            // The drop of the sender at the end of the thread gives the sign.
            let _sender = sender;
            let mut buffer = [0; 8 * 1024];
            loop {
                let count = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let mut bytes = shared.lock().unwrap_or_else(PoisonError::into_inner);
                bytes.extend_from_slice(&buffer[..count]);
                // A long output does not fill the memory.
                if bytes.len() > 2 * RAW_LIMIT {
                    let old = bytes.len() - RAW_LIMIT;
                    bytes.drain(..old);
                }
            }
        });
        Self { bytes, done }
    }

    /// The end of the output, after a wait of at most [`OUTPUT_WAIT`].
    fn end(&self) -> Vec<u8> {
        let _ = self.done.recv_timeout(OUTPUT_WAIT);
        let bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        bytes.clone()
    }
}

/// Starts `command` in its own process group, with stdout and stderr in one
/// pipe. No shell reads the arguments.
fn start(
    command: &[String],
    worktree: &Path,
    slot: Option<&mut Slot>,
) -> io::Result<(Child, Output)> {
    let Some((program, args)) = command.split_first() else {
        return Err(io::Error::other("the command is empty"));
    };
    // A relative path is relative to the worktree. The standard library does
    // not say which directory it uses for one.
    let program = if program.contains('/') {
        worktree.join(program)
    } else {
        PathBuf::from(program)
    };
    let (reader, writer) = io::pipe()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(worktree)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0);
    let child = match slot {
        Some(slot) => slot.spawn(&mut command)?,
        None => command.spawn()?,
    };
    // `command` has the write end of the pipe.
    drop(command);
    Ok((child, Output::read(reader)))
}

/// Waits for the end of `child` until `deadline`, and then stops its process
/// group: no process of a check runs during the next check.
fn wait(mut child: Child, deadline: Instant) -> CheckExit {
    let not_run = |error: &dyn std::fmt::Display| CheckExit::NotRun {
        reason: format!("cannot wait for the command: {error}"),
    };
    let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
        return not_run(&"the process has no id");
    };
    // `NOWAIT` keeps the process id, so the group below is the right one.
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
    let timed_out = loop {
        match waitid(WaitId::Pid(pid), options) {
            Ok(Some(_)) => break false,
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => {
                let _ = kill_process_group(pid, Signal::KILL);
                let _ = child.wait();
                return not_run(&error);
            }
        }
        if Instant::now() >= deadline {
            break true;
        }
        std::thread::sleep(POLL);
    };
    // The group can be empty already.
    let _ = kill_process_group(pid, Signal::KILL);
    match child.wait() {
        _ if timed_out => CheckExit::TimedOut,
        Err(error) => not_run(&error),
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) => CheckExit::Code { code },
            (None, Some(signal)) => CheckExit::Signal { signal },
            (None, None) => not_run(&"the command has no exit status"),
        },
    }
}

/// The end of the output as text, without escape sequences.
fn output_text(bytes: &[u8]) -> String {
    let text = strip_ansi(&String::from_utf8_lossy(bytes));
    let mut start = text.len().saturating_sub(OUTPUT_LIMIT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temporary git repository with one commit, and a result directory.
    struct World {
        _base: tempfile::TempDir,
        tree: PathBuf,
        dir: PathBuf,
        commit: String,
    }

    impl World {
        fn new() -> Self {
            let base = tempfile::tempdir().unwrap();
            let (tree, dir) = (base.path().join("tree"), base.path().join("result"));
            std::fs::create_dir_all(&tree).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(tree.join("a.txt"), "one\n").unwrap();
            let git = |args: &[&str]| {
                let output = Command::new("git")
                    .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
                    .args(["-c", "commit.gpgsign=false"])
                    .args(args)
                    .current_dir(&tree)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                String::from_utf8(output.stdout).unwrap().trim().to_owned()
            };
            git(&["init", "-q"]);
            git(&["add", "a.txt"]);
            git(&["commit", "-q", "-m", "One"]);
            let commit = git(&["rev-parse", "HEAD"]);
            Self {
                _base: base,
                tree,
                dir,
                commit,
            }
        }

        fn run(&self, checks: Vec<CheckConfig>) -> CheckReport {
            self.run_in(checks, &SlotSource::None)
        }

        fn run_in(&self, checks: Vec<CheckConfig>, slots: &SlotSource<'_>) -> CheckReport {
            let request = CheckRequest {
                version: 1,
                run: "run-1".to_owned(),
                commit: self.commit.clone(),
                worktree: self.tree.clone(),
                checks,
            };
            run_all(&request, &self.dir, slots).unwrap();
            let file = self.dir.join(beadmux_core::paths::CHECK_REPORT_FILE_NAME);
            let report: CheckReport =
                serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            assert!(report.complete);
            assert_eq!((&report.run, &report.commit), (&request.run, &self.commit));
            report
        }
    }

    fn check(name: &str, command: &[&str]) -> CheckConfig {
        CheckConfig {
            name: name.to_owned(),
            command: command.iter().map(|arg| (*arg).to_owned()).collect(),
            required: true,
            timeout_secs: 60,
            project: None,
        }
    }

    #[test]
    fn the_file_has_the_exit_the_time_and_the_output_of_each_check() {
        let world = World::new();
        let script = "echo out; echo err >&2; exit 3";
        let report = world.run(vec![
            check("pass", &["true"]),
            check("fail", &["sh", "-c", script]),
            check("signal", &["sh", "-c", "kill -9 $$"]),
            check("missing", &["bdm-no-such-program"]),
        ]);
        let exits: Vec<&CheckExit> = report.checks.iter().map(|entry| &entry.exit).collect();
        assert_eq!(exits[0], &CheckExit::Code { code: 0 });
        assert_eq!(exits[1], &CheckExit::Code { code: 3 });
        assert_eq!(exits[2], &CheckExit::Signal { signal: 9 });
        assert!(matches!(exits[3], CheckExit::NotStarted { .. }));
        assert_eq!(report.checks[1].output.as_deref(), Some("out\nerr"));
        assert!(report.checks[1].duration_ms.is_some());
        assert_eq!(report.checks[3].duration_ms, None);
        assert!(
            report
                .checks
                .iter()
                .all(|entry| entry.changed_tree.is_none())
        );
    }

    #[test]
    fn no_shell_reads_the_arguments() {
        let world = World::new();
        let argument = "$(touch made); `touch made` > made *";
        let report = world.run(vec![check("echo", &["printf", "%s", argument])]);
        assert_eq!(report.checks[0].output.as_deref(), Some(argument));
        assert!(!world.tree.join("made").exists());
    }

    #[test]
    fn a_program_with_a_relative_path_is_in_the_worktree() {
        use std::os::unix::fs::PermissionsExt as _;
        let world = World::new();
        let script = world.tree.join("check.sh");
        std::fs::write(&script, "#!/bin/sh\npwd\n").unwrap();
        let refused = world.run(vec![check("script", &["./check.sh"])]);
        assert!(matches!(
            refused.checks[0].exit,
            CheckExit::NotStarted { .. }
        ));
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let report = world.run(vec![check("script", &["./check.sh"])]);
        assert_eq!(report.checks[0].exit, CheckExit::Code { code: 0 });
        let tree = world.tree.canonicalize().unwrap();
        assert_eq!(report.checks[0].output.as_deref(), tree.to_str());
    }

    #[test]
    fn the_time_limit_stops_the_command_and_its_children() {
        let world = World::new();
        let mut slow = check("slow", &["sh", "-c", "echo begin; sleep 600 & sleep 600"]);
        slow.timeout_secs = 1;
        let started = Instant::now();
        let report = world.run(vec![slow, check("next", &["true"])]);
        assert!(started.elapsed() < Duration::from_secs(60));
        assert_eq!(report.checks[0].exit, CheckExit::TimedOut);
        assert_eq!(report.checks[0].output.as_deref(), Some("begin"));
        assert_eq!(report.checks[1].exit, CheckExit::Code { code: 0 });
    }

    #[test]
    fn the_time_limit_starts_after_the_wait_for_the_slot() {
        let world = World::new();
        let paths = Paths::new(world.dir.join("config"), world.dir.join("data"));
        let limits = HeavyConfig {
            max_wait_secs: 60,
            test_threads: 3,
            ..HeavyConfig::default()
        };
        heavy::prepare(&paths, &limits).unwrap();
        let mut other = Waiter::new(&paths, limits.clone(), Duration::ZERO, || None);
        let Step::Ready(slot) = other.step().unwrap() else {
            panic!("the slot is in use");
        };
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            drop(slot);
        });
        // The wait is longer than the time limit of the check.
        let mut short = check("short", &["sh", "-c", "echo $BDM_HEAVY_SLOT"]);
        short.timeout_secs = 1;
        let started = Instant::now();
        let machine = SlotSource::Machine(&paths, limits);
        let report = world.run_in(vec![short, check("next", &["true"])], &machine);
        assert!(started.elapsed() >= Duration::from_millis(1400));
        release.join().unwrap();
        assert_eq!(report.checks[0].exit, CheckExit::Code { code: 0 });
        assert_eq!(report.checks[0].output.as_deref(), Some("1"));
        assert!(report.checks[0].duration_ms.unwrap() < 1000);
        // The first check released the slot.
        assert_eq!(report.checks[1].exit, CheckExit::Code { code: 0 });
    }

    #[test]
    fn a_check_without_a_slot_did_not_run() {
        let world = World::new();
        let paths = Paths::new(world.dir.join("config"), world.dir.join("data"));
        let limits = HeavyConfig {
            max_wait_secs: 0,
            ..HeavyConfig::default()
        };
        heavy::prepare(&paths, &limits).unwrap();
        let mut other = Waiter::new(&paths, limits.clone(), Duration::ZERO, || None);
        let Step::Ready(_slot) = other.step().unwrap() else {
            panic!("the slot is in use");
        };
        let mut held = check("held", &["touch", "made"]);
        held.timeout_secs = 1;
        let report = world.run_in(vec![held], &SlotSource::Machine(&paths, limits));
        let CheckExit::NotRun { reason } = &report.checks[0].exit else {
            panic!("{report:?}");
        };
        assert!(reason.contains("another heavy command"), "{reason}");
        assert!(!world.tree.join("made").exists());
    }

    #[test]
    fn a_child_in_the_background_does_not_hold_the_command() {
        let world = World::new();
        let started = Instant::now();
        let report = world.run(vec![check("fork", &["sh", "-c", "sleep 600 & echo done"])]);
        assert!(started.elapsed() < Duration::from_secs(60));
        assert_eq!(report.checks[0].exit, CheckExit::Code { code: 0 });
        assert_eq!(report.checks[0].output.as_deref(), Some("done"));
    }

    #[test]
    fn a_long_output_keeps_its_end() {
        let world = World::new();
        let script = "i=0; while [ $i -lt 40000 ]; do echo line $i; i=$((i+1)); done";
        let report = world.run(vec![check("long", &["sh", "-c", script])]);
        let output = report.checks[0].output.as_deref().unwrap();
        assert!(output.len() <= OUTPUT_LIMIT && output.ends_with("line 39999"));
        assert_eq!(output_text(b"\x1b[31mred\x1b[0m \xff\n"), "red \u{fffd}");
    }

    #[test]
    fn a_check_that_changes_the_worktree_stops_the_later_checks() {
        let world = World::new();
        let report = world.run(vec![
            check("new", &["touch", "target"]),
            check("change", &["sh", "-c", "echo two >> a.txt"]),
            check("later", &["touch", "later"]),
        ]);
        // A new file that git does not track is usual for a build.
        assert_eq!(report.checks[0].changed_tree, None);
        assert!(report.checks[1].changed_tree.is_some());
        assert!(matches!(report.checks[2].exit, CheckExit::NotRun { .. }));
        assert!(!world.tree.join("later").exists());
        // The worktree is not at the commit from the start.
        let report = world.run(vec![check("later", &["touch", "later"])]);
        assert!(matches!(report.checks[0].exit, CheckExit::NotRun { .. }));
        assert!(!world.tree.join("later").exists());
    }

    #[test]
    fn a_process_that_can_write_the_plan_file_is_not_in_a_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plan.json");
        // A sandbox hides the file or refuses the write.
        assert!(check_sandbox(&plan).is_ok());
        assert!(!plan.exists());
        std::fs::write(&plan, "{}").unwrap();
        let error = check_sandbox(&plan).unwrap_err().to_string();
        assert!(error.contains("not in a sandbox"), "{error}");
        assert_eq!(std::fs::read_to_string(&plan).unwrap(), "{}");
    }
}
