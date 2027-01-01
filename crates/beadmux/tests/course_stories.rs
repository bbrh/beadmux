//! The stories of the operator, from the intake to the handoff, with the
//! binary, the real `bd` and the real git (ARCHITECTURE 8.46). The Linear
//! server, GitHub, the agents and the ssh of the remote are fake, and each test
//! has its own project, its own bead database and its own bare remote. The tests
//! run only when `BDM_CONTRACT_TESTS=1`.
//!
//! A fake `tmux` runs the sessions, so the tests also work in a sandbox without
//! Unix sockets. With `BDM_STORY_TMUX=1`, they use a private tmux server,
//! without the stories in `runs`, which read the records of the fake one.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beadmux_core::Paths;
use beadmux_core::course::question::{Cause, Place};
use beadmux_core::course::runner::{Outcome, Progress, State};
use beadmux_core::course::{
    Course, CourseStore, Exhausted, Fact, FailureRules, NavpointDef, Response, examples,
};
use beadmux_core::delegate::StepCaller;
use serde_json::Value;

#[path = "course_stories/runs.rs"]
mod runs;

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
/// One `bd` run can take some seconds on a busy machine.
const WAIT: Duration = Duration::from_secs(120);
const URL: &str = "git@github.test:acme/app.git";
const CRITERIA: &str = "- The export has a header\n- The export has rows";
const LOCAL_STEPS: [&str; 4] = ["read-bead", "implement", "verify-completeness", "run-tests"];

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);

fn enabled() -> bool {
    let on = std::env::var("BDM_CONTRACT_TESTS").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set BDM_CONTRACT_TESTS=1 to run the stories with the real bd");
    }
    on
}

/// The first `name` on the `PATH` of the test.
fn program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut found = std::env::split_paths(&path).map(|dir| dir.join(name));
    found.find(|file| file.is_file()).expect(name)
}

struct Story {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    /// The private tmux server. `None`: the fake one.
    socket: Option<String>,
    /// The commit of `main` and `development` on the remote.
    start: String,
}

impl Story {
    /// A project whose agent does its work as `work` tells (`agent.sh`).
    fn new(work: &str) -> Self {
        Self::with_tmux(work, std::env::var("BDM_STORY_TMUX").as_deref() == Ok("1"))
    }

    /// The same, always with the fake tmux: its records show each start.
    fn with_fake_tmux(work: &str) -> Self {
        Self::with_tmux(work, false)
    }

    fn with_tmux(work: &str, is_real: bool) -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        for name in [
            "bin/records",
            "config",
            "crash",
            "data",
            "github/passed",
            "home",
            "lose",
            "project",
            "prompts",
            "remotes/acme/app.git",
        ] {
            std::fs::create_dir_all(base.join(name)).expect("directory");
        }
        let script = |path: &str, text: &str, real: &Path| {
            let text = text
                .replace("@BASE@", &base.display().to_string())
                .replace("@REAL@", &real.display().to_string())
                .replace("@BDM@", BDM);
            beadmux_testutil::write_executable(base.join(path), &text);
        };
        let none = Path::new("");
        script("agent.sh", include_str!("fixtures/course/agent.sh"), none);
        beadmux_testutil::fake_validator(&base);
        beadmux_testutil::fake_bwrap(&base.join("bin"));
        script("ssh.sh", include_str!("fixtures/course/ssh.sh"), none);
        script("bin/gh", include_str!("fixtures/course/gh.sh"), none);
        let tool = include_str!("fixtures/course/tool.sh");
        script("bin/bd", tool, &program("bd"));
        script("bin/git", tool, &program("git"));
        let socket = is_real.then(|| {
            let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
            format!("bdm-test-{}-story-{n}", std::process::id())
        });
        if socket.is_none() {
            beadmux_testutil::fake_tmux(&base.join("bin/records"));
            script("bin/tmux", include_str!("fixtures/course/tmux.sh"), none);
        }
        let name = socket.as_deref().unwrap_or("bdm-test-fake");
        let config = format!(
            "[agents.claude]\ncommand = \"{}\"\n[tmux]\nsocket = \"{name}\"\n\
             [queue]\nmax_agents = 4\nneed_mib = 0\n[heavy]\nneed_mib = 0\n{}",
            base.join("agent.sh").display(),
            beadmux_testutil::HEADER_CHECK
        );
        std::fs::write(base.join("config/config.toml"), config).expect("config");
        for (file, text) in [
            ("work", work),
            ("github/event", "push"),
            ("github/needs", "header"),
        ] {
            std::fs::write(base.join(file), text).expect("file");
        }
        let mut story = Self {
            _dir: dir,
            root: base.join("project"),
            base,
            socket,
            start: String::new(),
        };
        story.prepare();
        story
    }

    /// The repository, its remote and the bead database.
    fn prepare(&mut self) {
        self.run("bd", &["metrics", "off"]);
        self.run("git", &["init", "-q", "-b", "main"]);
        self.run("bd", &["init", "--quiet", "--stealth", "--skip-agents"]);
        // Each write of `bd` stays in the scratch project.
        let place = self.run("bd", &["where"]);
        let workspace = self.root.join(".beads");
        assert!(place.contains(&workspace.display().to_string()), "{place}");
        // No request can go to the real Linear.
        let address = beadmux_testutil::fake_linear();
        let team = beadmux_testutil::FAKE_LINEAR_TEAM;
        for (key, value) in [
            ("linear.api_endpoint", address.as_str()),
            ("linear.team_id", team),
            ("linear.api_key", "lin_api_Test1"),
        ] {
            self.run("bd", &["config", "set", key, value]);
        }
        let hooks = self.root.join(".git/hooks").display().to_string();
        for (key, value) in [
            ("user.name", "Operator"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", &hooks),
            ("remote.origin.url", URL),
        ] {
            self.run("git", &["config", key, value]);
        }
        self.run("git", &["commit", "-q", "--allow-empty", "-m", "start"]);
        let remote = self.base.join("remotes/acme/app.git");
        let remote = remote.display().to_string();
        self.run("git", &["init", "-q", "--bare", "-b", "main", &remote]);
        let both = ["main:main", "main:development"];
        self.run("git", &[&["push", "-q", &remote], &both[..]].concat());
        self.start = self.head("main");
    }

    fn command(&self, program: &str, args: &[&str]) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(self.base.join("bin")).chain(std::env::split_paths(&path));
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.root)
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .env("HOME", self.base.join("home"))
            .env("GIT_SSH_COMMAND", self.base.join("ssh.sh"))
            .env("GIT_SSH_VARIANT", "ssh")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("BEADS_ACTOR", "Operator")
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .stdin(Stdio::null());
        for name in [
            "BEADS_DIR",
            "BDM_SESSION",
            "DOLT_ROOT_PATH",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GIT_CONFIG_COUNT",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "LINEAR_API_KEY",
            "TMUX",
            "TMUX_PANE",
            "XDG_CONFIG_HOME",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn output(&self, program: &str, args: &[&str]) -> Output {
        self.command(program, args).output().expect(program)
    }

    fn run(&self, program: &str, args: &[&str]) -> String {
        let output = self.output(program, args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{program} {args:?}: {error}\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
        String::from_utf8(output.stdout).expect("UTF-8")
    }

    fn json(&self, program: &str, args: &[&str]) -> Value {
        let text = self.run(program, &[args, &["--json"]].concat());
        serde_json::from_str(&text).expect("JSON")
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.base.join(file), text).expect("file");
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.base.join(file)).unwrap_or_default()
    }

    fn store(&self) -> CourseStore {
        let paths = Paths::new(self.base.join("config"), self.base.join("data"));
        CourseStore::for_workspace(&paths, &self.root.join(".beads"))
    }

    /// Saves a course as the editor of `V` does.
    fn save(&self, course: &Course) {
        let saved = self
            .store()
            .save_course(&StepCaller::Operator, course, None);
        saved.expect("a saved course");
    }

    fn bead(&self, title: &str) -> String {
        let criteria = format!("--acceptance={CRITERIA}");
        let made = self.json("bd", &["create", "--title", title, &criteria]);
        made["id"].as_str().expect("id").to_owned()
    }

    fn shown(&self, bead: &str) -> Value {
        self.json("bd", &["show", bead])[0].clone()
    }

    /// The commit of a local branch.
    fn head(&self, branch: &str) -> String {
        let name = format!("refs/heads/{branch}");
        self.run("git", &["rev-parse", &name]).trim().to_owned()
    }

    fn start(&self, args: &[&str]) -> String {
        let started = self.json(BDM, &[&["course", "start"], args].concat());
        assert_eq!(started["progress"]["simulation"], false);
        started["start"]["id"].as_str().expect("id").to_owned()
    }

    /// Waits until the voyage ends, asks or stops.
    fn wait(&self, id: &str) -> Progress {
        let deadline = Instant::now() + WAIT;
        loop {
            let progress = self.store().status(id).expect("status").progress;
            let runs = matches!(
                progress.state,
                State::Starting | State::Resuming | State::Running | State::Waiting
            );
            // The driver writes the place of a question last.
            let question = progress.question.as_ref();
            let asks = question.is_some_and(|question| question.place == Place::Pending);
            if !runs && !asks {
                return progress;
            }
            assert!(
                Instant::now() < deadline,
                "{:?}: {}\n{}",
                progress.state,
                trace(&progress),
                self.read("bin/records/log")
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn play(&self, args: &[&str]) -> Progress {
        self.wait(&self.start(args))
    }

    fn control(&self, args: &[&str]) {
        self.run(BDM, &[&["course"], args].concat());
    }

    fn status(&self, id: &str) -> Value {
        self.json(BDM, &["course", "status", id])
    }

    fn wait_until(&self, what: &str, test: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !test() {
            let log = self.read("bin/records/log");
            assert!(Instant::now() < deadline, "no {what}\n{log}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The branches of the remote with their commits.
    fn remote(&self) -> Vec<String> {
        let dir = self.base.join("remotes/acme/app.git");
        let dir = format!("--git-dir={}", dir.display());
        let format = "--format=%(refname:short) %(objectname)";
        let text = self.run("git", &[&dir, "for-each-ref", format]);
        text.lines().map(str::to_owned).collect()
    }

    /// The pushes that arrived at the remote.
    fn pushes(&self) -> usize {
        let log = self.read("ssh.log");
        log.lines().filter(|l| l.contains("receive-pack")).count()
    }

    /// The calls of `gh` with this start.
    fn calls(&self, start: &str) -> usize {
        let log = self.read("github/calls.log");
        log.lines().filter(|call| call.starts_with(start)).count()
    }

    fn assert_nothing_left_the_machine(&self) {
        let start = &self.start;
        let old = [format!("development {start}"), format!("main {start}")];
        assert_eq!(self.remote(), old);
        assert_eq!(self.pushes(), 0);
        assert_eq!(self.read("github/calls.log"), "");
    }

    /// A fake removes the file of its fault when the fault happens.
    fn assert_each_fault_happened(&self) {
        for name in ["crash", "lose"] {
            let left = std::fs::read_dir(self.base.join(name)).expect("faults");
            assert_eq!(left.count(), 0, "{name}");
        }
    }

    /// The one pull request that GitHub has, as `(head, base, draft)`.
    fn only_pull_request(&self) -> (String, String, String) {
        assert!(!self.base.join("github/2").exists());
        assert_eq!(self.calls("pr create"), 1);
        let field = |name| self.read(&format!("github/1/{name}")).trim().to_owned();
        (field("head"), field("base"), field("draft"))
    }
}

impl Drop for Story {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let mut kill = self.command("tmux", &["-L", socket, "kill-server"]);
            let _ = kill.stdout(Stdio::null()).stderr(Stdio::null()).status();
            let user = self.command("id", &["-u"]).output();
            let user = user.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
            let dir = std::env::var_os("TMUX_TMPDIR").map_or("/tmp".into(), PathBuf::from);
            let dir = dir.join(format!("tmux-{}", user.unwrap_or_default()));
            let _ = std::fs::remove_file(dir.join(socket));
            return;
        }
        // Each session of the fake tmux ends at this line. Without a reader, a
        // write to its pipe would wait.
        let quit = r#"for pipe in "$1"/*.in; do
            [ -p "$pipe" ] && [ ! -f "${pipe%.in}.dead" ] && echo quit 1<> "$pipe"; done"#;
        let records = self.base.join("bin/records");
        let mut end = Command::new("/bin/sh");
        let _ = end.args(["-c", quit, "sh"]).arg(records).status();
    }
}

fn reason(progress: &Progress) -> &str {
    progress.reason.as_deref().unwrap_or_default()
}

/// The attempts of a voyage, for a message.
fn trace(progress: &Progress) -> String {
    let attempts = progress.attempts.iter();
    let lines = attempts.map(|a| format!("{} #{}: {:?}", a.navpoint, a.number, a.outcome));
    let lines: Vec<String> = lines.collect();
    format!("{}\n{}", reason(progress), lines.join("\n"))
}

/// The steps in the order of their attempts, each with `+` for a pass.
fn steps(progress: &Progress) -> Vec<String> {
    let attempts = progress.attempts.iter();
    let step = |outcome: &Option<Outcome>| match outcome {
        Some(Outcome::Passed(_)) => "+",
        _ => "-",
    };
    attempts
        .map(|attempt| format!("{}{}", step(&attempt.outcome), attempt.navpoint))
        .collect()
}

fn assert_done(progress: &Progress) {
    assert_eq!(progress.state, State::Completed, "{}", trace(progress));
}

/// The commit of each passed attempt of Implement.
fn commits(progress: &Progress) -> Vec<String> {
    let attempts = progress.attempts.iter();
    let commits = attempts.filter_map(|attempt| match &attempt.outcome {
        Some(Outcome::Passed(facts)) => facts.get(&Fact::Commit).cloned(),
        _ => None,
    });
    commits.collect()
}

/// The first commands of docs/courses.md.
#[test]
fn a_simulation_needs_no_bead_and_changes_nothing() {
    if !enabled() {
        return;
    }
    let story = Story::new("complete");
    let step = ["--bead", "demo-1", "--navpoint", "read-bead"];
    let preview = story.run(BDM, &[&["course", "preview"], &step[..]].concat());
    assert!(preview.contains("read-bead"), "{preview}");
    assert!(story.store().history().expect("history").is_empty());
    let start = [&["course", "start", "--simulate"], &step[..]].concat();
    let started = story.json(BDM, &start);
    let done = story.wait(started["start"]["id"].as_str().expect("id"));
    assert_done(&done);
    assert!(done.simulation);
    assert!(story.run(BDM, &["course", "history"]).contains(&done.id));
    assert_eq!(story.json("bd", &["list", "--all"]), serde_json::json!([]));
    assert_eq!(story.json(BDM, &["ls"]), serde_json::json!([]));
    story.assert_nothing_left_the_machine();
}

#[test]
fn a_direct_agent_then_one_check_and_an_edited_course_on_a_second_issue() {
    if !enabled() {
        return;
    }
    let story = Story::new("complete");
    let [direct, first, second, queued] =
        ["Direct", "First", "Second", "Queued"].map(|title| story.bead(title));
    story.run(BDM, &["queue", "add", &queued]);
    let queue = story.json(BDM, &["queue", "list"]);

    // An agent without a course does the small fix.
    story.run(BDM, &["start", &direct]);
    story.wait_until("closed bead", || story.shown(&direct)["status"] == "closed");
    assert!(story.store().history().expect("history").is_empty());
    let branch = format!("bead/{direct}");
    let commit = story.head(&branch);

    // One check later. A live agent on the bead refuses it.
    let input = format!("commit={commit}");
    let check = ["--navpoint", "verify-completeness", "--input", &input];
    let check = [&check[..], &["--bead", &direct]].concat();
    let refused = story.output(BDM, &[&["course", "start"], &check[..]].concat());
    let error = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(error.contains("has a running agent session"), "{error}");
    story.run(BDM, &["stop", &direct]);
    // The check has one attempt, and nothing follows it.
    let checked = story.play(&check);
    assert_done(&checked);
    assert_eq!(steps(&checked), ["+verify-completeness"]);
    assert_eq!(story.head(&branch), commit);
    assert_eq!(story.shown(&direct)["status"], "closed");

    // The operator removes the tests and the read from the default course.
    let mut edited = examples::local();
    edited.name = "Implement and review".to_owned();
    edited.navpoints.retain(|step| {
        let id = step.id.as_str();
        id == "implement" || id == "verify-completeness"
    });
    story.save(&edited);
    let done = story.play(&["--course", &edited.name, "--bead", &first]);
    assert_done(&done);
    assert_eq!(steps(&done), ["+implement", "+verify-completeness"]);

    // The history gives the definition, not the values of the first issue. The
    // second worker forgets the rows, and the same rules send the work back.
    story.write("work", "omit");
    let reused = story.play(&["--reuse", &done.id, "--bead", &second]);
    assert_done(&reused);
    let corrected = [
        "+implement",
        "-verify-completeness",
        "+implement",
        "+verify-completeness",
    ];
    assert_eq!(steps(&reused), corrected);
    let snapshot = |id: &str| story.store().snapshot(id).expect("snapshot");
    let (old, new) = (snapshot(&done.id), snapshot(&reused.id));
    assert_eq!(old.course, new.course);
    assert_eq!(new.inputs, [(Fact::Bead, second.clone())].into());
    let made = commits(&reused);
    assert_ne!(commits(&done)[0], made[0]);
    assert_eq!(made[1], story.head(&format!("bead/{second}")));
    let status = story.status(&reused.id);
    assert!(status["permission"].is_null(), "{status}");

    // The queue still has its bead, and nobody claimed it.
    assert_eq!(story.json(BDM, &["queue", "list"]), queue);
    let waiting = story.shown(&queued);
    assert_eq!(waiting["status"], "open");
    assert!(waiting["assignee"].as_str().unwrap_or_default().is_empty());
    story.assert_nothing_left_the_machine();
}

#[test]
fn a_linear_issue_becomes_checked_local_work() {
    if !enabled() {
        return;
    }
    let story = Story::new("omit");
    // The tests run before the review, so they pass for the omission too.
    let mut course = examples::local();
    course.name = "Tests before review".to_owned();
    course.navpoints.swap(2, 3);
    story.save(&course);

    // The driver stops after `bd` made the bead and before the voyage knows it.
    story.write("crash/pull", "");
    let id = story.start(&["--course", &course.name, "--linear", "ENG-123"]);
    let stopped = story.wait(&id);
    assert_eq!(stopped.state, State::Interrupted, "{}", trace(&stopped));
    assert!(!stopped.facts.contains_key(&Fact::Bead));
    story.control(&["resume", &id]);
    let asked = story.wait(&id);
    assert_eq!(asked.state, State::Decision, "{}", trace(&asked));
    let linked = ["list", "--all", "--external-contains=linear.app"];
    let linked = story.json("bd", &linked);
    assert_eq!(linked.as_array().map(Vec::len), Some(1), "{linked}");
    let bead = asked.facts[&Fact::Bead].clone();
    assert_eq!(linked[0]["id"], bead.as_str());

    // The bead does not tell the format. No worker starts before the answer.
    let question = asked.question.as_ref().expect("a question");
    assert_eq!(question.cause, Cause::Unclear);
    assert!(reason(&asked).contains("CSV or JSON?"));
    assert_eq!(story.shown(&bead)["status"], "open");
    let Place::Inbox(record) = &question.place else {
        panic!("the question is not in the inbox");
    };
    story.run("bd", &["update", &bead, "--acceptance", CRITERIA]);
    let answer = ["decisions", "answer", record, "--option", "retry"];
    story.run(BDM, &[&answer[..], &["--reason", "Only CSV"]].concat());
    story.control(&["resume", &id]);
    let done = story.wait(&id);
    assert_done(&done);

    let expected = [
        "+import-linear",
        "-read-bead",
        "+read-bead",
        "+implement",
        "+run-tests",
        "-verify-completeness",
        "+implement",
        "+run-tests",
        "+verify-completeness",
    ];
    assert_eq!(steps(&done), expected, "{}", trace(&done));
    // The green tests were for the commit with the omission.
    let made = commits(&done);
    let branch = format!("bead/{bead}");
    assert_eq!(made[1], story.head(&branch));
    let evidence = story.status(&id)["evidence"].clone();
    let heads: Vec<&Value> = evidence
        .as_array()
        .expect("evidence")
        .iter()
        .map(|entry| &entry["head"])
        .collect();
    assert_eq!(heads, [&made[0], &made[0], &made[1], &made[1]]);
    // The same worker got the omission.
    let mut workers = done.attempts.iter().filter(|a| a.navpoint == "implement");
    let worker = workers.next().and_then(|a| a.session.clone());
    let worker = worker.expect("a worker");
    assert_eq!(
        workers.next().and_then(|a| a.session.as_ref()),
        Some(&worker)
    );
    let input = story.read(&format!("prompts/{worker}.input"));
    assert!(
        input.contains("The export has rows. Add the rows"),
        "{input}"
    );
    assert!(
        story
            .read(&format!("prompts/{worker}"))
            .contains("Only CSV")
    );

    assert_eq!(story.shown(&bead)["status"], "closed");
    story.assert_nothing_left_the_machine();
    story.assert_each_fault_happened();
}

/// The options that permit one voyage to publish.
fn permitted<'a>(course: &'a str, bead: &'a str, target: &'a str) -> Vec<&'a str> {
    let mut args = vec!["--course", course, "--bead", bead, "--target", target];
    args.extend(["--publish-remote", "origin", "--publish-path", "export.txt"]);
    args.extend(["--allow-updates", "--yes"]);
    args
}

#[test]
fn a_branch_with_a_failed_ci_job_becomes_one_pull_request() {
    if !enabled() {
        return;
    }
    let story = Story::new("complete");
    story.write("github/needs", "fixed");
    let bead = story.bead("Export");
    // The driver stops after the push, and the reply of `gh` does not arrive.
    story.write("crash/push", "");
    story.write("lose/create", "");
    let id = story.start(&permitted("Branch CI before PR", &bead, "development"));
    let stopped = story.wait(&id);
    assert_eq!(stopped.state, State::Interrupted, "{}", trace(&stopped));
    assert_eq!(story.pushes(), 1);
    story.control(&["resume", &id]);
    let done = story.wait(&id);
    assert_done(&done);

    let local = LOCAL_STEPS.map(|step| format!("+{step}"));
    let mut expected = local.to_vec();
    expected.extend(["+push-branch", "-check-ci"].map(str::to_owned));
    expected.extend_from_slice(&local[1..]);
    let last = ["+push-branch", "+check-ci", "-open-pr", "+open-pr"];
    expected.extend(last.map(str::to_owned));
    assert_eq!(steps(&done), expected, "{}", trace(&done));

    let made = commits(&done);
    let [failed, fixed] = &made[..] else {
        panic!("{made:?}");
    };
    let branch = format!("bead/{bead}");
    let pull = (branch.clone(), "development".to_owned(), "false".to_owned());
    assert_eq!(story.only_pull_request(), pull);
    assert!(story.remote().contains(&format!("{branch} {fixed}")));
    assert!(
        story
            .remote()
            .contains(&format!("development {}", story.start))
    );
    assert_eq!(story.pushes(), 2);
    // The worker got the log of the failed job.
    let status = story.status(&id);
    let worker = status["worker"]["session"]["name"].as_str().expect("name");
    let input = story.read(&format!("prompts/{worker}.input"));
    assert!(input.contains("the export is not fixed"), "{input}");

    // A second run of the job passes for the old commit. It proves nothing about
    // the branch now.
    story.write(&format!("github/passed/{failed}"), "");
    let old = format!("pushed-commit={failed}");
    story.run(BDM, &["stop", worker]);
    let late = ["--navpoint", "check-ci", "--bead", &bead, "--input", &old];
    let late = story.play(&late);
    assert_ne!(late.state, State::Completed);
    let text = format!("is at {fixed}, not at the pushed commit {failed}");
    assert!(reason(&late).contains(&text), "{}", trace(&late));
    assert_eq!(story.only_pull_request(), pull);
    story.assert_each_fault_happened();
}

#[test]
fn a_draft_with_a_failed_ci_job_becomes_the_same_ready_pull_request() {
    if !enabled() {
        return;
    }
    let story = Story::new("complete");
    story.write("github/event", "pull_request");
    story.write("github/needs", "fixed");
    let bead = story.bead("Export");
    let args = permitted("Draft PR before CI", &bead, "main");
    // Without the permission for a draft, nothing starts.
    let refused = story.output(BDM, &[&["course", "start"], &args[..]].concat());
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("draft"));
    assert_eq!(story.shown(&bead)["status"], "open");

    // The manual has this text (docs/courses.md).
    let preview = [&["course", "preview"], &args[..args.len() - 1]].concat();
    let preview = story.run(BDM, &[&preview[..], &["--allow-draft"]].concat());
    let scope = format!(
        "Publishing  YOU PERMIT IT FOR THIS RUN ONLY
  actions        mark-ready, open-draft-pr, push-branch
  source branch  bead/{bead}
  remote         origin  {URL}
  target branch  main (only the target of the pull request)
  files          export.txt
  draft before CI           yes
  updates by later commits  yes
  accepted history          only commits of the worker
  bdm never forces a push, never writes the target branch and never merges.
"
    );
    assert!(preview.contains(&scope), "{preview}");

    story.write("crash/create", "");
    story.write("lose/ready", "");
    let id = story.start(&[&args[..], &["--allow-draft"]].concat());
    let stopped = story.wait(&id);
    assert_eq!(stopped.state, State::Interrupted, "{}", trace(&stopped));
    assert_eq!(story.calls("pr create"), 1);
    story.control(&["resume", &id]);
    let done = story.wait(&id);
    assert_done(&done);
    let branch = format!("bead/{bead}");
    let pull = (branch.clone(), "main".to_owned(), "false".to_owned());
    assert_eq!(story.only_pull_request(), pull);
    let made = commits(&done);
    assert_eq!(made.len(), 2, "{}", trace(&done));
    assert!(story.remote().contains(&format!("{branch} {}", made[1])));
    assert!(story.remote().contains(&format!("main {}", story.start)));
    assert!(story.read("github/1/body").contains(&made[1]));
    assert_eq!(story.pushes(), 2);
    assert_eq!(story.calls("pr merge"), 0);
    story.assert_each_fault_happened();
}

#[test]
fn a_correction_without_success_ends_in_a_takeover() {
    if !enabled() {
        return;
    }
    let story = Story::new("never");
    let bead = story.bead("Export");
    let mut course = Course::new("One correction", [Fact::Bead]);
    let end = usize::MAX;
    let implement = course.insert(
        end,
        NavpointDef::plain("implement"),
        FailureRules::default(),
    );
    let rules = FailureRules {
        defect: Response::ReturnTo {
            navpoint: implement,
            times: Some(1),
        },
        exhausted: Exhausted::Ask,
        ..FailureRules::default()
    };
    course.insert(end, NavpointDef::plain("verify-completeness"), rules);
    story.save(&course);

    let asked = story.play(&["--course", &course.name, "--bead", &bead]);
    assert_eq!(asked.state, State::Decision, "{}", trace(&asked));
    let expected = [
        "+implement",
        "-verify-completeness",
        "+implement",
        "-verify-completeness",
    ];
    assert_eq!(steps(&asked), expected);
    let question = asked.question.as_ref().expect("a question");
    assert_eq!(question.cause, Cause::Exhausted);
    let summary = story.json(BDM, &["course", "summary"]);
    assert_eq!(summary["voyages"][0]["need"], "decision", "{summary}");
    let branch = format!("bead/{bead}");
    let head = story.head(&branch);
    let worker = story.status(&asked.id)["worker"].clone();
    let tree = PathBuf::from(worker["worktree"].as_str().expect("worktree"));

    // The takeover ends the voyage and leaves the work as it is.
    story.control(&["take-over", &asked.id, "--reason", "I add the rows"]);
    let ended = story.wait(&asked.id);
    assert_eq!(ended.state, State::HandedOff);
    assert_eq!(steps(&ended), expected);
    assert_eq!(story.head(&branch), head);
    assert!(tree.join("export.txt").is_file());
    let sessions = story.json(BDM, &["ls"]).to_string();
    let name = worker["session"]["name"].as_str().expect("name");
    assert!(sessions.contains(name), "{sessions}");
    assert!(
        !story
            .output(BDM, &["course", "resume", &asked.id])
            .status
            .success()
    );

    // The issue is free. The operator completes the work and checks it alone.
    story.run(BDM, &["stop", name]);
    assert!(story.store().owners().expect("owners").is_empty());
    std::fs::write(tree.join("export.txt"), "header\nrows\n").expect("file");
    let tree = tree.display().to_string();
    story.run(
        "git",
        &["-C", &tree, "commit", "-q", "-a", "-m", "Add the rows"],
    );
    let input = format!("commit={}", story.head(&branch));
    let check = ["--navpoint", "verify-completeness", "--input", &input];
    assert_done(&story.play(&[&check[..], &["--bead", &bead]].concat()));
    story.assert_nothing_left_the_machine();
}
