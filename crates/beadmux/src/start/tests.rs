use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use beadmux_beads::BeadStatus;
use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
use beadmux_core::course::question::Revision;
use beadmux_core::course::runner::{Actions, Found, Observed, Outcome, Report};
use beadmux_core::course::{Action, ActionKind, FailureKind, StartInputs, examples};
use beadmux_core::finish::{At, Needs};
use beadmux_core::promote::{SessionPromotion, Via};
use beadmux_core::runs::{self, Group, Run};
use beadmux_core::slots::StartSlot;
use beadmux_core::start::{Issue, Steps};

use super::*;
use crate::course_worker::tests::{config, runtime};

mod coordinated;

pub(crate) struct World {
    dir: tempfile::TempDir,
    pub(crate) config: Config,
    pub(crate) runtime: Runtime,
    pub(crate) beads: FakeBeadsClient,
}

impl World {
    pub(crate) async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let config = config(&base);
        Self {
            runtime: runtime(&base, &config).await,
            dir,
            config,
            beads: FakeBeadsClient::with_beads(vec![bead("x-1", "One"), bead("x-2", "Two")]),
        }
    }

    pub(crate) fn starter(&self) -> Starter<'_> {
        Starter::new(
            &self.runtime,
            &self.config,
            &self.beads,
            StepCaller::Operator,
        )
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap().join(name)
    }

    /// The names of the sessions that tmux started.
    fn sessions(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.path("starts")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    async fn start(&self, request: Request) -> anyhow::Result<Started> {
        let starter = self.starter();
        let preview = starter.preview(request).await?;
        starter.start(preview, None).await
    }

    async fn runs(&self) -> Vec<Run> {
        self.runtime.refresh().await.unwrap();
        let sessions = self.runtime.sessions().borrow().to_vec();
        let beads = self.beads.list_all().await.unwrap();
        let (paths, workspace) = (self.runtime.paths(), &self.runtime.options().workspace);
        let found = runs::Work::read(paths, workspace, Ok(sessions), Ok(beads)).runs();
        assert!(found.problems.is_empty(), "{:?}", found.problems);
        found.runs
    }

    fn store(&self) -> CourseStore {
        CourseStore::for_workspace(self.runtime.paths(), &self.runtime.options().workspace)
    }

    async fn status(&self, id: &str) -> BeadStatus {
        self.beads.show(&BeadId::from(id)).await.unwrap().status
    }
}

fn agent(bead: &str, options: StartOptions) -> Request {
    Request::Agent(Box::new(AgentRequest {
        bead: BeadId::from(bead),
        title: None,
        options,
        values: None,
    }))
}

fn workflow(steps: Steps, mode: Mode) -> Request {
    Request::Workflow(WorkflowRequest {
        issue: Issue::Bead("x-1".to_owned()),
        steps,
        inputs: StartInputs::new(),
        mode,
    })
}

fn view(started: &Started) -> &SessionView {
    match started {
        Started::Agent { view, .. } => view,
        other => panic!("{} is no agent", other.run()),
    }
}

#[tokio::test]
async fn a_default_start_gives_one_agent_and_one_run() {
    let world = World::new().await;
    let started = world.start(agent("x-1", StartOptions::default()));
    let started = started.await.unwrap();
    let session = &view(&started).session;
    assert_eq!(world.sessions(), ["bdm-x-1"]);
    assert_eq!(session.bead_id, "x-1");
    assert_eq!(session.agent, "claude");
    assert_eq!(session.worktree.as_ref().unwrap().branch, "bead/x-1");
    assert_eq!(world.status("x-1").await, BeadStatus::InProgress);
    // No workflow is necessary, and the start makes none.
    assert!(!world.store().library_file().exists());

    let found = world.runs().await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, started.run());

    // The agent closes its bead and exits at once.
    let id = BeadId::from("x-1");
    world.beads.close(&id, "done").await.unwrap();
    std::fs::write(world.path("bdm-x-1.dead"), "").unwrap();
    let found = world.runs().await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, started.run());
    assert_eq!(found[0].group, Group::Finished);
}

#[tokio::test]
async fn picked_beads_and_a_second_agent_are_separate_runs() {
    let world = World::new().await;
    let starter = world.starter();
    let start = async |bead| {
        let preview = starter.preview(agent(bead, StartOptions::default()));
        starter.start(preview.await.unwrap(), None).await.unwrap()
    };
    let (one, two) = tokio::join!(start("x-1"), start("x-2"));
    let refused = world.start(agent("x-1", StartOptions::default())).await;
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("has a running agent session"), "{refused}");
    let more = StartOptions {
        allow_more: true,
        ..StartOptions::default()
    };
    let second = world.start(agent("x-1", more)).await.unwrap();
    assert_ne!(view(&one).session.name, view(&second).session.name);
    let mut expected = [one.run(), two.run(), second.run()];
    let mut found: Vec<String> = world.runs().await.into_iter().map(|run| run.id).collect();
    expected.sort();
    found.sort();
    assert_eq!(found, expected);
}

#[tokio::test]
async fn a_preview_starts_nothing_and_a_late_owner_stops_the_start() {
    let world = World::new().await;
    let starter = world.starter();
    let preview = starter.preview(agent("x-1", StartOptions::default()));
    let preview = preview.await.unwrap();
    let plan = workflow(
        Steps::Named(examples::requirements().name),
        Mode::Real(None),
    );
    let plan = starter.preview(plan).await.unwrap();
    assert_eq!(world.sessions(), [""; 0]);
    assert_eq!(world.beads.calls(FakeOp::Claim), 0);
    assert_eq!(world.runs().await, []);
    assert!(!world.store().library_file().exists());

    // The workflow starts first and takes the bead.
    let run = starter.start(plan, None).await.unwrap().run();
    let refused = starter.start(preview, None).await.unwrap_err().to_string();
    assert!(refused.contains(&run), "{refused}");
    assert_eq!(world.beads.calls(FakeOp::Claim), 0);
    assert_eq!(world.runs().await.len(), 1);
}

#[tokio::test]
async fn a_refused_agent_claims_nothing() {
    let mut world = World::new().await;
    let claude = world.config.agents.get_mut("claude").unwrap();
    let command = claude.command.replace("/no/such/agent".to_owned());
    for (agent_id, text) in [(None, "is not installed"), (Some("nope"), "unknown agent")] {
        let options = StartOptions {
            agent: agent_id.map(str::to_owned),
            ..StartOptions::default()
        };
        let refused = world.starter().preview(agent("x-1", options)).await;
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains(text), "{refused}");
    }
    world.config.agents.get_mut("claude").unwrap().command = command;
    let missing = agent("x-9", StartOptions::default());
    let missing = world.starter().preview(missing).await;
    let missing = missing.unwrap_err().to_string();
    assert_eq!(missing, "cannot read bead x-9");
    assert_eq!(world.beads.calls(FakeOp::Claim), 0);
    assert_eq!(world.sessions(), [""; 0]);
}

#[tokio::test]
async fn a_start_keeps_the_values_that_the_operator_saw() {
    let world = World::new().await;
    let promotion = SessionPromotion {
        base: "main".to_owned(),
        to: "main".to_owned(),
        route: vec![beadmux_core::promote::RouteStep {
            branch: "main".to_owned(),
            via: Via::Pr,
        }],
    };
    for (id, is_confirmed) in [("x-1", true), ("x-2", false)] {
        let starter = world.starter();
        let request = Request::Agent(Box::new(AgentRequest {
            bead: BeadId::from(id),
            title: Some("One".to_owned()),
            options: StartOptions::default(),
            values: Some(StartValues {
                promotion: Some(promotion.clone()),
                paths: None,
            }),
        }));
        let preview = starter.preview(request).await.unwrap();
        let consent = is_confirmed.then(|| preview.accept());
        let started = starter.start(preview, consent.as_ref()).await.unwrap();
        let found = view(&started).session.promotion.clone().unwrap();
        assert_eq!(found.is_none(), !is_confirmed);
    }
}

#[tokio::test]
async fn a_simulation_touches_no_bead_and_starts_no_agent() {
    let world = World::new().await;
    let steps = Steps::Named(examples::requirements().name);
    let started = world.start(workflow(steps, Mode::Simulation)).await;
    let run = started.unwrap().run();
    assert!(world.store().status(&run).unwrap().progress.simulation);
    // Only the driver has a tmux session.
    assert_eq!(world.sessions(), std::slice::from_ref(&run));
    for op in [FakeOp::Show, FakeOp::Claim] {
        assert_eq!(world.beads.calls(op), 0);
    }
    let found = world.runs().await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, run);
}

#[tokio::test]
async fn an_agent_starts_no_workflow() {
    let world = World::new().await;
    let caller = StepCaller::Unknown("bdm-x-2".to_owned());
    let starter = Starter::new(&world.runtime, &world.config, &world.beads, caller);
    let steps = Steps::Named(examples::requirements().name);
    for mode in [Mode::Simulation, Mode::Real(None)] {
        let preview = starter.preview(workflow(steps.clone(), mode)).await;
        let refused = starter.start(preview.unwrap(), None).await.unwrap_err();
        assert!(refused.to_string().contains("only the operator"));
    }
    assert_eq!(world.runs().await, []);
}

#[tokio::test]
async fn the_preview_has_the_stopping_point_and_only_the_operator_permits_it() {
    let world = World::new().await;
    let stage = SessionPromotion {
        base: "main".to_owned(),
        to: "main".to_owned(),
        route: vec![beadmux_core::promote::RouteStep {
            branch: "main".to_owned(),
            via: Via::Pr,
        }],
    };
    let request = || {
        Request::Agent(Box::new(AgentRequest {
            bead: BeadId::from("x-1"),
            title: Some("One".to_owned()),
            options: StartOptions::default(),
            values: Some(StartValues {
                promotion: Some(stage.clone()),
                paths: None,
            }),
        }))
    };
    let starter = world.starter();
    let local = starter.preview(agent("x-1", StartOptions::default()));
    assert_eq!(local.await.unwrap().finish().at, At::Local);

    let caller = StepCaller::Unknown("bdm-x-2".to_owned());
    let by_agent = Starter::new(&world.runtime, &world.config, &world.beads, caller);
    let preview = by_agent.preview(request()).await.unwrap();
    let finish = preview.finish();
    assert_eq!(finish.at, At::PullRequest("main".to_owned()));
    assert_eq!(finish.source.as_deref(), Some("bead/x-1"));
    assert_eq!(finish.permission, Needs::Consent);
    // The project has no remote, and the operator has `main` checked out.
    let stops: Vec<&str> = finish.stops.iter().map(|stop| stop.text.as_str()).collect();
    assert!(
        stops.iter().any(|stop| stop.contains("remote")),
        "{stops:?}"
    );
    assert!(
        stops.iter().any(|stop| stop.contains("checked out")),
        "{stops:?}"
    );

    let consent = preview.accept();
    let refused = by_agent.start(preview, Some(&consent)).await.unwrap_err();
    assert!(
        refused.to_string().contains("only the operator"),
        "{refused}"
    );
    assert_eq!(world.beads.calls(FakeOp::Claim), 0);

    // A second agent on the bead works on another branch.
    world.start(request()).await.unwrap();
    let more = StartOptions {
        allow_more: true,
        ..StartOptions::default()
    };
    let second = world.starter().preview(agent("x-1", more)).await.unwrap();
    let started = world.starter().start(second.clone(), None).await.unwrap();
    let tree = view(&started).session.worktree.clone().unwrap();
    assert_eq!(second.finish().source, Some(tree.branch));
}

/// Each step passes, except the one that fails. The review waits for `reviewed`.
struct Fake<'a> {
    beads: &'a FakeBeadsClient,
    fails: bool,
    launches: Vec<&'static str>,
    reviewed: Arc<AtomicBool>,
}

fn report(outcome: Outcome) -> Report {
    Report {
        outcome,
        evidence: Vec::new(),
        session: None,
    }
}

impl Actions for Fake<'_> {
    async fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        _slot: Option<StartSlot>,
    ) -> Report {
        self.launches.push(action.id);
        if self.fails {
            return report(Outcome::Failed(FailureKind::Trouble, "no result".into()));
        }
        if action.kind == ActionKind::Implement {
            let id = BeadId::from("x-1");
            self.beads.close(&id, "done").await.unwrap();
        }
        self.poll(voyage, action).await
    }

    async fn poll(&mut self, _voyage: &Voyage, action: &Action) -> Report {
        let is_review = action.kind == ActionKind::VerifyCompleteness;
        if is_review && !self.reviewed.load(Ordering::SeqCst) {
            return report(Outcome::Waiting("the review".into()));
        }
        let value = |fact: &Fact| match fact {
            Fact::Commit => "a".repeat(40),
            _ => "report-1".to_owned(),
        };
        let gives = action.gives.iter().map(|fact| (*fact, value(fact)));
        report(Outcome::Passed(gives.collect()))
    }

    async fn observe(&mut self, _voyage: &Voyage, _action: &Action) -> Observed {
        Observed {
            session: Found::No,
            effect: Found::No,
            result: None,
        }
    }

    async fn revision(&mut self, _voyage: &Voyage) -> Result<Revision, String> {
        Ok(Revision::default())
    }
}

#[tokio::test]
async fn one_failed_step_alone_runs_one_time() {
    let world = World::new().await;
    let step = Steps::Alone("read-bead".to_owned());
    let started = world.start(workflow(step, Mode::Real(None))).await;
    let run = started.unwrap().run();
    let mut actions = Fake {
        beads: &world.beads,
        fails: true,
        launches: Vec::new(),
        reviewed: Arc::default(),
    };
    let runner = Runner::new(&world.runtime);
    let done = runner.drive(&StepCaller::Operator, &run, &mut actions);
    assert_eq!(done.await.unwrap().progress.state, State::Failed);
    assert_eq!(actions.launches, ["read-bead"]);
}

#[tokio::test]
async fn a_review_after_the_bead_closed_keeps_the_run_active() {
    let world = World::new().await;
    let mut steps = examples::local();
    steps
        .navpoints
        .retain(|step| matches!(step.id.as_str(), "implement" | "verify-completeness"));
    let started = world.start(workflow(Steps::Given(Box::new(steps)), Mode::Real(None)));
    let run = started.await.unwrap().run();
    let reviewed = Arc::new(AtomicBool::new(false));
    let mut actions = Fake {
        beads: &world.beads,
        fails: false,
        launches: Vec::new(),
        reviewed: Arc::clone(&reviewed),
    };
    let runner = Runner::new(&world.runtime);
    let drive = runner.drive(&StepCaller::Operator, &run, &mut actions);
    let look = async {
        while world.store().status(&run).unwrap().progress.state != State::Waiting {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(world.status("x-1").await, BeadStatus::Closed);
        let found = world.runs().await;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, run);
        assert_eq!(found[0].group, Group::Running);
        reviewed.store(true, Ordering::SeqCst);
    };
    let (done, ()) = tokio::join!(drive, look);
    assert_eq!(done.unwrap().progress.state, State::Completed);
    assert_eq!(actions.launches, ["implement", "verify-completeness"]);
    assert_eq!(world.runs().await[0].group, Group::Finished);
}

#[tokio::test]
async fn a_workflow_preview_needs_no_runtime_and_tells_why_it_cannot_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.agent.sandbox = false;
    let agents = beadmux_core::AgentRegistry::builtin().unwrap();
    let env = Environment {
        agents: &agents,
        config: &config,
        project_root: Path::new("/app"),
    };
    let paths = beadmux_core::Paths::new(dir.path().join("config"), dir.path().join("data"));
    let store = CourseStore::for_workspace(&paths, &dir.path().join(".beads"));
    let beads = FakeBeadsClient::new();
    let starter = Starter::without_runtime(env, store, &beads);
    let steps = Steps::Alone("implement".to_owned());
    let preview = starter.preview(workflow(steps, Mode::Real(None))).await;
    let preview = preview.unwrap();
    let refused = preview.check().unwrap_err().to_string();
    assert!(refused.contains("sandbox"), "{refused}");
    assert!(starter.start(preview, None).await.is_err());
    let direct = starter.preview(agent("x-1", StartOptions::default()));
    let direct = direct.await.unwrap_err().to_string();
    assert_eq!(direct, "tmux is not available.");
    assert!(!dir.path().join("data").exists());
}
