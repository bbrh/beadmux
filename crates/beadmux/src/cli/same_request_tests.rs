//! The command line and the windows of the TUI ask for the same work with the
//! same values. Each test takes the request of a real command line, the older
//! form of it, and the request with the values that a window gives.

use beadmux_beads::BeadId;
use beadmux_core::ModelChoice;
use beadmux_core::course::control::Decided;
use beadmux_core::course::question::Choice;
use beadmux_core::course::{Course, Fact, NavpointDef, StartInputs, examples};
use beadmux_core::delegate::{RunMode, StepCaller};
use beadmux_core::runs::{Action, ActionKind, Confirm};
use beadmux_core::runtime::StartOptions;
use beadmux_core::start::{
    AgentRequest, CoordinatedRequest, Issue, Mode, Preview, Request, Steps, WorkflowRequest,
};
use clap::Parser as _;
use uuid::Uuid;

use super::agent::{self, PaneSize, StartTarget};
use super::course::{Control, CourseCommand};
use super::delegate::{self, DelegateCommand};
use super::queue::QueueCommand;
use super::runs::answer_command;
use super::{Cli, Command, StartOrder, parse, start_order};
use crate::delegate::Delegation;
use crate::promotion::read_for_session;
use crate::queue_ops::QueueOps;
use crate::start::tests::World;

fn command(args: &[&str]) -> Command {
    let words = std::iter::once(&"bdm").chain(args);
    let cli = Cli::try_parse_from(words).unwrap_or_else(|error| panic!("{args:?}: {error}"));
    cli.command.expect("a command")
}

/// The workflow that a command line starts, previews or puts in the queue.
fn workflow(args: &[&str]) -> WorkflowRequest {
    match command(args) {
        start @ Command::Start { .. } => match start_order(start).unwrap() {
            StartOrder::Workflow { request, .. } => *request,
            StartOrder::Agent(_) => panic!("{args:?} starts an agent"),
        },
        Command::Course {
            command:
                CourseCommand::Start {
                    plan,
                    publish,
                    simulate,
                    ..
                },
            ..
        } => plan.request(publish.grant(), simulate).unwrap(),
        Command::Queue {
            command: QueueCommand::Add { bead, work, .. },
        } => work.request(&bead).unwrap().unwrap().0,
        other => panic!("{other:?}"),
    }
}

/// The request of the Start window: it checked the definition `course` already.
fn of_window(world: &World, course: Course, inputs: StartInputs, mode: Mode) -> WorkflowRequest {
    let options = world.runtime.options();
    let env = beadmux_core::course::Environment {
        config: &world.config,
        agents: world.runtime.agents(),
        project_root: &options.project_root,
    };
    let start = course.for_bead().start(inputs, &env).unwrap();
    WorkflowRequest::of(&start, mode).unwrap()
}

async fn preview(world: &World, request: Request) -> Preview {
    let mut preview = world.starter().preview(request).await.unwrap();
    if let Preview::Agent(plan) = &mut preview {
        // A window gives the title, so the preview does not read the bead.
        plan.detail = None;
    }
    preview
}

#[tokio::test]
async fn a_direct_agent_has_the_same_plan() {
    let world = World::new().await;
    let args = [
        "start", "x-1", "--agent", "claude", "--model", "opus", "--branch", "bug/x-1",
    ];
    let StartOrder::Agent(args) = start_order(command(&args)).unwrap() else {
        panic!("no agent");
    };
    let StartTarget::Bead(bead) = &args.target else {
        panic!("{:?}", args.target);
    };
    let size = PaneSize { cols: 90, rows: 30 };
    let cli = agent::request(&args, size, BeadId::new(bead), None, None);

    let id = BeadId::from("x-1");
    let values = read_for_session(&world.config.promote, &world.beads, &id);
    let window = Request::Agent(Box::new(AgentRequest {
        bead: id.clone(),
        title: Some("One".to_owned()),
        options: StartOptions {
            size: (90, 30),
            agent: Some("claude".to_owned()),
            model: Some(ModelChoice::Model("opus".to_owned())),
            branch: Some("bug/x-1".to_owned()),
            ..StartOptions::default()
        },
        values: Some(values.await.unwrap()),
    }));
    assert_eq!(preview(&world, cli).await, preview(&world, window).await);
}

#[tokio::test]
async fn a_single_check_and_a_workflow_have_the_same_plan_in_each_form() {
    let world = World::new().await;
    let commit = format!("commit={}", "a".repeat(40));
    let bead = (Fact::Bead, "x-1".to_owned());
    let check: StartInputs = [bead.clone(), (Fact::Commit, "a".repeat(40))].into();
    let local = examples::requirements();
    let (step, inputs) = ("verify-completeness", ["--input", commit.as_str()]);
    for (forms, course, facts) in [
        (
            [
                [&["start", "x-1", "--step", step][..], &inputs].concat(),
                [&["queue", "add", "x-1", "--step", step][..], &inputs].concat(),
                [
                    &["course", "start", "--bead", "x-1", "--navpoint", step][..],
                    &inputs,
                ]
                .concat(),
            ],
            Course::standalone(NavpointDef::plain(step)),
            check,
        ),
        (
            [
                vec!["start", "x-1", "--workflow", &local.name],
                vec!["queue", "add", "x-1", "--workflow", &local.name],
                vec!["course", "start", "--bead", "x-1", "--course", &local.name],
            ],
            local.clone(),
            [bead].into(),
        ),
    ] {
        let window = of_window(&world, course, facts, Mode::Real(None));
        let window = preview(&world, Request::Workflow(window)).await;
        for args in &forms {
            let cli = preview(&world, Request::Workflow(workflow(args))).await;
            assert_eq!(cli, window, "{args:?}");
        }
    }
    let simulated = workflow(&["start", "x-1", "--workflow", &local.name, "--simulate"]);
    assert_eq!(simulated.mode, Mode::Simulation);
}

#[tokio::test]
async fn a_queued_bead_gets_the_same_entry() {
    let world = World::new().await;
    let options = world.runtime.options();
    let ops = QueueOps::new(
        Delegation {
            config: &world.config,
            paths: world.runtime.paths(),
            workspace: &options.workspace,
            project_root: &options.project_root,
            beads: &world.beads,
            runtime: Some(&world.runtime),
            caller: None,
        },
        &world.runtime,
    );
    let Command::Queue {
        command: QueueCommand::Add { bead, agent, work },
    } = command(&["queue", "add", "x-1", "--agent", "codex"])
    else {
        panic!("no add");
    };
    assert!(work.request(&bead).unwrap().is_none());
    let cli = ops.check_add(&bead, agent).await.unwrap();
    assert_eq!(cli.caller, StepCaller::Operator);
    ops.add(cli, None).await.unwrap();
    // The Queue panel gives the bead and the agent of its form.
    let window = ops
        .check_add("x-2", Some("codex".to_owned()))
        .await
        .unwrap();
    ops.add(window, None).await.unwrap();
    let store =
        beadmux_core::queue::QueueStore::for_workspace(world.runtime.paths(), &options.workspace);
    let [mut cli, window] = store.load().unwrap().entries.try_into().unwrap();
    (cli.bead, cli.added_at, cli.approved_at) =
        (window.bead.clone(), window.added_at, window.approved_at);
    assert_eq!(cli, window);
}

#[tokio::test]
async fn a_coordinated_selection_has_the_same_request() {
    let args = [
        "delegate",
        "implement",
        "--bead",
        "x-1",
        "--bead",
        "x-2",
        "--max-workers",
        "2",
    ];
    let Command::Delegate {
        command: DelegateCommand::Implement {
            run, max_workers, ..
        },
    } = command(&args)
    else {
        panic!("no implement run");
    };
    let mut cli = delegate::request(RunMode::Implement, &run).await.unwrap();
    cli.max_workers = max_workers;
    // The Delegate window with two selected beads.
    let window = CoordinatedRequest {
        beads: vec!["x-1".to_owned(), "x-2".to_owned()],
        max_workers: Some(2),
        ..CoordinatedRequest::new(RunMode::Implement)
    };
    assert_eq!(cli, window);
}

fn answer_to(question: Option<&str>, decision: Option<&str>) -> Action {
    Action {
        kind: ActionKind::Answer,
        command: Vec::new(),
        confirm: Confirm::Choice,
        effect: "",
        attempt: None,
        step: None,
        session: None,
        question: question.map(str::to_owned),
        decision: decision.map(str::to_owned),
    }
}

#[test]
fn an_operator_response_has_the_same_command() {
    let question = Uuid::new_v4();
    let run = "voyage-0123456789ab";
    let id = question.to_string();
    let some = |text: &str| Some(text.to_owned());
    let argv = answer_command(
        run,
        &answer_to(Some(&id), None),
        some("retry"),
        some("--yes"),
    );
    let Command::Course { command, .. } = parse(&argv.unwrap()).unwrap() else {
        panic!("no course command");
    };
    let window = Control::Answer(Decided {
        question,
        choice: Choice::parse("retry").unwrap(),
        text: some("--yes"),
    });
    assert_eq!(command.control().unwrap(), (run.to_owned(), window));
    let missing = answer_command(run, &answer_to(Some(&id), None), None, some("text"));
    assert!(missing.is_err());

    // No value from `bd` can be an option of the command.
    let argv = answer_command(
        run,
        &answer_to(None, Some("--json")),
        some("a"),
        some("why"),
    );
    let argv = argv.unwrap();
    let expected = [
        "bdm",
        "decisions",
        "answer",
        "--option=a",
        "--reason=why",
        "--",
        "--json",
    ];
    assert_eq!(argv, expected);
    parse(&argv).unwrap();
}

/// A real start never takes the place of a simulation or of a workflow.
#[test]
fn a_workflow_option_without_a_workflow_starts_nothing() {
    for args in [
        &["start", "x", "--simulate"][..],
        &["start", "--next", "--simulate"],
        &["start", "x", "--model", "m", "--simulate"],
        &["start", "x", "--no-prompt", "--target", "main"],
        &["start", "x", "--agent", "claude", "--input", "commit=1"],
        &["start", "x", "--publish-remote", "origin", "--yes"],
        &[
            "start",
            "x",
            "--agent",
            "claude",
            "--publish-remote",
            "origin",
        ],
        &["start", "x", "--workflow", "a", "--model", "m"],
        &["start", "x", "--workflow", "a", "--agent", "m"],
        &["start", "x", "--workflow", "a", "--step", "b"],
        &["start", "x", "--workflow", "a", "--linear", "ENG-1"],
        &["start", "--next", "--workflow", "a"],
        &["start", "--next", "--linear", "ENG-1"],
        &["start", "--project", "--preview"],
        &[
            "start",
            "x",
            "--workflow",
            "a",
            "--simulate",
            "--publish-remote",
            "origin",
        ],
        &["queue", "add", "x", "--publish-remote", "origin"],
        &["queue", "add", "x", "--agent", "codex", "--target", "main"],
    ] {
        let words = std::iter::once(&"bdm").chain(args);
        let Ok(cli) = Cli::try_parse_from(words) else {
            continue;
        };
        let refused = match cli.command.unwrap() {
            Command::Queue {
                command: QueueCommand::Add { bead, work, .. },
            } => work.request(&bead).is_err(),
            start => start_order(start).is_err(),
        };
        assert!(refused, "{args:?}");
    }
    let linear = workflow(&["start", "--linear", "eng-1", "--step", "import-linear"]);
    assert_eq!(linear.issue, Issue::Linear("eng-1".to_owned()));
    let again = workflow(&["start", "x", "--reuse", "voyage-0123456789ab"]);
    assert_eq!(again.steps, Steps::OfRun("voyage-0123456789ab".to_owned()));
}
