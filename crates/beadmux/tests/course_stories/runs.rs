//! The stories of the queue, of a coordinated epic, and of one project in the
//! CLI, the TUI and the bridge.

#[cfg(target_os = "linux")]
use std::io::{Read as _, Write as _};
#[cfg(target_os = "linux")]
use std::process::{Child, ChildStdin};
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
use beadmux_bridge::config::load;
#[cfg(target_os = "linux")]
use beadmux_bridge::runs::Runs;
#[cfg(target_os = "linux")]
use beadmux_bridge::tools::HostTools;
#[cfg(target_os = "linux")]
use beadmux_bridge::transport::{RunsFrom, RunsReply, StatusLimits, Transport as _};
use serde_json::json;

use super::*;

/// The first project session of a project.
const PROJECT_AGENT: &str = "bdm-root-project";

/// `bdm` on a terminal.
#[cfg(target_os = "linux")]
struct Screen {
    child: Child,
    keys: ChildStdin,
    parser: Arc<Mutex<vt100::Parser>>,
}

#[cfg(target_os = "linux")]
impl Screen {
    fn text(&self) -> String {
        self.parser.lock().expect("screen").screen().contents()
    }

    fn press(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).expect("keys");
        self.keys.flush().expect("keys");
    }

    fn wait_for(&self, text: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.text().contains(text) {
            assert!(Instant::now() < deadline, "no {text:?}\n{}", self.text());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Closes the terminal at once, as a lost connection does.
    fn close(mut self) {
        self.child.kill().expect("kill");
        self.child.wait().expect("wait");
    }
}

impl Story {
    /// Opens the TUI on a terminal with 40 rows and 150 columns.
    #[cfg(target_os = "linux")]
    fn screen(&self) -> Screen {
        let line = format!("stty rows 40 cols 150; exec '{BDM}'");
        let mut child = self
            .command("script", &["-qec", &line, "/dev/null"])
            .env("TERM", "xterm-256color")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("script");
        let (rows, columns) = (
            40.try_into().expect("rows"),
            150.try_into().expect("columns"),
        );
        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, columns, 0)));
        let mut output = child.stdout.take().expect("stdout");
        let screen = Screen {
            keys: child.stdin.take().expect("stdin"),
            child,
            parser: parser.clone(),
        };
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(count @ 1..) = output.read(&mut bytes) {
                parser.lock().expect("screen").process(&bytes[..count]);
            }
        });
        screen
    }

    /// `bdm` with `args` from the agent session `caller`.
    fn output_from(&self, caller: &str, args: &[&str]) -> Output {
        let mut command = self.command(BDM, args);
        command.env("BDM_SESSION", caller).output().expect("bdm")
    }

    fn run_from(&self, caller: &str, args: &[&str]) -> String {
        let output = self.output_from(caller, args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {error}");
        String::from_utf8(output.stdout).expect("UTF-8")
    }

    fn all_runs(&self) -> Vec<Value> {
        let list = self.json(BDM, &["run", "list", "--all"]);
        assert_eq!(list["problems"], json!([]), "{list}");
        list["runs"].as_array().expect("runs").clone()
    }

    /// The runs that have this bead in their scope.
    fn runs_of(&self, bead: &str) -> Vec<Value> {
        let has = |run: &Value| run["scope"].to_string().contains(&format!("\"{bead}\""));
        self.all_runs().into_iter().filter(has).collect()
    }

    /// The sessions that `bdm` started, in their order.
    fn started(&self) -> Vec<String> {
        let starts = self.read("bin/records/starts");
        starts.lines().map(str::to_owned).collect()
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_queued_bead_starts_one_time_after_its_approval() {
    if !enabled() {
        return;
    }
    let story = Story::with_fake_tmux("complete");
    let bead = story.bead("Queued");
    story.run(BDM, &["start", "--project"]);
    story.run_from(PROJECT_AGENT, &["queue", "add", &bead]);
    let queued = story.runs_of(&bead);
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0]["group"], "needs-attention", "{queued:?}");
    let run = queued[0]["id"].as_str().expect("id").to_owned();

    // The TUI starts nothing without the approval, and an agent cannot give it.
    let screen = story.screen();
    screen.wait_for("i 1 needs you");
    let refused = story.output_from(PROJECT_AGENT, &["run", "approve", &run]);
    assert!(!refused.status.success());
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(story.started(), [PROJECT_AGENT]);
    assert_eq!(story.shown(&bead)["status"], "open");

    // The terminal closes after the claim and before the agent starts.
    story.write("crash/--claim", "");
    story.run(BDM, &["queue", "approve", &bead]);
    let left = || !story.base.join("crash/--claim").exists();
    story.wait_until("claim", left);
    screen.close();
    assert_eq!(story.started(), [PROJECT_AGENT]);

    // The next TUI starts the run one time, after the wait of a failed start. A
    // third one adds nothing.
    let session = format!("bdm-{bead}");
    let screen = story.screen();
    story.wait_until("closed bead", || story.shown(&bead)["status"] == "closed");
    screen.close();
    let screen = story.screen();
    screen.wait_for("Queued");
    std::thread::sleep(Duration::from_secs(3));
    screen.close();
    assert_eq!(story.started(), [PROJECT_AGENT, &session]);
    let runs = story.runs_of(&bead);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["id"], run.as_str());
    assert_eq!(runs[0]["source"], "session");
    // The list of the pull requests in the TUI only reads.
    let start = &story.start;
    let old = [format!("development {start}"), format!("main {start}")];
    assert_eq!(story.remote(), old);
    assert_eq!(story.calls("pr create") + story.pushes(), 0);
    story.assert_each_fault_happened();
}

#[test]
fn a_coordinated_epic_continues_with_a_new_coordinator() {
    if !enabled() {
        return;
    }
    let story = Story::with_fake_tmux("complete");
    let epic = story.json("bd", &["create", "--type=epic", "--title=Export"]);
    let epic = epic["id"].as_str().expect("id").to_owned();
    let criteria = format!("--acceptance={CRITERIA}");
    let child = |title: &str| {
        let parent = format!("--parent={epic}");
        let made = story.json("bd", &["create", "--title", title, &criteria, &parent]);
        made["id"].as_str().expect("id").to_owned()
    };
    let [first, second] = ["Header", "Rows"].map(child);

    let start = ["delegate", "implement", "--epic", &epic];
    let start = [&start[..], &["--max-workers", "1"]].concat();
    story.run(BDM, &[&start[..], &["--preview"]].concat());
    assert!(story.started().is_empty());
    let started = story.json(BDM, &[&start[..], &["--yes"]].concat());
    let run = started["id"].as_str().expect("id").to_owned();

    // One worker at a time. Each bead gets a check of its exact commit.
    let work = |coordinator: &str, bead: &str| {
        // The dispatch checks the start of the worktree after the start of the
        // worker, so the first commit must not come before its end.
        let hold = story.base.join("hold");
        std::fs::write(&hold, "").expect("file");
        let report = story.run_from(coordinator, &["delegate", "dispatch", "--json"]);
        std::fs::remove_file(&hold).expect("file");
        let report: Value = serde_json::from_str(&report).expect("JSON");
        assert_eq!(
            report["started"].as_array().map(Vec::len),
            Some(1),
            "{report}"
        );
        assert_eq!(report["started"][0]["bead"], bead);
        story.wait_until("closed bead", || story.shown(bead)["status"] == "closed");
        let commit = story.head(&format!("bead/{bead}"));
        let verify = ["delegate", "verify", bead, "--checks", "passed"];
        let verify = [&verify[..], &["--commit", &commit]].concat();
        // The worker writes its result and ends its turn after the close.
        story.wait_until("verified bead", || {
            story.output_from(coordinator, &verify).status.success()
        });
    };
    work(PROJECT_AGENT, &first);

    // The coordinator is gone. Nothing starts before the command of the operator.
    story.run("tmux", &["kill-session", "-t", PROJECT_AGENT]);
    let before = story.started();
    let left = story.json(BDM, &["delegate", "recover"]);
    assert_eq!(left["coordinator"]["finding"], "gone", "{left}");
    assert_eq!(story.started(), before);
    story.run(BDM, &["delegate", "replace-coordinator", "--yes"]);
    let new = story.started().pop().expect("a coordinator");
    assert_ne!(new, PROJECT_AGENT);
    let refused = story.output_from(PROJECT_AGENT, &["delegate", "dispatch"]);
    assert!(!refused.status.success());
    let open = story.runs_of(&first);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0]["id"], run.as_str());
    assert_eq!(open[0]["progress"]["done"], 1, "{open:?}");
    assert_eq!(open[0]["progress"]["total"], 2, "{open:?}");

    // The verified bead gets no second worker.
    work(&new, &second);
    let names = [&first, &second].map(|bead| format!("bdm-{}", bead.replace('.', "_")));
    assert_eq!(
        story.started(),
        [PROJECT_AGENT, &names[0], &new, &names[1]],
        "one worker for each bead"
    );
    story.run(BDM, &["run", "take-over", &run, "--yes"]);
    let ended = story.json(BDM, &["run", "status", &run]);
    assert_eq!(ended["run"]["progress"]["done"], 2, "{ended}");
    assert_eq!(ended["run"]["outcome"], "handed-off", "{ended}");
    assert_eq!(story.all_runs().len(), 1);
    story.assert_nothing_left_the_machine();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_cli_the_tui_and_the_bridge_show_the_same_runs() {
    if !enabled() {
        return;
    }
    let story = Story::with_fake_tmux("never");
    let [asks, waits, works] = ["Asks", "Waits", "Works"].map(|title| story.bead(title));
    let mut course = examples::local();
    course.name = "Short".to_owned();
    course.navpoints.retain(|step| {
        let id = step.id.as_str();
        id == "implement" || id == "verify-completeness"
    });
    for step in &mut course.navpoints {
        step.on_failure.defect = Response::Ask;
    }
    story.save(&course);
    let asked = story.play(&["--course", &course.name, "--bead", &asks]);
    assert_eq!(asked.state, State::Decision, "{}", trace(&asked));
    story.run(BDM, &["start", &works]);
    story.run(BDM, &["start", "--project"]);
    story.run_from(PROJECT_AGENT, &["queue", "add", &waits]);
    story.wait_until("closed bead", || story.shown(&works)["status"] == "closed");

    let summary = story.json(BDM, &["run", "summary"]);
    let list = story.json(BDM, &["run", "list"]);
    let attention = story.json(BDM, &["run", "attention"]);
    assert_eq!(list["counts"], summary["counts"]);
    assert_eq!(summary["counts"]["needs_attention"], 2, "{summary}");
    let mut need: Vec<&Value> = attention["attention"]
        .as_array()
        .expect("attention")
        .iter()
        .map(|item| &item["run"])
        .collect();
    need.sort_by_key(|run| run.to_string());
    let mut groups: Vec<&Value> = list["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter(|run| run["group"] == "needs-attention")
        .map(|run| &run["id"])
        .collect();
    groups.sort_by_key(|run| run.to_string());
    assert_eq!(need, groups);

    // The bridge runs its own commands through a connection to this project.
    let bridge = story.bridge(RunsFrom::Any).await;
    assert_eq!(bridge.attention(), 2);
    assert_eq!(bridge.counts.running, summary["counts"]["running"]);
    for (run, cli) in bridge.runs.iter().zip(summary["runs"].as_array().unwrap()) {
        assert_eq!(run.id, cli["id"]);
        assert_eq!(json!(run.reason), cli["reason"]);
        assert_eq!(json!(run.progress.done), cli["progress"]["done"]);
        let step = run.current.as_ref().map(|step| step.name.as_str());
        assert_eq!(step, cli["current"]["name"].as_str());
    }
    assert_eq!(
        bridge.runs.len(),
        summary["runs"].as_array().map_or(0, Vec::len)
    );
    // An older bridge reads the voyages. It sees its part of the same work.
    let older = story.bridge(RunsFrom::Voyages).await;
    assert_eq!(older.runs.len(), 1);
    assert_eq!(older.runs[0].id, asked.id);
    assert!(older.runs[0].needs_operator());

    let mut screen = story.screen();
    screen.wait_for("i 2 need you");
    screen.press("i");
    screen.wait_for("Needs attention 2   Running 2");
    for text in [
        &format!("{asks}  Short  needs a decision"),
        "step 2 of 2 · Verify completeness · attempt 1",
        &format!("{waits}  Implement  needs an approval"),
    ] {
        screen.wait_for(text);
    }
    screen.close();
    // To look changed nothing.
    assert_eq!(
        story.json(BDM, &["run", "summary"])["counts"],
        summary["counts"]
    );
}

#[cfg(target_os = "linux")]
impl Story {
    /// The runs that `bdm-bridge` reads from this project with a fake `ssh`, which
    /// runs the command of the bridge on this machine.
    async fn bridge(&self, from: RunsFrom) -> Runs {
        let command = self.command(BDM, &[]);
        let quote = |text: &std::ffi::OsStr| {
            let text = text.to_str().expect("UTF-8");
            format!("'{}'", text.replace('\'', r"'\''"))
        };
        let mut script = "#!/bin/sh\nfor line; do :; done\n".to_owned();
        for (name, value) in command.get_envs() {
            let name = name.to_str().expect("UTF-8");
            script += &match value {
                Some(value) => format!("export {name}={}\n", quote(value)),
                None => format!("unset {name}\n"),
            };
        }
        script += "cd /\nexec /bin/sh -c \"$line\"\n";
        // The startup files of this machine must not change the `PATH`.
        let shell = self.base.join("bin/login/sh");
        std::fs::create_dir_all(self.base.join("bin/login")).expect("directory");
        for (path, text) in [
            (self.base.join("bridge-ssh"), script.as_str()),
            (shell.clone(), "#!/bin/sh\nshift\nexec /bin/sh \"$@\"\n"),
            (
                self.base.join("bin/getent"),
                &format!("#!/bin/sh\necho user:x:1:1::/:{}\n", shell.display()),
            ),
            (
                self.base.join("bin/bdm"),
                &format!("#!/bin/sh\nexec '{BDM}' \"$@\"\n"),
            ),
        ] {
            beadmux_testutil::write_executable(path, text);
        }
        let config = self.base.join("bridge.toml");
        let target = format!(
            "[targets.app]\ntransport = \"ssh\"\nmachine = \"vm\"\n\
             directory = \"{}\"\n",
            self.root.display()
        );
        std::fs::write(&config, target).expect("file");
        let targets = load(&config).expect("targets");
        let tools = HostTools::new("/none", self.base.join("bridge-ssh"));
        let limits = StatusLimits {
            timeout: WAIT,
            max_output: 1 << 20,
        };
        let reply = tools.status(&targets[0], from, limits).await;
        let reply = reply.expect("a reply");
        match reply.runs.expect("runs") {
            RunsReply::Runs(runs) => Runs::parse(&runs, &reply.agents),
            RunsReply::Voyages(runs) => Runs::parse_voyages(&runs, &reply.agents),
            RunsReply::Unsupported => panic!("no runs"),
        }
        .expect("a good reply")
    }
}
