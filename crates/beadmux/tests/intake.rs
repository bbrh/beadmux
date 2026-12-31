//! Import from Linear and Read bead with the binary, the real `bd`, a fake
//! Linear server and a fake agent (ARCHITECTURE 8.40). The tests run only when
//! `BDM_CONTRACT_TESTS=1`. A fake `tmux` runs the driver and the agent, so
//! they also work in a sandbox without Unix sockets.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use beadmux_core::Paths;
use beadmux_core::course::runner::{Progress, State};
use beadmux_core::course::{CourseStore, Fact};
use serde_json::Value;

const BDM: &str = env!("CARGO_BIN_EXE_bdm");
/// One `bd` run can take some seconds on a busy machine.
const WAIT: Duration = Duration::from_secs(90);
const COURSE: [&str; 2] = ["--course", "Check requirements"];

/// Runs the command of a new session in the background, next to the records of
/// `fake_tmux`. `kill-session` removes the record.
const TMUX: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
"$dir/records/tmux" "$@" || exit 1
case "$*" in
*kill-session*)
  for arg; do name=$arg; [ "$prev" = -t ] && break; prev=$arg; done
  name=${name#=}; rm -f "$dir/records/${name%:}.pane"
  ;;
*new-session*)
  while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
    if [ "$1" = "-e" ]; then shift; export "$1"; fi
    shift
  done
  shift
  count=0; for arg; do [ "$arg" = ";" ] && break; count=$((count + 1)); done
  at=0; total=$#
  for arg; do
    at=$((at + 1)); [ "$at" -le "$count" ] && set -- "$@" "$arg"
  done
  shift "$total"
  "$@" </dev/null >>"$dir/records/log" 2>&1 &
  ;;
esac
exit 0
"#;

/// Reads the operation in its prompt and writes its result. The bead is clear
/// only with an answer of the operator. It stays until its session ends.
const AGENT: &str = r####"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Fake Agent)"; exit 0; fi
for prompt; do :; done
operation=$(printf '%s' "$prompt" | sed -n 's/^{"operation": "\([^"]*\)".*/\1/p')
result='"clear": false, "summary": "An export", "problems": ["CSV or JSON?"]'
case "$prompt" in *"### Answer"*"Only CSV"*) result='"clear": true, "summary": "A CSV export"' ;; esac
env > "$BDM_DATA_DIR/$BDM_SESSION.env"
printf '%s' "$prompt" > "$BDM_DATA_DIR/$BDM_SESSION.prompt"
printf '{"operation": "%s", %s}' "$operation" "$result" \
  > "$BDM_DATA_DIR/sessions/$BDM_SESSION/result/reading.json"
while [ -f "@DIR@/$BDM_SESSION.pane" ]; do sleep 0.1; done
"####;

struct Project {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        let records = base.join("bin/records");
        std::fs::create_dir_all(&records).expect("directory");
        std::fs::create_dir_all(base.join("config")).expect("directory");
        std::fs::create_dir_all(base.join("data")).expect("directory");
        beadmux_testutil::fake_tmux(&records);
        beadmux_testutil::write_executable(base.join("bin/tmux"), TMUX);
        let agent = AGENT.replace("@DIR@", &records.display().to_string());
        beadmux_testutil::write_executable(base.join("agent.sh"), &agent);
        std::fs::write(
            base.join("config/config.toml"),
            format!(
                "[agents.claude]\ncommand = \"{}\"\n[queue]\nneed_mib = 0\n",
                base.join("agent.sh").display()
            ),
        )
        .expect("config");
        let project = Self {
            _dir: dir,
            root: base.join("project"),
            base,
        };
        std::fs::create_dir_all(&project.root).expect("directory");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "test@example.com"],
            &["config", "user.name", "test"],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            project.run("git", args);
        }
        project.run("bd", &["init", "--quiet", "--stealth", "--skip-agents"]);
        // No request can go to the real Linear.
        let address = beadmux_testutil::fake_linear();
        project.run("bd", &["config", "set", "linear.api_endpoint", &address]);
        let team = beadmux_testutil::FAKE_LINEAR_TEAM;
        project.run("bd", &["config", "set", "linear.team_id", team]);
        project
    }

    fn command(&self, program: &str, args: &[&str]) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(self.base.join("bin")).chain(std::env::split_paths(&path));
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.root)
            .env("PATH", std::env::join_paths(paths).expect("PATH"))
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .stdin(Stdio::null());
        for name in ["BEADS_DIR", "BDM_SESSION", "TMUX", "LINEAR_API_KEY"] {
            command.env_remove(name);
        }
        command
    }

    fn run(&self, program: &str, args: &[&str]) -> String {
        let output = self.command(program, args).output().expect(program);
        assert!(output.status.success(), "{program} {args:?}: {output:?}");
        String::from_utf8(output.stdout).expect("UTF-8")
    }

    fn start(&self, args: &[&str]) -> Output {
        let args = [&["course", "start", "--json"], args].concat();
        self.command(BDM, &args).output().expect("bdm")
    }

    /// Starts a voyage and waits for its end or its question.
    fn play(&self, args: &[&str]) -> Progress {
        let output = self.start(args);
        assert!(output.status.success(), "{output:?}");
        let started: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        assert_eq!(started["progress"]["simulation"], false);
        self.wait(started["start"]["id"].as_str().expect("id"))
    }

    fn wait(&self, id: &str) -> Progress {
        let paths = Paths::new(self.base.join("config"), self.base.join("data"));
        let store = CourseStore::for_workspace(&paths, &self.root.join(".beads"));
        let deadline = Instant::now() + WAIT;
        loop {
            let p = store.status(id).expect("status").progress;
            let runs = matches!(
                p.state,
                State::Starting | State::Resuming | State::Running | State::Waiting
            );
            // The driver writes the place of a question last.
            let asks = serde_json::to_value(&p.question).expect("JSON")["place"] == "pending";
            if !runs && !asks {
                return p;
            }
            assert!(Instant::now() < deadline, "{p:?}\n{}", self.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.base.join("bin/records/log")).unwrap_or_default()
    }

    /// The beads with a link to Linear.
    fn linked(&self) -> Vec<Value> {
        let args = ["list", "--all", "--external-contains=linear.app", "--json"];
        serde_json::from_str(&self.run("bd", &args)).expect("JSON")
    }

    /// The names of the reader sessions that started.
    fn readers(&self) -> Vec<String> {
        let starts = std::fs::read_to_string(self.base.join("bin/records/starts"));
        let starts = starts.unwrap_or_default();
        let readers = starts.lines().filter(|name| !name.starts_with("voyage-"));
        readers.map(str::to_owned).collect()
    }
}

fn enabled() -> bool {
    let on = std::env::var("BDM_CONTRACT_TESTS").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set BDM_CONTRACT_TESTS=1 to run the tests with the real bd");
    }
    on
}

fn reason(progress: &Progress) -> &str {
    progress.reason.as_deref().unwrap_or_default()
}

#[test]
fn one_linear_issue_becomes_one_clear_bead() {
    if !enabled() {
        return;
    }
    let project = Project::new();
    let import = ["--navpoint", "import-linear", "--linear", "ENG-123"];
    let failed = project.play(&import);
    assert_eq!(failed.state, State::Failed);
    assert!(reason(&failed).contains("LINEAR_API_KEY"), "{failed:?}");
    assert!(project.linked().is_empty());

    // The import, a question, the answer in the inbox and the second read.
    project.run("bd", &["config", "set", "linear.api_key", "lin_api_Test1"]);
    let open = project.play(&[&COURSE[..], &["--linear", "eng-123"]].concat());
    assert_eq!(open.state, State::Decision, "{open:?}\n{}", project.log());
    assert!(reason(&open).contains("CSV or JSON?"), "{open:?}");
    let bead = open.facts[&Fact::Bead].clone();
    let linked = project.linked();
    assert_eq!(linked.len(), 1, "{linked:?}");
    assert_eq!(linked[0]["id"], bead.as_str());
    let url = "https://linear.app/acme/issue/ENG-123";
    assert_eq!(linked[0]["external_ref"], url);
    assert_eq!(open.attempts[0].evidence, [url]);
    let question = serde_json::to_value(&open.question).expect("JSON");
    let record = question["place"]["inbox"].as_str().expect("a record");
    let answer = ["decisions", "answer", record, "--option", "retry"];
    project.run(BDM, &[&answer[..], &["--reason", "Only CSV"]].concat());
    project.run(BDM, &["course", "resume", &open.id]);
    let done = project.wait(&open.id);
    assert_eq!(done.state, State::Completed, "{done:?}\n{}", project.log());
    assert!(done.facts.contains_key(&Fact::Requirements));
    let readers = project.readers();
    assert_eq!(readers.len(), 2, "{readers:?}");
    let data = project.base.join("data");
    let read = |name: String| std::fs::read_to_string(data.join(name)).expect("agent file");
    let prompt = read(format!("{}.prompt", readers[1]));
    assert!(prompt.contains("Make a CSV export."), "{prompt}");
    let env = read(format!("{}.env", readers[1]));
    for name in ["LINEAR_", "BEADS_DIR", "DOLT_ROOT_PATH"] {
        assert!(!env.contains(name), "{env}");
    }
    // No agent works on the bead.
    assert_eq!(project.linked()[0]["status"], "open");

    // A second import uses the same bead.
    let again = project.play(&import);
    assert_eq!(again.state, State::Completed, "{again:?}");
    assert_eq!(again.facts[&Fact::Bead], bead);
    assert_eq!(project.linked().len(), 1);

    let link = format!("--external-ref={url}/other");
    project.run("bd", &["create", "--title", "Copy", &link]);
    let ambiguous = project.play(&import);
    assert_eq!(ambiguous.state, State::Failed);
    assert!(
        reason(&ambiguous).contains(&bead) && reason(&ambiguous).contains("Copy"),
        "{ambiguous:?}"
    );
    assert_eq!(project.linked().len(), 2);
    assert_eq!(project.readers().len(), 2);
}

#[test]
fn a_bead_that_bd_cannot_read_stops_before_an_agent_and_a_worker_cannot_start() {
    if !enabled() {
        return;
    }
    let project = Project::new();
    let stopped = project.play(&["--navpoint", "read-bead", "--bead", "none-1"]);
    assert_eq!(stopped.state, State::Interrupted);
    assert!(reason(&stopped).contains("none-1"), "{stopped:?}");
    assert!(project.readers().is_empty());

    let refused = project.start(&["--bead", "none-2", "--navpoint", "implement"]);
    assert!(!refused.status.success());
    let text = String::from_utf8_lossy(&refused.stdout);
    assert!(text.contains("implement is not available"), "{text}");
}
