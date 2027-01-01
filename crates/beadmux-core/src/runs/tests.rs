//! The runs of a mixed workspace. The files in `fixtures/` have the present
//! formats, and a test changes single values.

use std::fs;
use std::path::PathBuf;

use beadmux_beads::{Bead, BeadStatus, fake};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use super::*;
use crate::AgentSession;
use crate::course::CourseStore;
use crate::decisions;
use crate::delegate::RunStore;
use crate::delegate::run::lock;
use crate::flock::Flock;
use crate::paths::Paths;
use crate::promote::{RouteStep, SessionPromotion, Via};
use crate::queue::QueueStore;
use crate::runtime::SessionView;
use crate::session::model::Worktree;
use crate::session::store::SessionStore;
use crate::worktree::{WorktreeCounts, WorktreeState};

const VOYAGE: &str = "voyage-0123456789ab";
const DELEGATED: &str = "run-1a2b3c4d";
const DELIVER: &str = "run-5e6f7a8b";
const OPERATION: &str = "6f1c2a3e-0000-4000-8000-000000000002";
/// The actions of a queue entry without an approval.
const IN_QUEUE: [ActionKind; 3] = [ActionKind::Approve, ActionKind::Remove, ActionKind::Inspect];

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn start() -> Value {
    fixture(include_str!("fixtures/start.json"))
}

fn progress() -> Value {
    fixture(include_str!("fixtures/progress.json"))
}

fn delegated() -> Value {
    fixture(include_str!("fixtures/delegated.json"))
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

/// Sets each `/path/of/a/value` of `record`.
fn with<const N: usize>(mut record: Value, changes: [(&str, Value); N]) -> Value {
    for (path, value) in changes {
        let (parent, key) = path.rsplit_once('/').unwrap();
        match record.pointer_mut(parent).unwrap() {
            Value::Object(map) => drop(map.insert(key.to_owned(), value)),
            Value::Array(list) => list[key.parse::<usize>().unwrap()] = value,
            _ => panic!("{path}"),
        }
    }
    record
}

/// A workspace with its records, its sessions and its beads.
struct Space {
    _dir: tempfile::TempDir,
    paths: Paths,
    workspace: PathBuf,
    views: Vec<SessionView>,
    beads: Vec<Bead>,
    /// The locks of the drivers that run.
    drivers: Vec<Flock>,
}

impl Space {
    fn empty() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("app/.beads");
        fs::create_dir_all(&workspace).unwrap();
        let beads = (1..=9).map(|n| fake::bead(&format!("t-{n}"), &format!("Title {n}")));
        let mut beads: Vec<Bead> = beads.collect();
        for index in [2, 3] {
            beads[index].parent = Some(beads[8].id.clone());
        }
        beads[8].issue_type = "epic".into();
        Self {
            paths: Paths::new(dir.path().join("config"), dir.path().join("data")),
            _dir: dir,
            workspace,
            views: Vec::new(),
            beads,
            drivers: Vec::new(),
        }
    }

    /// A voyage on t-1, two independent agents on t-2, a coordinated run on
    /// the epic t-9 with two helpers, a project session with a helper, and a
    /// queue entry for t-5.
    fn mixed() -> Self {
        let mut space = Self::empty();
        space.sessions(include_str!("fixtures/sessions.json"));
        space.voyage(&start(), &progress(), true);
        space.delegate(&delegated());
        space.queue(&fixture(include_str!("fixtures/queue.json")));
        space
    }

    /// Writes the session records. Each session runs.
    fn sessions(&mut self, text: &str) {
        let store = SessionStore::for_workspace(&self.paths, &self.workspace);
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path(), text).unwrap();
        for session in store.load().unwrap() {
            self.view(session, AgentStatus::Running);
        }
    }

    fn view(&mut self, session: AgentSession, status: AgentStatus) {
        self.views.push(SessionView {
            last_activity: session.created_at,
            session,
            status,
            attached: false,
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        });
    }

    fn session(&mut self, name: &str) -> &mut SessionView {
        let mut views = self.views.iter_mut();
        views.find(|view| view.session.name == name).unwrap()
    }

    /// Writes a voyage. `drives`: its driver runs.
    fn voyage(&mut self, start: &Value, progress: &Value, drives: bool) {
        let store = CourseStore::for_workspace(&self.paths, &self.workspace);
        let id = progress["id"].as_str().unwrap();
        let dir = store.voyage_dir(id).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("start.json"), start.to_string()).unwrap();
        fs::write(dir.join("progress.json"), progress.to_string()).unwrap();
        let driver = dir.join("driver.lock");
        if drives {
            self.drivers.push(lock(&driver).unwrap());
        } else {
            fs::write(driver, "").unwrap();
        }
    }

    fn delegate(&self, run: &Value) -> PathBuf {
        let store = RunStore::for_workspace(&self.paths, &self.workspace);
        let id = run["id"].as_str().unwrap();
        let dir = store.run_dir(id).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(store.record_file(id).unwrap(), run.to_string()).unwrap();
        dir
    }

    fn queue(&self, queue: &Value) {
        let file = QueueStore::for_workspace(&self.paths, &self.workspace).record_file();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, queue.to_string()).unwrap();
    }

    fn close(&mut self, index: usize) {
        self.beads[index - 1].status = BeadStatus::Closed;
    }

    fn runs(&self) -> Runs {
        let (views, beads) = (self.views.clone(), self.beads.clone());
        Work::read(&self.paths, &self.workspace, Ok(views), Ok(beads)).runs()
    }

    /// The only run of a workspace with one voyage.
    fn only(progress: &Value) -> Run {
        let mut space = Self::empty();
        space.voyage(&start(), progress, false);
        let runs = space.runs();
        assert_eq!(runs.problems, []);
        let [run] = &runs.runs[..] else {
            panic!("{runs:?}");
        };
        run.clone()
    }
}

fn names(run: &Run) -> Vec<(Role, &str, bool)> {
    let agents = run.agents.iter();
    agents
        .map(|agent| (agent.role, agent.session.as_str(), agent.is_present))
        .collect()
}

fn kinds(run: &Run) -> Vec<ActionKind> {
    run.actions.iter().map(|action| action.kind).collect()
}

fn needs(run: &Run) -> Vec<Need> {
    run.requests.iter().map(|request| request.need).collect()
}

/// A voyage that waits for its CI after its implementation.
fn waits_for_ci() -> Value {
    let attempt = json!({
        "navpoint": "check-ci",
        "number": 1,
        "started_at": "2026-12-20T10:50:00Z",
        "deadline": "2026-12-20T12:50:00Z",
        "operation": OPERATION,
        "outcome": { "waiting": "2 checks of the pushed commit did not finish" },
        "evidence": [],
        "finished_at": null,
    });
    let passed = json!({ "passed": { "commit": "a".repeat(40) } });
    let mut progress = with(
        progress(),
        [
            ("/state", json!("waiting")),
            ("/current", json!("check-ci")),
            (
                "/attempts/0/operation",
                json!("6f1c2a3e-0000-4000-8000-000000000001"),
            ),
            ("/attempts/0/outcome", passed),
            ("/attempts/0/finished_at", json!("2026-12-20T10:30:00Z")),
        ],
    );
    progress["attempts"].as_array_mut().unwrap().push(attempt);
    progress
}

fn deliver() -> Value {
    with(
        delegated(),
        [
            ("/id", json!(DELIVER)),
            ("/mode", json!("deliver")),
            ("/source_run", json!(DELEGATED)),
            ("/scope", json!({ "epic": null, "beads": ["t-4"] })),
            ("/beads", json!({})),
        ],
    )
}

/// An open decision record of `data`, made at `created`.
fn question(data: &Value, created: &str) -> Bead {
    let mut bead = fake::bead("t-20", "Use A or B?");
    bead.issue_type = decisions::ISSUE_TYPE.into();
    bead.labels = vec![decisions::LABEL.into()];
    bead.created_at = at(created);
    bead.metadata
        .insert(decisions::METADATA_KEY.into(), data.to_string());
    bead
}

#[test]
fn a_mixed_workspace_shows_each_execution_one_time() {
    let space = Space::mixed();
    let runs = space.runs();
    assert_eq!(runs.problems, []);
    let agents = runs.runs.iter().flat_map(|run| &run.agents);
    let present = agents.filter(|agent| agent.is_present);
    let mut sessions: Vec<&str> = present.map(|agent| agent.session.as_str()).collect();
    sessions.sort_unstable();
    let views = space.views.iter();
    let mut all: Vec<&str> = views.map(|view| view.session.name.as_str()).collect();
    all.sort_unstable();
    assert_eq!(sessions, all, "each session is in one run");

    let voyage = runs.find(VOYAGE).unwrap();
    assert_eq!(voyage.source, Source::Voyage);
    assert_eq!(voyage.title, "Branch CI before PR");
    assert_eq!(names(voyage), [(Role::Worker, "bdm-t-1", true)]);
    assert_eq!(voyage.scope.beads[0].title.as_deref(), Some("Title 1"));
    let current = voyage.current.as_ref().unwrap();
    assert_eq!((current.id.as_str(), current.attempt), ("implement", 1));

    let run = runs.find(DELEGATED).unwrap();
    assert_eq!(
        names(run),
        [
            (Role::Coordinator, "bdm-root-project", true),
            (Role::Worker, "bdm-t-3", true),
            (Role::Worker, "bdm-t-4", false),
            (Role::Reviewer, "bdm-review-pr-12", true),
        ]
    );
    assert_eq!((run.group, run.state), (Group::Running, State::Running));
    assert_eq!(run.scope.epic.as_deref(), Some("t-9"));
    assert_eq!(runs.find("t-9").unwrap().id, DELEGATED);
    let beads: Vec<&str> = run.scope.beads.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(beads, ["t-3", "t-4"]);
    let progress = Progress {
        done: 1,
        total: Some(2),
        unit: Unit::Beads,
    };
    assert_eq!(run.progress, progress);

    // Two agents on one bead are two runs, so the bead gives no run.
    let first = runs.find("bdm-t-2").unwrap();
    let second = runs.find("bdm-t-2-2").unwrap();
    assert_ne!(first.id, second.id);
    let error = runs.find("t-2").unwrap_err();
    let ambiguous = FindError::Ambiguous {
        target: "t-2".into(),
        ids: vec![second.id.clone(), first.id.clone()],
    };
    assert_eq!(error, ambiguous);

    let helper = runs.find("bdm-t-6").unwrap();
    let project = runs.find("bdm-root-project-2").unwrap();
    assert_eq!(helper.parent.as_ref(), Some(&project.id));
    assert!(project.scope.project);

    let queued = runs.find("t-5").unwrap();
    assert_eq!((queued.group, queued.state), (Group::Queued, State::Queued));
    assert_eq!(queued.queue.as_ref().unwrap().position, 1);
    let counts = Counts {
        needs_attention: 0,
        running: 6,
        queued: 1,
        finished: 0,
    };
    assert_eq!(runs.counts(), counts);
}

#[test]
fn a_reused_session_name_does_not_select_an_old_run() {
    let mut space = Space::mixed();
    // The agents of the two runs are gone. Later, the operator started new
    // agents with their names.
    for name in ["bdm-t-3", "bdm-t-1", "bdm-root-project"] {
        let session = &mut space.session(name).session;
        session.created_at = at("2026-12-21T08:00:00Z");
        session.agent_session_id = Some("new".into());
        session.owner = None;
    }
    space.drivers.clear();
    let failed = with(
        progress(),
        [
            ("/state", json!("failed")),
            ("/outstanding", Value::Null),
            (
                "/attempts/0/outcome",
                json!({ "failed": ["trouble", "timeout"] }),
            ),
            ("/attempts/0/finished_at", json!("2026-12-20T12:05:00Z")),
        ],
    );
    space.voyage(&start(), &failed, false);
    let runs = space.runs();
    for (name, old) in [
        ("bdm-t-3", DELEGATED),
        ("bdm-t-1", VOYAGE),
        ("bdm-root-project", DELEGATED),
    ] {
        let run = runs.find(name).unwrap();
        assert_eq!(run.source, Source::Session, "{name}");
        let old = runs.find(old).unwrap();
        let mut agents = old.agents.iter();
        let agent = agents.find(|agent| agent.session == name).unwrap();
        assert!(!agent.is_present && agent.status.is_none(), "{name}");
        assert!(!kinds(old).contains(&ActionKind::Attach), "{name}");
    }
    // The new agent is not the coordinator of the run.
    let run = runs.find(DELEGATED).unwrap();
    assert_eq!(run.state, State::Interrupted);
    assert_eq!(needs(run), [Need::Inspect]);
    assert!(kinds(run).contains(&ActionKind::Recover));
}

#[test]
fn a_record_without_an_identity_needs_a_start_during_the_run() {
    let mut space = Space::mixed();
    let mut old = delegated();
    old["version"] = json!(1);
    old["coordinator_start"] = Value::Null;
    old["beads"]["t-3"]["history"] = json!([]);
    space.delegate(&old);
    assert_eq!(space.runs().find("bdm-t-3").unwrap().id, DELEGATED);
    space.session("bdm-t-3").session.created_at = at("2026-12-20T10:59:00Z");
    let runs = space.runs();
    assert_eq!(runs.find("bdm-t-3").unwrap().source, Source::Session);
}

#[test]
fn a_launch_without_a_recorded_session_keeps_its_agent() {
    let mut space = Space::mixed();
    space.drivers.clear();
    let launch = with(progress(), [("/attempts/0/session", Value::Null)]);
    space.voyage(&start(), &launch, true);
    assert_eq!(space.runs().find("bdm-t-1").unwrap().id, VOYAGE);
}

#[test]
fn a_closed_bead_with_waiting_checks_stays_active() {
    let mut space = Space::empty();
    space.close(1);
    space.close(4);
    space.voyage(&start(), &waits_for_ci(), true);
    let dir = space.delegate(&deliver());
    let proposal = include_str!("fixtures/proposal.json");
    fs::write(dir.join("deliver.json"), proposal).unwrap();
    let runs = space.runs();
    assert_eq!(runs.problems, []);

    let run = runs.find("t-1").unwrap();
    assert_eq!(run.scope.beads[0].status, Some("closed"));
    assert_eq!((run.group, run.state), (Group::Running, State::Running));
    assert_eq!(run.outcome, None);
    let reason = run.reason.as_deref();
    assert_eq!(reason, Some("2 checks of the pushed commit did not finish"));
    assert_eq!(run.current.as_ref().unwrap().id, "check-ci");
    assert!(run.progress.done < run.progress.total.unwrap());

    let run = runs.find(DELIVER).unwrap();
    assert_ne!(run.group, Group::Finished);
    assert_eq!(run.outcome, None);
    assert_eq!(run.parent.as_deref(), Some(DELEGATED));
    let steps = run.steps.iter().map(|step| (step.id.as_str(), step.state));
    assert_eq!(
        steps.collect::<Vec<_>>(),
        [
            ("integrate", StepState::Done),
            ("review", StepState::Done),
            ("run-tests", StepState::Current),
        ]
    );
}

#[test]
fn a_coordinated_run_shows_each_bead_and_its_combined_result() {
    let space = Space::empty();
    let entry = |state: &str, note: &str| json!({ "state": state, "attempts": 2, "note": note, "updated_at": "2026-12-20T11:10:06Z" });
    let source = with(
        delegated(),
        [
            (
                "/scope",
                json!({ "epic": null, "beads": ["t-1", "t-3", "t-4", "t-5"] }),
            ),
            ("/state", json!("handed_off")),
            ("/beads/t-3", entry("failed", "the tests fail")),
        ],
    );
    let mut source = source;
    source["beads"]["t-5"] = entry("manual", "");
    space.delegate(&source);
    let only = space.runs();
    assert_eq!(only.find(DELEGATED).unwrap().combined, None);

    let dir = space.delegate(&deliver());
    let proposal = include_str!("fixtures/proposal.json");
    fs::write(dir.join("deliver.json"), proposal).unwrap();
    let runs = space.runs();
    assert_eq!(runs.problems, []);
    let run = runs.find(DELEGATED).unwrap();
    let work = run
        .work
        .iter()
        .map(|w| (w.bead.as_str(), w.label(), w.attempts));
    assert_eq!(
        work.collect::<Vec<_>>(),
        [
            ("t-1", "not started", 0),
            ("t-3", "failed", 2),
            ("t-4", "verified", 1),
            ("t-5", "manual", 2),
        ]
    );
    assert_eq!(run.work[1].reason.as_deref(), Some("the tests fail"));
    let combined = run.combined.as_ref().unwrap();
    assert_eq!(combined.run, DELIVER);
    assert_eq!(combined.beads, ["t-4"]);
    assert_eq!(combined.head.as_deref(), Some("3".repeat(40).as_str()));
    assert_eq!(
        runs.find(DELIVER).unwrap().combined.as_ref(),
        Some(combined)
    );
}

#[test]
fn old_evidence_does_not_complete_a_deliver_step() {
    let space = Space::empty();
    let dir = space.delegate(&deliver());
    let mut proposal = fixture(include_str!("fixtures/proposal.json"));
    let head = proposal["head"].clone();
    proposal["validations"][0]["ended_at"] = json!("2026-12-20T12:50:00Z");
    proposal["checks"] = json!([{
        "name": "test", "command": ["cargo", "test"], "required": true, "commit": head,
        "session": "bdm-checks-1", "sandbox": "strict", "result": "passed",
        "recorded_at": "2026-12-20T12:50:00Z",
    }]);
    let done = |proposal: &Value| {
        fs::write(dir.join("deliver.json"), proposal.to_string()).unwrap();
        let runs = space.runs();
        assert_eq!(runs.problems, []);
        runs.find(DELIVER).unwrap().progress.done
    };
    assert_eq!(done(&proposal), 3);
    proposal["head"] = json!("5".repeat(40));
    assert_eq!(done(&proposal), 1, "the review and the checks are old");
}

#[test]
fn each_end_and_each_stop_is_different() {
    let stop = |state: &str| {
        with(
            progress(),
            [("/state", json!(state)), ("/outstanding", Value::Null)],
        )
    };
    for (state, outcome) in [
        ("completed", Outcome::Completed),
        ("failed", Outcome::Failed),
        ("handed-off", Outcome::HandedOff),
    ] {
        let run = Space::only(&stop(state));
        assert_eq!((run.group, run.state), (Group::Finished, State::Finished));
        assert_eq!(run.outcome, Some(outcome));
        assert_eq!(run.ended_at, Some(run.updated_at));
    }
    let paused = Space::only(&stop("paused"));
    assert_eq!(
        (paused.group, paused.state),
        (Group::Running, State::Paused)
    );
    assert_eq!(
        kinds(&paused),
        [
            ActionKind::Resume,
            ActionKind::TakeOver,
            ActionKind::Inspect
        ]
    );

    // The driver of the record does not run.
    let interrupted = Space::only(&progress());
    assert_eq!(interrupted.state, State::Interrupted);
    assert_eq!(needs(&interrupted), [Need::Inspect]);
    let reason = interrupted.reason.unwrap();
    assert!(reason.contains("driver stopped"), "{reason}");

    let simulation = with(stop("completed"), [("/simulation", json!(true))]);
    assert!(Space::only(&simulation).simulation);

    let mut space = Space::mixed();
    for (state, expected, group) in [
        ("paused", State::Paused, Group::Running),
        // A worker still runs.
        ("handed_off", State::Finished, Group::Running),
    ] {
        space.delegate(&with(delegated(), [("/state", json!(state))]));
        let runs = space.runs();
        let run = runs.find(DELEGATED).unwrap();
        assert_eq!((run.state, run.group), (expected, group), "{state}");
    }
    for name in ["bdm-t-3", "bdm-review-pr-12"] {
        space.session(name).status = AgentStatus::Exited { code: Some(0) };
    }
    let runs = space.runs();
    let run = runs.find(DELEGATED).unwrap();
    assert_eq!(run.group, Group::Finished);
    assert_eq!(run.outcome, Some(Outcome::HandedOff));
}

#[test]
fn a_direct_agent_never_shows_as_completed() {
    let mut space = Space::empty();
    space.sessions(include_str!("fixtures/sessions.json"));
    space.close(2);
    let exited = |code| AgentStatus::Exited { code };
    let (ended, failed) = (Some(Outcome::Ended), Some(Outcome::Failed));
    for (status, state, outcome, group) in [
        (AgentStatus::Idle, State::Idle, None, Group::Running),
        (AgentStatus::Unknown, State::Unknown, None, Group::Running),
        (
            AgentStatus::Waiting,
            State::Waiting,
            None,
            Group::NeedsAttention,
        ),
        (exited(Some(0)), State::Finished, ended, Group::Finished),
        (exited(None), State::Finished, ended, Group::Finished),
        (exited(Some(2)), State::Finished, failed, Group::Finished),
    ] {
        space.session("bdm-t-2").status = status;
        let runs = space.runs();
        let run = runs.find("bdm-t-2").unwrap();
        assert_eq!((run.state, run.outcome, run.group), (state, outcome, group));
        assert_eq!(needs(run).is_empty(), group != Group::NeedsAttention);
        assert_eq!(run.progress.done, 0);
    }
}

#[test]
fn a_direct_run_tells_what_stays_with_the_operator() {
    let mut space = Space::empty();
    space.sessions(include_str!("fixtures/sessions.json"));
    let next = |space: &Space| space.runs().find("bdm-t-2").unwrap().next.clone();
    let view = space.session("bdm-t-2");
    view.status = AgentStatus::Idle;
    view.session.worktree = Some(Worktree {
        path: "/app/tree".into(),
        branch: "bead/t-2".to_owned(),
        chosen: false,
    });
    assert_eq!(next(&space), None, "the bead is open");
    space.close(2);
    assert!(next(&space).unwrap().starts_with("review bead/t-2, then"));
    space.session("bdm-t-2").session.promotion = Some(SessionPromotion {
        base: "main".to_owned(),
        to: "main".to_owned(),
        route: vec![RouteStep {
            branch: "main".to_owned(),
            via: Via::Pr,
        }],
    });
    assert_eq!(next(&space).unwrap(), "run bdm promote bdm-t-2");
    // All the work is in the base branch.
    let state = WorktreeState::Known(WorktreeCounts::default());
    space.session("bdm-t-2").worktree_state = Some(state);
    assert_eq!(next(&space), None);
    let view = space.session("bdm-t-2");
    view.worktree_state = None;
    view.status = AgentStatus::Running;
    assert_eq!(next(&space), None);
}

#[test]
fn a_queue_entry_keeps_each_reason() {
    let mut space = Space::empty();
    let queue = || fixture(include_str!("fixtures/queue.json"));
    let run = |space: &Space, queue: &Value| {
        space.queue(queue);
        space.runs().runs[0].clone()
    };
    let free = run(&space, &queue());
    assert_eq!(
        free.reason.as_deref(),
        Some("the queue starts it when an agent slot is free")
    );

    let waits = with(queue(), [("/entries/0/approved_at", Value::Null)]);
    let waits = run(&space, &waits);
    assert_eq!(needs(&waits), [Need::Approval]);
    assert_eq!(waits.state, State::Queued);
    assert_eq!(kinds(&waits), IN_QUEUE);

    let start = json!({
        "attempts": 3, "running": false, "at": "2026-12-20T10:50:00Z", "error": "no tmux",
    });
    let failed = run(&space, &with(queue(), [("/entries/0/start", start)]));
    assert_eq!(needs(&failed), [Need::Inspect]);
    assert!(failed.reason.as_deref().unwrap().contains("no tmux"));

    let paused = run(&space, &with(queue(), [("/paused", json!(true))]));
    assert_eq!(paused.group, Group::Queued);
    assert_eq!(paused.reason.as_deref(), Some("the queue is paused"));

    space.close(5);
    assert_eq!(needs(&run(&space, &queue())), [Need::Inspect]);

    // The queue started the entry and did not remove it yet.
    let session: AgentSession = serde_json::from_value(json!({
        "name": "bdm-t-5", "bead_id": "t-5", "agent": "claude", "workdir": "/work/app",
        "agent_session_id": null, "created_at": "2026-12-20T10:45:00Z",
    }))
    .unwrap();
    space.view(session, AgentStatus::Running);
    let runs = space.runs();
    assert_eq!(runs.runs.len(), 1);
    assert_eq!(runs.runs[0].source, Source::Session);
}

/// The queue, the failed start, the next start and the end are one run.
#[test]
fn a_queued_run_keeps_its_id_and_its_row() {
    let mut space = Space::empty();
    let queue = || fixture(include_str!("fixtures/queue.json"));
    let one = |space: &Space| {
        let runs = space.runs();
        assert_eq!(runs.problems, []);
        assert_eq!(runs.runs.len(), 1, "{runs:?}");
        runs.runs[0].clone()
    };
    space.queue(&queue());
    let id = one(&space).id;
    assert!(id.starts_with("queue-"));
    let session = |name: &str, minute: u32, run: Option<&str>| -> AgentSession {
        serde_json::from_value(json!({
            "name": name, "bead_id": "t-5", "agent": "claude", "workdir": "/work/app",
            "agent_session_id": null, "run": run,
            "created_at": format!("2026-12-20T10:{minute}:00Z"),
        }))
        .unwrap()
    };
    // The first agent exited at once.
    let first = session("bdm-t-5", 45, Some(&id));
    space.view(first, AgentStatus::Exited { code: Some(1) });
    let failed = json!({
        "attempts": 1, "running": false, "at": "2026-12-20T10:46:00Z", "error": "exited",
    });
    space.queue(&with(queue(), [("/entries/0/start", failed)]));
    let waits = one(&space);
    assert_eq!((&waits.id, waits.source), (&id, Source::Queue));
    assert_eq!(waits.agents.len(), 1);

    // The next start runs, and the crash of `bdm` lost the id in the record.
    let starts = json!({ "attempts": 2, "running": true, "at": "2026-12-20T10:48:00Z" });
    space.queue(&with(queue(), [("/entries/0/start", starts)]));
    space.view(session("bdm-t-5-2", 48, None), AgentStatus::Running);
    let active = one(&space);
    assert_eq!((&active.id, active.source), (&id, Source::Session));
    assert_eq!(active.agents.len(), 2);

    space.session("bdm-t-5-2").session.run = Some(id.clone());
    space.queue(&with(queue(), [("/entries", json!([]))]));
    let active = one(&space);
    assert_eq!((&active.id, active.group), (&id, Group::Running));
    assert_eq!(active.agents[0].session, "bdm-t-5-2");
}

#[test]
fn a_queued_workflow_shows_what_waits_for_a_permission_and_becomes_its_voyage() {
    let mut space = Space::empty();
    let id = progress()["id"].clone();
    let course = crate::course::examples::ci_before_pr();
    let work = json!({
        "run": id, "course": course, "inputs": {"bead": "t-1", "target": "main"},
        "publish": {"remote": "origin"},
    });
    let entry = |approved: Value| {
        json!({"version": 3, "entries": [{
            "bead": "t-1", "added_by": "operator", "added_at": "2026-12-20T10:40:00Z",
            "approved_at": approved, "workflow": work,
        }]})
    };
    space.queue(&entry(Value::Null));
    let run = space.runs().runs[0].clone();
    assert_eq!(needs(&run), [Need::Approval, Need::Approval]);
    assert_eq!(kinds(&run), IN_QUEUE);
    assert_eq!(run.steps.len(), course.navpoints.len());
    space.queue(&entry(json!("2026-12-20T10:41:00Z")));
    let run = space.runs().runs[0].clone();
    assert_eq!(needs(&run), [Need::Approval]);
    let text = serde_json::to_string(&run).unwrap();
    assert!(text.contains("publish to origin for main"), "{text}");

    // The voyage has the id of the entry, so a stop before the removal of the
    // entry gives no second row.
    space.voyage(&start(), &progress(), true);
    let runs = space.runs();
    assert_eq!(runs.runs.len(), 1, "{runs:?}");
    assert_eq!(json!(runs.runs[0].id), id);
    assert_ne!(runs.runs[0].source, Source::Queue);
}

#[test]
fn a_question_belongs_to_the_run_that_asked() {
    let mut space = Space::mixed();
    let beads = space.beads.clone();
    let by_session = || json!({ "v": 1, "session": "bdm-t-1" });
    for (data, created, owner) in [
        (
            json!({ "v": 1, "run": DELEGATED }),
            "2026-12-20T11:30:00Z",
            Some(DELEGATED),
        ),
        (by_session(), "2026-12-20T10:10:00Z", Some(VOYAGE)),
        // An earlier session with this name asked it.
        (by_session(), "2026-12-19T10:10:00Z", None),
    ] {
        space.beads = beads.clone();
        space.beads.push(question(&data, created));
        let runs = space.runs();
        let asks: Vec<&Run> = runs.runs.iter().filter(|r| r.needs_attention()).collect();
        let ids: Vec<&str> = asks.iter().map(|run| run.id.as_str()).collect();
        assert_eq!(ids, Vec::from_iter(owner), "{data}");
        if let [run] = asks[..] {
            assert_eq!(needs(run), [Need::Decision]);
            assert_eq!(run.requests[0].decision.as_deref(), Some("t-20"));
            assert_eq!(run.reason.as_deref(), Some("Use A or B?"));
            assert!(kinds(run).contains(&ActionKind::Answer));
        }
        space.beads.last_mut().unwrap().status = BeadStatus::Deferred;
        assert_eq!(space.runs().counts().needs_attention, 0, "deferred");
    }
}

#[test]
fn a_dialog_of_a_worker_shows_in_its_run() {
    let mut space = Space::mixed();
    space.session("bdm-t-3").status = AgentStatus::Waiting;
    let runs = space.runs();
    let run = &runs.runs[0];
    assert_eq!(run.id, DELEGATED);
    assert_eq!(needs(run), [Need::Dialog]);
    assert_eq!(run.requests[0].session.as_deref(), Some("bdm-t-3"));
    let summary = runs.summary(Utc::now());
    assert_eq!(summary.runs[0].waiting_sessions, ["bdm-t-3"]);
}

#[test]
fn a_plan_waits_for_the_operator() {
    let space = Space::mixed();
    let plan = with(
        delegated(),
        [("/mode", json!("plan")), ("/beads", json!({}))],
    );
    let dir = space.delegate(&plan);
    assert_eq!(needs(space.runs().find(DELEGATED).unwrap()), []);
    fs::write(dir.join("proposal.toml"), "").unwrap();
    let runs = space.runs();
    let run = runs.find(DELEGATED).unwrap();
    assert_eq!(needs(run), [Need::Approval]);
    assert_eq!(run.current.as_ref().unwrap().id, "apply");
}

#[test]
fn broken_and_newer_records_are_problems_and_hide_nothing() {
    let mut space = Space::mixed();
    let newer = with(
        progress(),
        [
            ("/id", json!("voyage-aaaaaaaaaaaa")),
            ("/version", json!(99)),
            ("/state", json!("completed")),
        ],
    );
    let id = ("/id", json!("voyage-aaaaaaaaaaaa"));
    space.voyage(&with(start(), [id]), &newer, false);
    let broken = with(delegated(), [("/id", json!("run-00000000"))]);
    fs::write(space.delegate(&broken).join("run.json"), "{").unwrap();
    space.queue(&json!({ "version": 99 }));

    let runs = space.runs();
    let problems = runs.problems.iter();
    let problems: Vec<_> = problems.map(|p| (p.source, p.run.as_deref())).collect();
    assert_eq!(
        problems,
        [
            ("delegated", Some("run-00000000")),
            ("queue", None),
            ("voyage", Some("voyage-aaaaaaaaaaaa")),
        ]
    );
    for id in ["run-00000000", "voyage-aaaaaaaaaaaa"] {
        let error = runs.find(id).unwrap_err();
        assert!(matches!(error, FindError::Unreadable { .. }), "{error}");
        assert!(runs.runs.iter().all(|run| run.id != id));
    }
    assert!(runs.find(VOYAGE).is_ok() && runs.find(DELEGATED).is_ok());
    assert_eq!(runs.summary(Utc::now()).problems, 3);
}

#[test]
fn without_tmux_and_bd_nothing_is_guessed() {
    let space = Space::mixed();
    let (tmux, bd) = (Err("no tmux".into()), Err("no bd".into()));
    let runs = Work::read(&space.paths, &space.workspace, tmux, bd).runs();
    let sources: Vec<&str> = runs.problems.iter().map(|p| p.source).collect();
    assert_eq!(sources, ["beads", "sessions"]);
    let agent = runs.find("bdm-t-2").unwrap();
    assert_eq!((agent.state, agent.outcome), (State::Unknown, None));
    let run = runs.find(DELEGATED).unwrap();
    assert_eq!(run.state, State::Unknown);
    assert_eq!(needs(run), []);
    assert_eq!(run.progress.total, None);
    let queued = runs.find("t-5").unwrap();
    assert_eq!(needs(queued), [], "the bead is not missing");
    assert_eq!(queued.scope.beads[0].status, None);
}

#[test]
fn a_second_read_gives_the_same_runs() {
    let mut space = Space::mixed();
    let first = space.runs();
    assert_eq!(first, space.runs());

    // The order of the sessions and a resume change no id.
    let id = first.find("bdm-t-2").unwrap().id.clone();
    space.views.reverse();
    space.session("bdm-t-2").session.resumed_at = Some(at("2026-12-20T15:00:00Z"));
    assert_eq!(space.runs().find("bdm-t-2").unwrap().id, id);
    // A new session with this name is a new run.
    space.session("bdm-t-2").session.created_at = at("2026-12-20T16:00:00Z");
    let runs = space.runs();
    assert_ne!(runs.find("bdm-t-2").unwrap().id, id);
    assert_eq!(runs.find(&id), Err(FindError::Unknown(id.clone())));
}

#[test]
fn the_list_the_status_and_the_summary_agree_and_are_limited() {
    let mut space = Space::empty();
    let session = |n: i64, bead: &str| -> AgentSession {
        serde_json::from_value(json!({
            "name": format!("bdm-s-{n}"), "bead_id": bead, "agent": "claude",
            "workdir": "/work/app", "agent_session_id": null,
            "created_at": at("2026-12-20T10:00:00Z") + TimeDelta::minutes(n),
            "ended_at": at("2026-12-20T20:00:00Z"),
        }))
        .unwrap()
    };
    for n in 0..30 {
        space.view(session(n, "t-1"), AgentStatus::Running);
        let code = Some(i32::from(n % 2 == 0));
        space.view(session(n + 100, "t-2"), AgentStatus::Exited { code });
    }
    let runs = space.runs();
    let list = runs.list(false);
    assert_eq!((list.runs.len(), list.more), (50, 10));
    assert_eq!((list.counts.running, list.counts.finished), (30, 30));
    assert_eq!(list.runs[30].agents[0].session, "bdm-s-129", "the newest");
    assert_eq!((runs.list(true).runs.len(), runs.list(true).more), (60, 0));

    let summary = runs.summary(at("2026-12-21T10:00:00Z"));
    assert_eq!(summary.counts, list.counts);
    assert_eq!((summary.runs.len(), summary.more), (20, 10));
    assert_eq!((summary.recent.ended, summary.recent.failed), (15, 15));
    let later = runs.summary(at("2026-12-22T10:00:00Z"));
    assert_eq!(later.recent, Recent::default());
    for line in &summary.runs {
        let run = runs.find(&line.id).unwrap();
        let same = (line.group, line.state, line.outcome, &line.reason);
        assert_eq!(same, (run.group, run.state, run.outcome, &run.reason));
    }

    let mut long = runs.runs[0].clone();
    long.reason = Some("x".repeat(5000));
    let ids: Vec<String> = (0..50).map(|n| format!("t-{n}")).collect();
    long.scope.beads = scope_beads(ids.iter().map(String::as_str), None);
    let line = long.line();
    assert_eq!(line.reason.unwrap().len(), 200);
    assert_eq!((line.beads.len(), line.more_beads), (5, 45));
}

/// The ids in the snapshot do not change: a consumer can store them.
#[test]
fn the_json_has_the_documented_form() {
    let runs = Space::mixed().runs();
    let direct = runs.find("bdm-t-2").unwrap();
    insta::assert_json_snapshot!("direct", runs.single(direct));
    insta::assert_json_snapshot!("voyage", runs.single(runs.find(VOYAGE).unwrap()));
    insta::assert_json_snapshot!("summary", runs.summary(at("2026-12-20T12:00:00Z")));
}

fn stopped(state: &str, outcome: Value) -> Value {
    with(
        progress(),
        [
            ("/state", json!(state)),
            ("/outstanding", Value::Null),
            ("/attempts/0/outcome", outcome),
            ("/attempts/0/finished_at", json!("2026-12-20T12:05:00Z")),
        ],
    )
}

/// A voyage that asks. `place` is where the operator answers.
fn asks(place: Value) -> Value {
    let mut progress = stopped("decision", json!({ "failed": ["defect", "2 tests fail"] }));
    progress["reason"] = json!("no attempt is left");
    progress["question"] = json!({
        "id": QUESTION, "cause": "exhausted", "navpoint": "implement", "attempt": 1,
        "operation": OPERATION, "text": "no attempt is left", "evidence": [],
        "revision": { "issue": null, "commit": null }, "asked_at": "2026-12-20T12:05:00Z",
        "place": place, "answer": null,
    });
    progress
}

const QUESTION: &str = "6f1c2a3e-0000-4000-8000-00000000000a";

fn kinds_of(item: &Attention) -> Vec<ActionKind> {
    item.actions.iter().map(|action| action.kind).collect()
}

/// The command of the action `kind`, without `bdm`.
fn command(run: &Run, kind: ActionKind) -> String {
    run.action(kind).unwrap().command[1..].join(" ")
}

/// The dialog of a worker is in its session and in its run, the question of
/// the voyage is in its record and in the inbox, and the queue entry has two
/// reasons. Each one is one item with its own actions.
#[test]
fn each_request_is_one_item_with_its_place_and_its_actions() {
    use ActionKind::*;
    let mut space = Space::mixed();
    space.drivers.clear();
    space.voyage(&start(), &asks(json!({ "inbox": "t-20" })), false);
    let asked = json!({ "v": 1, "run": VOYAGE, "session": "bdm-t-1", "key": QUESTION });
    space.beads.push(question(&asked, "2026-12-20T12:05:00Z"));
    // The session that asked is gone, and no bead is open for it.
    let mut lost = question(
        &json!({ "v": 1, "session": "bdm-gone" }),
        "2026-12-19T09:00:00Z",
    );
    lost.id = "t-21".into();
    space.beads.push(lost);
    space.session("bdm-t-3").status = AgentStatus::Waiting;
    let course = crate::course::examples::ci_before_pr();
    space.queue(&json!({"version": 3, "entries": [
        {
            "bead": "t-5", "added_by": "operator", "added_at": "2026-12-20T10:40:00Z",
            "approved_at": null,
            "workflow": {
                "run": "voyage-00000000000a", "course": course,
                "inputs": {"bead": "t-5", "target": "main"}, "publish": {"remote": "origin"},
            },
        },
        {
            "bead": "t-6", "added_by": "operator", "added_at": "2026-12-20T10:41:00Z",
            "approved_at": "2026-12-20T10:42:00Z",
            "start": {
                "attempts": 3, "running": false, "at": "2026-12-20T10:50:00Z", "error": "no tmux",
            },
        },
    ]}));
    let runs = space.runs();
    assert_eq!(runs.problems, []);
    let list = runs.attention();
    let found: Vec<_> = list
        .iter()
        .map(|item| {
            let place = item.run.as_deref().and_then(|run| runs.find(run).ok());
            let session = item.session.as_deref();
            (
                item.need,
                place.map(|run| run.source),
                session,
                kinds_of(item),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                Need::Dialog,
                Some(Source::Delegated),
                Some("bdm-t-3"),
                vec![Attach, Inspect],
            ),
            (
                Need::Decision,
                Some(Source::Voyage),
                Some("bdm-t-1"),
                vec![Answer, Retry, TakeOver, Inspect],
            ),
            (Need::Decision, None, Some("bdm-gone"), vec![Answer]),
            (
                Need::Approval,
                Some(Source::Queue),
                None,
                vec![Approve, Remove, Inspect],
            ),
            (
                Need::Inspect,
                Some(Source::Queue),
                None,
                vec![Remove, Inspect],
            ),
        ]
    );
    // Only the session of the dialog takes its answer.
    assert_eq!(list[0].actions[0].command, ["bdm", "attach", "bdm-t-3"]);
    assert_eq!(
        (list[0].attempt, list[0].bead.as_deref()),
        (Some(1), Some("t-3"))
    );
    assert_eq!(list[1].decision.as_deref(), Some("t-20"));
    assert_eq!(list[1].step.as_ref().unwrap().id, "implement");
    assert_eq!(list[1].unavailable[0].kind, Resume);
    assert!(list[1].unavailable[0].reason.contains("t-20"), "{list:?}");
    assert!(list[3].text.contains("publish"), "{}", list[3].text);
    let mut ids: Vec<&str> = list.iter().map(|item| item.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), list.len());
    assert_eq!(
        runs.attention(),
        list,
        "the same records give the same list"
    );
    // The question without a run is no run, so the counts do not change.
    assert_eq!(runs.counts().needs_attention, 4);
}

#[test]
fn the_record_of_a_question_decides_between_the_answer_and_the_resume() {
    let mut space = Space::empty();
    space.voyage(&start(), &asks(json!({ "inbox": "t-20" })), false);
    let run = |space: &Space| space.runs().find(VOYAGE).unwrap().clone();
    // bdm cannot read the record: the commands check both.
    let unknown = run(&space);
    assert!(unknown.action(ActionKind::Answer).is_ok());
    assert!(unknown.action(ActionKind::Resume).is_ok());
    let data = json!({ "v": 1, "run": VOYAGE, "key": QUESTION });
    space.beads.push(question(&data, "2026-12-20T12:05:00Z"));
    for status in [BeadStatus::Open, BeadStatus::Deferred] {
        space.beads.last_mut().unwrap().status = status;
        let waits = run(&space);
        assert_eq!(command(&waits, ActionKind::Answer), "decisions show t-20");
        assert!(waits.action(ActionKind::Resume).is_err());
    }
    space.beads.last_mut().unwrap().status = BeadStatus::Closed;
    let answered = run(&space);
    assert!(
        answered.action(ActionKind::Answer).is_err(),
        "no second answer"
    );
    let resume = format!("course resume {VOYAGE} --attempt {OPERATION}");
    assert_eq!(command(&answered, ActionKind::Resume), resume);

    // The voyage asked, and the process stopped before it stored the record.
    space.voyage(&start(), &asks(json!("pending")), false);
    space.beads.last_mut().unwrap().status = BeadStatus::Open;
    let runs = space.runs();
    let list = runs.attention();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].actions[0].question.as_deref(), Some(QUESTION));
}

#[test]
fn an_action_names_its_run_and_its_attempt() {
    let mut space = Space::mixed();
    space.drivers.clear();
    let failed = json!({ "failed": ["trouble", "timeout"] });
    space.voyage(&start(), &stopped("failed", failed.clone()), false);
    let runs = space.runs();
    let run = runs.find(VOYAGE).unwrap();
    let retry = run.action(ActionKind::Retry).unwrap().clone();
    assert_eq!(
        retry.command[1..].join(" "),
        format!("course retry {VOYAGE} implement --attempt {OPERATION}")
    );
    assert_eq!(retry.confirm, Confirm::Question);
    assert!(run.offers(&retry));
    // The same step failed again in a new attempt.
    let mut next = stopped("failed", failed);
    let mut attempt = next["attempts"][0].clone();
    attempt["operation"] = json!(QUESTION);
    attempt["number"] = json!(2);
    next["attempts"].as_array_mut().unwrap().push(attempt);
    next["attempt"] = json!(2);
    space.voyage(&start(), &next, false);
    let runs = space.runs();
    assert!(!runs.find(VOYAGE).unwrap().offers(&retry));

    // The stop of an agent is for its present start.
    let direct = |space: &Space| space.runs().find("bdm-t-2").unwrap().clone();
    let stop = direct(&space).action(ActionKind::Stop).unwrap().clone();
    assert_eq!(stop.command[1..3], ["stop", "bdm-t-2"]);
    assert_eq!(
        stop.attempt,
        Some(session_mark(&space.session("bdm-t-2").session))
    );
    space.session("bdm-t-2").session.resumed_at = Some(at("2026-12-20T15:00:00Z"));
    assert!(!direct(&space).offers(&stop));

    let run = space.runs().find(DELEGATED).unwrap().clone();
    for (kind, name) in [
        (ActionKind::Pause, "pause"),
        (ActionKind::TakeOver, "handoff"),
    ] {
        assert_eq!(command(&run, kind), format!("delegate {name} {DELEGATED}"));
    }
}

/// A pause keeps the agents. A stop is for one agent, and its run continues.
#[test]
fn a_stop_and_a_resume_of_an_agent_are_not_those_of_its_run() {
    let mut space = Space::mixed();
    for id in [VOYAGE, DELEGATED] {
        let run = space.runs().find(id).unwrap().clone();
        let pause = run.action(ActionKind::Pause).unwrap();
        assert!(pause.command.contains(&id.to_owned()));
        assert!(pause.session.is_none() && pause.effect.contains("continue"));
        let stop = run.action(ActionKind::Stop).unwrap();
        assert!(stop.session.is_some() && !stop.command.contains(&id.to_owned()));
        assert!(stop.effect.contains("does not end"), "{}", stop.effect);
    }
    // An independent agent has no run to pause.
    let run = space.runs().find("bdm-t-2").unwrap().clone();
    for kind in [ActionKind::Pause, ActionKind::TakeOver, ActionKind::Retry] {
        assert!(!run.action(kind).unwrap_err().reason.is_empty());
    }
    let view = space.session("bdm-t-2");
    view.status = AgentStatus::Exited { code: Some(0) };
    view.session.agent_session_id = Some("0b0e1e5a".into());
    let run = space.runs().find("bdm-t-2").unwrap().clone();
    let agent = run.action(ActionKind::Resume).unwrap();
    assert_eq!(agent.command[1..3], ["resume", "bdm-t-2"]);
    assert_eq!(agent.session.as_deref(), Some("bdm-t-2"));
    space.delegate(&with(delegated(), [("/state", json!("paused"))]));
    let run = space.runs().find(DELEGATED).unwrap().clone();
    let own = run.action(ActionKind::Resume).unwrap();
    assert_eq!(own.command[1..], ["delegate", "resume", DELEGATED]);
    assert!(own.session.is_none());
    assert!(run.action(ActionKind::Pause).is_err());
}

/// bdd-qqlz: no command recovers a deliver run.
#[test]
fn a_run_without_a_recovery_tells_why_and_what_is_safe() {
    let space = Space::empty();
    space.delegate(&deliver());
    let runs = space.runs();
    let run = runs.find(DELIVER).unwrap();
    assert_eq!(run.state, State::Interrupted);
    let refusal = run.action(ActionKind::Recover).unwrap_err();
    assert!(refusal.reason.contains("does not know"), "{refusal:?}");
    let next = refusal.next.as_deref().unwrap();
    assert!(next.contains(&format!("bdm run take-over {DELIVER}")));
    let list = runs.attention();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].unavailable[0], refusal);
    let safe = [ActionKind::TakeOver, ActionKind::Inspect];
    assert_eq!(kinds_of(&list[0]), safe);
    // The other modes have it.
    let space = Space::empty();
    space.delegate(&delegated());
    let runs = space.runs();
    let recover = runs.find(DELEGATED).unwrap().action(ActionKind::Recover);
    assert!(recover.is_ok());
}

/// Continue manually is final, and the run still shows what it has.
#[test]
fn a_step_that_stopped_before_its_end_has_a_recovery() {
    let recovery = |phase: &str| {
        let mut space = Space::mixed();
        let path = "/beads/t-3/history/0/phase";
        space.delegate(&with(delegated(), [(path, json!(phase))]));
        space.views.retain(|view| view.session.name != "bdm-t-3");
        let runs = space.runs();
        kinds(runs.find(DELEGATED).unwrap()).contains(&ActionKind::Recover)
    };
    assert!(!recovery("launched"));
    assert!(recovery("claiming"));
}

#[test]
fn after_continue_manually_a_run_offers_no_automation() {
    let pull = "https://example.com/pull/7";
    let taken = with(
        stopped("handed-off", Value::Null),
        [(
            "/facts",
            json!({ "bead": "t-1", "target": "main", "pull-request": pull }),
        )],
    );
    let mut space = Space::mixed();
    space.drivers.clear();
    space.voyage(&start(), &taken, false);
    let run = space.runs().find(VOYAGE).unwrap().clone();
    assert_eq!(run.outcome, Some(Outcome::HandedOff));
    assert_eq!(run.pull_request.as_deref(), Some(pull));
    assert_eq!(names(&run), [(Role::Worker, "bdm-t-1", true)]);
    let left = [ActionKind::Attach, ActionKind::Stop, ActionKind::Inspect];
    assert_eq!(kinds(&run), left, "only the agent is left");
    for kind in [ActionKind::Resume, ActionKind::Retry, ActionKind::Pause] {
        let refusal = run.action(kind).unwrap_err();
        assert!(refusal.reason.contains("you have the remaining work"));
    }
}
