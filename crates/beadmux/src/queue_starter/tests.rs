//! Tests of the starter with a fake `tmux` that keeps its sessions in files.
//! No test starts an agent.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use beadmux_beads::BeadStatus;
use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
use beadmux_core::agent::root_lock::LockProgram;
use beadmux_core::config::QueueConfig;
use beadmux_core::course::{Course, CourseStore, examples, new_voyage_id};
use beadmux_core::delegate::{SessionIdentity, StepCaller};
use beadmux_core::queue::{Adder, QueueEntry, QueuedWorkflow};
use beadmux_core::runtime::RuntimeOptions;
use beadmux_core::{AgentRegistry, Config, Paths};
use beadmux_testutil::until_free_async;

use super::*;

pub(crate) struct Fixture {
    _dir: tempfile::TempDir,
    pub(crate) base: PathBuf,
    pub(crate) config: Config,
    pub(crate) beads: Arc<FakeBeadsClient>,
}

impl Fixture {
    /// A project with the open beads `x-1`, `x-2` and `x-3`, and one agent
    /// slot.
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(base.join("project/.beads")).unwrap();
        beadmux_testutil::fake_tmux(&base);
        beadmux_testutil::write_executable(base.join("agent"), "#!/bin/sh\nexit 0\n");
        let mut config = Config::default();
        config.agent.sandbox = false;
        config
            .agents
            .entry("claude".to_owned())
            .or_default()
            .command = Some(base.join("agent").display().to_string());
        config.queue = QueueConfig {
            max_agents: 1,
            // The free memory of the test machine must not decide.
            need_mib: 0,
            ..QueueConfig::default()
        };
        let beads = ["x-1", "x-2", "x-3"].map(|id| bead(id, "Title"));
        Self {
            _dir: dir,
            base,
            config,
            beads: Arc::new(FakeBeadsClient::with_beads(beads.to_vec())),
        }
    }

    fn paths(&self) -> Paths {
        Paths::new(self.base.join("config"), self.base.join("data"))
    }

    fn workspace(&self) -> PathBuf {
        self.base.join("project/.beads")
    }

    pub(crate) fn store(&self) -> QueueStore {
        QueueStore::for_workspace(&self.paths(), &self.workspace())
    }

    async fn runtime(&self) -> Runtime {
        let socket = "bdm-test-starter".to_owned();
        let tmux = beadmux_tmux::Tmux::new(socket.clone()).with_binary(self.base.join("tmux"));
        let bwrap = beadmux_testutil::fake_bwrap(&self.base);
        let options = RuntimeOptions {
            tmux_socket: socket,
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            project_root: self.base.join("project"),
            workspace: self.workspace(),
            monitor_interval: Duration::from_secs(60),
            gh: self.base.join("no-gh"),
            lock_program: Some(LockProgram::Bubblewrap(bwrap)),
        };
        let agents = AgentRegistry::builtin().unwrap();
        Runtime::open_with_tmux(self.paths(), self.config.clone(), agents, options, tmux)
            .await
            .unwrap()
    }

    /// The parts of a new `bdm` process of the operator.
    pub(crate) async fn env(&self) -> DelegateEnv {
        DelegateEnv {
            config: Arc::new(self.config.clone()),
            paths: self.paths(),
            workspace: self.workspace(),
            project_root: self.base.join("project"),
            beads: self.beads.clone(),
            runtime: Some(self.runtime().await),
            caller: None,
        }
    }

    /// The starter of a new `bdm` process.
    async fn starter(&self) -> Starter {
        Starter::new(self.env().await, (80, 24)).unwrap()
    }

    fn add(&self, ids: &[&str]) {
        for id in ids {
            let store = self.store();
            store
                .add(Adder::Operator, id, None, None, Utc::now())
                .unwrap();
        }
    }

    /// Adds the steps `course` on the bead `id`. Gives the id of the run.
    fn add_workflow(&self, id: &str, course: Course) -> String {
        let run = new_voyage_id();
        let workflow = QueuedWorkflow {
            run: run.clone(),
            course,
            inputs: [(beadmux_core::course::Fact::Bead, id.to_owned())].into(),
            publish: None,
        };
        let store = self.store();
        store
            .add_workflow(Adder::Operator, id, workflow, Utc::now())
            .unwrap();
        run
    }

    fn voyages(&self) -> CourseStore {
        CourseStore::for_workspace(&self.paths(), &self.workspace())
    }

    /// The run of each session record, in the order of the starts.
    fn session_runs(&self) -> Vec<String> {
        let store = beadmux_core::SessionStore::for_workspace(&self.paths(), &self.workspace());
        let sessions = store.load().unwrap();
        sessions
            .iter()
            .map(beadmux_core::runs::session_run)
            .collect()
    }

    pub(crate) fn entry(&self, id: &str) -> QueueEntry {
        self.store().load().unwrap().entry(id).unwrap().clone()
    }

    pub(crate) fn queue(&self) -> Vec<String> {
        let entries = self.store().load().unwrap().entries;
        entries.into_iter().map(|entry| entry.bead).collect()
    }

    /// The sessions that started, in this order.
    fn starts(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.base.join("starts")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.base.join(name), text).unwrap();
    }

    fn remove(&self, name: &str) {
        std::fs::remove_file(self.base.join(name)).unwrap();
    }

    /// A live agent that this project did not start through the queue.
    fn live(&self, name: &str, bead: &str, project: &Path) {
        let pane = format!("{bead}|~|claude|~|{}", project.display());
        self.write(&format!("{name}.pane"), &pane);
    }

    /// Moves the last start of all entries to the past, so its wait is over.
    fn end_wait(&self) {
        let project = self.paths().project_dir(&self.workspace());
        let file = project.join("queue.json");
        let text = std::fs::read_to_string(&file).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        for entry in value["entries"].as_array_mut().unwrap() {
            if entry["start"].is_object() {
                entry["start"]["at"] = "2026-01-01T00:00:00Z".into();
            }
        }
        std::fs::write(file, value.to_string()).unwrap();
    }

    fn claims(&self) -> usize {
        self.beads.calls(FakeOp::Claim)
    }
}

/// The events of the next step that starts an entry. A lock that a start or a
/// count released can stay for a moment, and then the step starts nothing.
async fn next_start(starter: &mut Starter) -> Vec<Event> {
    until_free_async(async || {
        let events = starter.step().await.unwrap();
        (!events.is_empty()).then_some(events)
    })
    .await
}

fn started(events: &[Event]) -> Vec<&str> {
    fn bead(event: &Event) -> &str {
        match event {
            Event::Started { bead, .. } => bead.as_str(),
            Event::Failed { bead, error } => panic!("{bead}: {error}"),
        }
    }
    events.iter().map(bead).collect()
}

#[tokio::test]
async fn the_next_entry_starts_when_an_agent_ends() {
    let fx = Fixture::new();
    fx.add(&["x-1", "x-2", "x-3"]);
    let mut starter = fx.starter().await;
    assert_eq!(started(&next_start(&mut starter).await), ["x-1"]);
    assert_eq!(fx.queue(), ["x-2", "x-3"]);
    // The machine is full, so no other bead gets a claim.
    assert!(starter.step().await.unwrap().is_empty());
    assert_eq!(fx.claims(), 1);

    // The agent exits.
    fx.write("bdm-x-1.dead", "");
    assert_eq!(started(&next_start(&mut starter).await), ["x-2"]);
    // The agent is idle for a moment, then it continues.
    for silent in ["5", "125", "0"] {
        fx.write("bdm-x-2.silent", silent);
        assert!(starter.step().await.unwrap().is_empty(), "{silent}");
    }
    // The agent is finished, and its session stays.
    fx.write("bdm-x-2.silent", "181");
    assert_eq!(started(&next_start(&mut starter).await), ["x-3"]);
    assert_eq!(fx.starts(), ["bdm-x-1", "bdm-x-2", "bdm-x-3"]);
    assert!(fx.queue().is_empty());
}

#[tokio::test]
async fn the_agents_of_other_projects_and_other_starts_use_the_slots() {
    let mut fx = Fixture::new();
    fx.config.queue.max_agents = 2;
    fx.add(&["x-1"]);
    let mut starter = fx.starter().await;
    fx.live("bdm-y-1", "y-1", Path::new("/other/.beads"));
    // A start of `bdm start` of another process that is not complete.
    let manual = fx.runtime().await.take_slot().await;
    assert_eq!(manual.warning(), None);
    assert!(starter.step().await.unwrap().is_empty());
    // One more manual start continues with a warning.
    let above = fx.runtime().await.take_slot().await;
    let warning = above.warning().unwrap();
    assert!(warning.contains("the recommended number is 2"), "{warning}");
    drop((manual, above));
    assert_eq!(started(&next_start(&mut starter).await), ["x-1"]);
}

#[tokio::test]
async fn little_free_memory_and_a_pause_start_nothing_and_claim_nothing() {
    let mut fx = Fixture::new();
    fx.config.queue.need_mib = 1;
    fx.config.queue.reserve_mib = u32::MAX;
    fx.add(&["x-1"]);
    if beadmux_core::memory::free_memory().is_some() {
        let mut starter = fx.starter().await;
        assert!(starter.step().await.unwrap().is_empty());
        let full = fx.runtime().await.room(0).await.unwrap().full().unwrap();
        assert!(full.to_string().contains("the free memory is"), "{full}");
    }
    fx.config.queue.need_mib = 0;
    fx.store().set_paused(&StepCaller::Operator, true).unwrap();
    let mut starter = fx.starter().await;
    assert!(starter.step().await.unwrap().is_empty());
    assert_eq!((fx.claims(), fx.starts().len()), (0, 0));
    assert_eq!(fx.entry("x-1").start, None);
    fx.store().set_paused(&StepCaller::Operator, false).unwrap();
    assert_eq!(started(&next_start(&mut starter).await), ["x-1"]);
}

#[tokio::test]
async fn two_tuis_start_an_entry_one_time() {
    let mut fx = Fixture::new();
    fx.config.queue.max_agents = 5;
    fx.add(&["x-1", "x-2"]);
    let (mut a, mut b) = (fx.starter().await, fx.starter().await);
    let (first, second) = tokio::join!(a.step(), b.step());
    let events = [first.unwrap(), second.unwrap()].concat();
    assert_eq!(started(&events), ["x-1", "x-2"]);
    assert_eq!(fx.starts(), ["bdm-x-1", "bdm-x-2"]);
    // The other TUI takes over after the end of the first.
    fx.add(&["x-3"]);
    let mut other = if a.lock.is_some() {
        drop(a);
        b
    } else {
        drop(b);
        a
    };
    assert_eq!(started(&next_start(&mut other).await), ["x-3"]);
}

#[tokio::test]
async fn an_entry_that_cannot_start_keeps_its_place_and_does_not_stop_the_next() {
    let mut fx = Fixture::new();
    fx.config.queue.max_agents = 5;
    let mut taken = bead("x-1", "Title");
    taken.status = BeadStatus::InProgress;
    taken.assignee = Some("other@example.com".to_owned());
    let mut closed = bead("x-2", "Title");
    closed.status = BeadStatus::Closed;
    fx.beads
        .set_beads(vec![taken, closed, bead("x-3", "Title")]);
    fx.add(&["x-1", "x-2", "x-3"]);
    let agent = Adder::Session(SessionIdentity::unknown("bdm-root-project"));
    let store = fx.store();
    store.add(agent, "x-4", None, None, Utc::now()).unwrap();
    let mut starter = fx.starter().await;
    let events = starter.step().await.unwrap();
    assert!(
        matches!(&events[0], Event::Failed { bead, .. } if bead == "x-1"),
        "{events:?}"
    );
    assert_eq!(started(&events[1..]), ["x-3"]);
    assert_eq!(fx.queue(), ["x-1", "x-2", "x-4"]);
    // The claim of another person uses no attempt.
    let start = fx.entry("x-1").start.unwrap();
    assert_eq!((start.attempts, start.running), (0, false));
    assert!(start.error.is_some());
    // Not again at once.
    assert!(starter.step().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_start_that_fails_stops_after_three_attempts_and_keeps_no_slot() {
    let fx = Fixture::new();
    fx.add(&["x-1"]);
    let mut starter = fx.starter().await;
    for attempt in 1..=3 {
        // An agent that exits at once is also a failure.
        let mode = if attempt == 2 { "exits" } else { "fail" };
        fx.write(mode, "");
        let events = next_start(&mut starter).await;
        fx.remove(mode);
        assert!(matches!(&events[..], [Event::Failed { .. }]), "{events:?}");
        assert_eq!(fx.entry("x-1").start.unwrap().attempts, attempt);
        let runtime = fx.runtime().await;
        until_free_async(async || (runtime.room(0).await.unwrap().used() == 0).then_some(())).await;
        assert!(starter.step().await.unwrap().is_empty());
        fx.end_wait();
        if mode == "exits" {
            // The operator removes the session.
            fx.remove("bdm-x-1.pane");
            fx.remove("bdm-x-1.dead");
            beadmux_core::SessionStore::for_workspace(&fx.paths(), &fx.workspace())
                .update(Vec::clear)
                .unwrap();
        }
    }
    assert!(starter.step().await.unwrap().is_empty());
    assert_eq!(fx.starts().len(), 1);
}

#[tokio::test]
async fn a_crash_between_the_reservation_and_the_start_loses_no_slot_and_no_bead() {
    let fx = Fixture::new();
    fx.add(&["x-1"]);
    // The process ends after the reservation and the begin.
    let slot = fx.runtime().await.try_slot(0).await.unwrap();
    fx.store()
        .begin_start(&fx.entry("x-1"), Utc::now())
        .unwrap();
    assert!(fx.runtime().await.try_slot(0).await.is_err());
    drop(slot);

    let mut starter = fx.starter().await;
    assert!(starter.step().await.unwrap().is_empty());
    let start = fx.entry("x-1").start.unwrap();
    assert_eq!((start.attempts, start.running), (1, false));
    fx.end_wait();
    assert_eq!(started(&next_start(&mut starter).await), ["x-1"]);
}

#[tokio::test]
async fn a_crash_after_the_start_does_not_start_the_bead_again() {
    let fx = Fixture::new();
    fx.add(&["x-1"]);
    fx.store()
        .begin_start(&fx.entry("x-1"), Utc::now())
        .unwrap();
    let runtime = fx.runtime().await;
    let brief = beadmux_core::BeadBrief::default();
    let options = StartOptions::default();
    runtime
        .start_agent_with("x-1", &brief, options)
        .await
        .unwrap();
    // The agent ended before the next `bdm`.
    fx.write("bdm-x-1.dead", "");
    let run = fx.entry("x-1").run();
    let mut starter = fx.starter().await;
    assert!(starter.step().await.unwrap().is_empty());
    assert!(fx.queue().is_empty());
    assert_eq!(fx.starts(), ["bdm-x-1"]);
    // The session gets the id that the crash lost.
    assert_eq!(fx.session_runs(), [run]);
}

#[tokio::test]
async fn the_session_has_the_id_of_its_entry() {
    let fx = Fixture::new();
    fx.add(&["x-1"]);
    let run = fx.entry("x-1").run();
    let mut starter = fx.starter().await;
    assert_eq!(started(&next_start(&mut starter).await), ["x-1"]);
    assert_eq!(fx.session_runs(), [run]);
    assert_eq!(fx.claims(), 1);
}

#[tokio::test]
async fn a_queued_workflow_becomes_its_voyage_one_time() {
    let mut fx = Fixture::new();
    fx.config.queue.max_agents = 5;
    let run = fx.add_workflow("x-1", examples::requirements());
    let entry = fx.entry("x-1");
    let (mut a, mut b) = (fx.starter().await, fx.starter().await);
    let (first, second) = tokio::join!(a.step(), b.step());
    let events = [first.unwrap(), second.unwrap()].concat();
    assert_eq!(started(&events), ["x-1"]);
    assert!(fx.queue().is_empty());
    assert!(fx.voyages().has_voyage(&run));
    assert_eq!(fx.starts(), std::slice::from_ref(&run));

    // A stop before the removal of the entry does not start it again.
    drop((a, b));
    let workflow = entry.workflow.unwrap();
    fx.store()
        .add_workflow(Adder::Operator, "x-1", workflow, Utc::now())
        .unwrap();
    let mut starter = fx.starter().await;
    until_free_async(async || {
        assert!(starter.step().await.unwrap().is_empty());
        fx.queue().is_empty().then_some(())
    })
    .await;
    assert_eq!(fx.starts(), [run]);
}

#[tokio::test]
async fn an_entry_that_publishes_or_is_paused_waits_and_the_next_one_starts() {
    let mut fx = Fixture::new();
    fx.config.queue.max_agents = 5;
    fx.add_workflow("x-1", examples::ci_before_pr());
    fx.add(&["x-2", "x-3"]);
    fx.store()
        .set_run_paused(&StepCaller::Operator, "x-2", true)
        .unwrap();
    let mut starter = fx.starter().await;
    assert_eq!(started(&next_start(&mut starter).await), ["x-3"]);
    assert!(starter.step().await.unwrap().is_empty());
    assert_eq!(fx.queue(), ["x-1", "x-2"]);
    assert_eq!(fx.starts(), ["bdm-x-3"]);
    assert_eq!(fx.entry("x-1").start, None);

    // Cancelled entries start nothing.
    for id in ["x-1", "x-2"] {
        fx.store().remove(&StepCaller::Operator, id).unwrap();
    }
    assert!(starter.step().await.unwrap().is_empty());
    assert_eq!((fx.starts().len(), fx.claims()), (1, 1));
}

#[tokio::test]
async fn an_agent_session_starts_no_entry() {
    let fx = Fixture::new();
    let mut env = fx.starter().await.env;
    env.caller = Some("bdm-root-project".to_owned());
    assert!(Starter::new(env, (80, 24)).is_none());
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(dir);
    command.args(["-c", "user.name=test", "-c", "user.email=test@example.com"]);
    let output = command.args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[tokio::test]
async fn a_new_worktree_gets_the_copy_list_and_the_start_gives_its_warnings() {
    let mut fx = Fixture::new();
    let root = fx.base.join("project");
    fx.write("project/.gitignore", ".env\n.beads\n");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    fx.write("project/.env", "main\n");
    fx.write("project/key", "main\n");
    std::os::unix::fs::symlink("key", root.join("link")).unwrap();
    let entries = [".env", "key", "link", "missing"];
    fx.config.agent.worktree_copy = entries.map(PathBuf::from).to_vec();
    fx.add(&["x-1"]);
    let mut starter = fx.starter().await;
    let events = next_start(&mut starter).await;
    let [Event::Started { warnings, .. }] = &events[..] else {
        panic!("no start");
    };
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].contains("\"link\" is not copied"),
        "{warnings:?}"
    );
    assert!(warnings[1].contains("git does not ignore the copy of \"key\""));
    let tree = root.join(".bdm/worktrees/bdm-x-1");
    assert_eq!(std::fs::read(tree.join(".env")).unwrap(), b"main\n");

    // The next start uses the worktree again.
    std::fs::remove_file(tree.join(".env")).unwrap();
    fx.write("bdm-x-1.dead", "");
    let runtime = fx.runtime().await;
    let brief = beadmux_core::BeadBrief::default();
    let start = runtime.start_agent_with("x-1", &brief, StartOptions::default());
    let started = start.await.unwrap();
    assert_eq!(started.view.session.worktree.unwrap().path, tree);
    assert_eq!(started.warnings, []);
    assert!(!tree.join(".env").exists());

    // The worktree of a review gets no copy.
    let review = beadmux_core::BranchReview {
        branch: "bead/x-1".to_owned(),
        base: "main".to_owned(),
        head_oid: git(&tree, &["rev-parse", "HEAD"]),
    };
    let start = runtime.start_branch_review("x-1", &review, StartOptions::default());
    let started = start.await.unwrap();
    assert_eq!(started.warnings, []);
    let tree = started.view.session.worktree.unwrap().path;
    assert!(tree.join(".gitignore").is_file());
    assert!(!tree.join(".env").exists());
}

/// The caller of the starter is the operator, and this is no approval.
#[tokio::test]
async fn a_stage_or_a_publishing_without_an_approval_starts_nothing() {
    let mut fx = Fixture::new();
    fx.config.queue.max_agents = 5;
    fx.add(&["x-1", "x-3"]);
    fx.add_workflow("x-2", examples::ci_before_pr());
    let file = fx.store().record_file();
    let text = std::fs::read_to_string(&file).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    // The file has a stage and a publishing, and no approval for them.
    let stage = serde_json::json!({"promotion": {"base": "main", "to": "main", "route": []}});
    value["entries"][0]["confirmed"] = stage;
    for index in [0, 2] {
        value["entries"][index]["approved_at"] = serde_json::Value::Null;
    }
    std::fs::write(file, value.to_string()).unwrap();
    let mut starter = fx.starter().await;
    assert_eq!(started(&next_start(&mut starter).await), ["x-3"]);
    assert!(starter.step().await.unwrap().is_empty());
    assert_eq!(fx.queue(), ["x-1", "x-2"]);
    assert_eq!((fx.starts(), fx.claims()), (vec!["bdm-x-3".to_owned()], 1));
    for id in ["x-1", "x-2"] {
        assert_eq!(fx.entry(id).start, None);
    }
}

/// The bead has a stage that nobody confirmed at the approval.
#[tokio::test]
async fn an_unconfirmed_stage_gives_no_consent_at_the_start() {
    let mut fx = Fixture::new();
    let root = fx.base.join("project");
    fx.write("project/.gitignore", ".beads\n");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    fx.config.promote.stages = vec![beadmux_core::promote::Stage {
        name: "main".to_owned(),
        branch: "main".to_owned(),
        via: beadmux_core::promote::Via::Pr,
    }];
    let mut staged = bead("x-1", "Title");
    staged.metadata = [("bdm_promote".to_owned(), "main".to_owned())].into();
    fx.beads.set_beads(vec![staged]);
    fx.add(&["x-1"]);
    let mut starter = fx.starter().await;
    assert_eq!(started(&next_start(&mut starter).await), ["x-1"]);
    let sessions = beadmux_core::SessionStore::for_workspace(&fx.paths(), &fx.workspace());
    let session = sessions.load().unwrap().remove(0);
    assert!(session.promotion.is_none_or(|found| found.is_none()));
}
