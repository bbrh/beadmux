use std::path::Path;

use chrono::Utc;

use super::*;
use crate::config::CheckConfig;
use crate::course::publish::Files;
use crate::course::{Exhausted, FailureRules, Response};
use crate::delegate::StepCaller;
use crate::delegate::deliver::PublishAuthority;
use crate::finish::{AgentWork, At, Needs};
use crate::promote::{PromoteConfig, RouteStep, Via};
use crate::promoter::Outlook;
use crate::{AgentRegistry, Config, Paths};

struct Project {
    dir: tempfile::TempDir,
    store: CourseStore,
    config: Config,
    agents: AgentRegistry,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let mut config = Config::default();
        config.delegate.checks = vec![CheckConfig {
            name: "test".to_owned(),
            command: vec!["true".to_owned()],
            required: true,
            timeout_secs: 60,
            project: None,
        }];
        Self {
            store: CourseStore::for_workspace(&paths, &dir.path().join("app/.beads")),
            dir,
            config,
            agents: AgentRegistry::builtin().unwrap(),
        }
    }

    fn check(&self, request: &WorkflowRequest) -> Result<CheckedStart, StartError> {
        let env = Environment {
            agents: &self.agents,
            config: &self.config,
            project_root: Path::new("/app"),
        };
        request.check(&self.store, &env)
    }

    fn write_library(&self, text: &str) {
        let file = self.store.library_file();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn preview(&self, request: &WorkflowRequest) -> Preview {
        Preview::Workflow(Box::new(WorkflowPreview {
            start: self.check(request).unwrap(),
            is_simulation: request.mode == Mode::Simulation,
            publishing: None,
            refusal: None,
        }))
    }
}

fn on_bead(bead: &str, steps: Steps) -> WorkflowRequest {
    WorkflowRequest {
        issue: Issue::Bead(bead.to_owned()),
        steps,
        inputs: StartInputs::new(),
        mode: Mode::Real(None),
    }
}

fn local() -> Steps {
    Steps::Named(examples::local().name)
}

fn ids(start: &CheckedStart) -> Vec<&str> {
    let steps = start.course().navpoints.iter();
    steps.map(|step| step.id.as_str()).collect()
}

/// A library that an older `bdm` wrote.
const LIBRARY: &str = r#"{
  "version": 1,
  "courses": [{
    "name": "Mine",
    "starts_with": ["bead"],
    "navpoints": [
      {"id": "implement", "def": {"name": "Implement", "action": "implement"}},
      {"id": "second", "def": {"name": "Strict review", "action": "verify-completeness",
        "settings": {"agent": {"agent": "codex"}}},
       "on_failure": {"defect": {"return-to": {"navpoint": "implement", "times": 3}},
         "trouble": "ask", "exhausted": "stop"}}
    ]
  }, {
    "name": "Broken",
    "starts_with": ["bead"],
    "navpoints": [
      {"id": "run-tests", "def": {"name": "Run tests", "action": "run-tests"}}
    ]
  }],
  "recent": [],
  "navpoints": [{"name": "Strict read", "action": "read-bead",
    "settings": {"instructions": "Be strict."}}]
}"#;

#[test]
fn a_linear_issue_gets_an_import_and_one_step_alone_does_not() {
    let project = Project::new();
    let linear = |steps| WorkflowRequest {
        issue: Issue::Linear("eng-12".to_owned()),
        ..on_bead("", steps)
    };
    let start = project.check(&linear(local())).unwrap();
    assert_eq!(ids(&start)[0], "import-linear");
    let inputs = [(Fact::LinearIssue, "ENG-12".to_owned())].into();
    assert_eq!(start.inputs(), &inputs);

    let import = Steps::Alone("import-linear".to_owned());
    assert_eq!(
        ids(&project.check(&linear(import)).unwrap()),
        ["import-linear"]
    );
    let read = Steps::Alone("read-bead".to_owned());
    assert!(project.check(&linear(read)).is_err());
}

#[test]
fn a_saved_workflow_of_an_older_version_keeps_its_steps_and_its_budgets() {
    let project = Project::new();
    project.write_library(LIBRARY);
    let mine = Steps::Named("Mine".to_owned());
    let start = project.check(&on_bead("x-1", mine)).unwrap();
    assert_eq!(ids(&start), ["implement", "second"]);
    let review = &start.course().navpoints[1];
    assert_eq!(
        review.on_failure,
        FailureRules {
            defect: Response::ReturnTo {
                navpoint: "implement".to_owned(),
                times: Some(3)
            },
            trouble: Response::Ask,
            exhausted: Exhausted::Stop,
        }
    );
    let agent = review.def.settings.agent.as_ref().unwrap();
    assert_eq!(agent.agent.as_deref(), Some("codex"));
    // The look at the library does not change the file.
    let text = std::fs::read_to_string(project.store.library_file()).unwrap();
    assert_eq!(text, LIBRARY);
}

#[test]
fn one_step_alone_has_no_retry_and_no_later_step() {
    let project = Project::new();
    project.write_library(LIBRARY);
    for name in ["read-bead", "Read bead", "Strict read"] {
        let start = project.check(&on_bead("x-1", Steps::Alone(name.to_owned())));
        let start = start.unwrap();
        assert_eq!(ids(&start), ["read-bead"], "{name}");
        assert_eq!(start.course().navpoints[0].on_failure, FailureRules::stop());
    }
}

#[test]
fn a_reuse_gets_new_values_and_no_old_permission() {
    let project = Project::new();
    let inputs = [(Fact::Target, "main".to_owned())].into();
    let old = project
        .check(&WorkflowRequest {
            inputs,
            ..on_bead("x-1", Steps::Named(examples::ci_before_pr().name))
        })
        .unwrap();
    let old = project
        .store
        .record_start(&StepCaller::Operator, old, Utc::now())
        .unwrap();

    let again = on_bead("x-2", Steps::OfRun(old.id.clone()));
    let error = project.check(&again).unwrap_err().to_string();
    assert!(error.contains("the start does not give"), "{error}");
    let again = WorkflowRequest {
        inputs: [(Fact::Target, "develop".to_owned())].into(),
        ..again
    };
    let start = project.check(&again).unwrap();
    assert_eq!(start.course(), &old.course);
    assert_eq!(start.inputs()[&Fact::Bead], "x-2");
    assert_eq!(start.inputs()[&Fact::Target], "develop");
    let refused = project.preview(&again).authorize(None).unwrap_err();
    assert!(matches!(refused, StartError::NoPermission));
}

#[test]
fn an_invalid_plan_gives_its_problems_and_writes_nothing() {
    let project = Project::new();
    project.write_library(LIBRARY);
    for (steps, text) in [
        (Steps::Named("Broken".to_owned()), "run-tests needs"),
        (Steps::Named("None".to_owned()), "unknown workflow"),
        (Steps::Alone("none".to_owned()), "unknown step"),
        (Steps::OfRun("voyage-123456789abc".to_owned()), "no voyage"),
    ] {
        let error = project.check(&on_bead("x-1", steps)).unwrap_err();
        assert!(error.to_string().contains(text), "{error}");
    }
    assert!(project.store.history().unwrap().is_empty());
    let data = project.dir.path().join("data/projects");
    let files = walk(&data);
    assert_eq!(files, [project.store.library_file()]);
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let entries = std::fs::read_dir(dir).unwrap();
    let paths = entries.map(|entry| entry.unwrap().path());
    let found = paths.map(|path| match path.is_dir() {
        true => walk(&path),
        false => vec![path],
    });
    found.flatten().collect()
}

#[test]
fn a_plan_of_a_window_gives_the_same_start() {
    let project = Project::new();
    for issue in [
        Issue::Bead("x-1".to_owned()),
        Issue::Linear("ENG-1".to_owned()),
    ] {
        let shown = project.check(&WorkflowRequest {
            issue,
            ..on_bead("", local())
        });
        let shown = shown.unwrap();
        let request = WorkflowRequest::of(&shown, Mode::Simulation).unwrap();
        assert_eq!(project.check(&request).unwrap(), shown);
    }
}

fn publishing(target: &str) -> Publishing {
    Publishing {
        permission: Permission {
            version: 1,
            at: Utc::now(),
            by: String::new(),
            authority: PublishAuthority {
                remote: "origin".to_owned(),
                url: "git@github.test:acme/app.git".to_owned(),
                target: target.to_owned(),
            },
            source: Some("bead/x-1".to_owned()),
            actions: ["push-branch".to_owned(), "open-pr".to_owned()].into(),
            files: Files::Any,
            draft: false,
            update: false,
            accepted: None,
        },
        hooks: Vec::new(),
        evaluator: false,
    }
}

#[test]
fn only_the_consent_for_this_preview_permits_the_publishing() {
    let project = Project::new();
    let request = |bead: &str| WorkflowRequest {
        inputs: [(Fact::Target, "main".to_owned())].into(),
        ..on_bead(bead, Steps::Named(examples::ci_before_pr().name))
    };
    let preview = |bead: &str, target: &str| {
        let Preview::Workflow(mut plan) = project.preview(&request(bead)) else {
            unreachable!()
        };
        plan.publishing = Some(publishing(target));
        Preview::Workflow(plan)
    };
    let shown = preview("x-1", "main");
    assert!(matches!(shown.asks(), Some(Ask::Publish(_))));
    // The operator cancelled.
    let refused = shown.clone().authorize(None).unwrap_err();
    assert!(matches!(refused, StartError::NotAccepted));
    // The operator accepted, and then the plan changed.
    let consent = shown.accept();
    for other in [preview("x-2", "main"), preview("x-1", "develop")] {
        let refused = other.authorize(Some(&consent)).unwrap_err();
        assert!(matches!(refused, StartError::Changed));
    }
    let Ok(Work::Workflow(start, How::Permitted(permission))) = shown.authorize(Some(&consent))
    else {
        panic!("not permitted");
    };
    assert_eq!(start.inputs()[&Fact::Bead], "x-1");
    assert_eq!(permission.authority.target, "main");
}

/// The executor makes the plan again before the start.
#[test]
fn only_the_time_of_a_permission_keeps_a_plan_current() {
    let project = Project::new();
    let request = WorkflowRequest {
        inputs: [(Fact::Target, "main".to_owned())].into(),
        ..on_bead("x-1", Steps::Named(examples::ci_before_pr().name))
    };
    let Preview::Workflow(plan) = project.preview(&request) else {
        unreachable!()
    };
    let with = |target: &str, hours: i64| {
        let mut plan = plan.clone();
        let mut publishing = publishing(target);
        publishing.permission.at += chrono::TimeDelta::hours(hours);
        plan.publishing = Some(publishing);
        Preview::Workflow(plan)
    };
    let seen = with("main", 0);
    assert!(seen.is_current(&with("main", 1)));
    assert!(!seen.is_current(&with("develop", 0)));
    assert!(!seen.is_current(&Preview::Workflow(plan.clone())));
    assert!(!seen.is_current(&project.preview(&on_bead("x-1", local()))));
}

#[test]
fn a_simulation_never_becomes_real_work() {
    let project = Project::new();
    let real = on_bead("x-1", local());
    let simulation = WorkflowRequest {
        mode: Mode::Simulation,
        ..real.clone()
    };
    let (real, simulated) = (project.preview(&real), project.preview(&simulation));
    let refused = real
        .clone()
        .authorize(Some(&simulated.accept()))
        .unwrap_err();
    assert!(matches!(refused, StartError::Changed));
    assert!(matches!(
        simulated.authorize(None),
        Ok(Work::Workflow(_, How::Simulation))
    ));
    assert!(matches!(
        real.authorize(None),
        Ok(Work::Workflow(_, How::Local))
    ));
    let publishes = WorkflowRequest {
        inputs: [(Fact::Target, "main".to_owned())].into(),
        steps: Steps::Named(examples::ci_before_pr().name),
        ..simulation
    };
    let refused = project.check(&publishes).unwrap_err();
    assert!(matches!(refused, StartError::SimulatedPublication));
}

#[test]
fn a_stage_needs_the_consent_and_a_start_does_not() {
    let preview = |bead: &str| {
        Preview::Agent(Box::new(AgentPreview {
            bead: BeadId::from(bead),
            title: "One".to_owned(),
            detail: None,
            options: StartOptions {
                promotion: Some(SessionPromotion {
                    base: "main".to_owned(),
                    to: "main".to_owned(),
                    route: vec![RouteStep {
                        branch: "main".to_owned(),
                        via: Via::Pr,
                    }],
                }),
                // A request cannot confirm by itself.
                stage_confirmed: true,
                ..StartOptions::default()
            },
            finish: Finish::of_agent(
                &PromoteConfig::default(),
                &AgentWork {
                    bead,
                    branch: None,
                    promotion: None,
                    paths: None,
                    outlook: &Outlook::default(),
                },
            ),
        }))
    };
    let confirmed = |work| match work {
        Work::Agent(plan) => plan.options.stage_confirmed,
        _ => unreachable!(),
    };
    let shown = preview("x-1");
    assert!(matches!(shown.asks(), Some(Ask::Stage(_))));
    let consent = shown.accept();
    assert!(!confirmed(shown.clone().authorize(None).unwrap()));
    assert!(confirmed(shown.authorize(Some(&consent)).unwrap()));
    let refused = preview("x-2").authorize(Some(&consent)).unwrap_err();
    assert!(matches!(refused, StartError::Changed));

    // An agent that starts the work cannot raise the stopping point.
    let Preview::Agent(mut plan) = preview("x-1") else {
        unreachable!()
    };
    plan.options.caller = Some("bdm-x-9".to_owned());
    let by_agent = Preview::Agent(plan);
    let consent = by_agent.accept();
    assert!(!confirmed(by_agent.authorize(Some(&consent)).unwrap()));
}

#[test]
fn another_stopping_point_is_another_plan() {
    let project = Project::new();
    let preview = project.preview(&on_bead("x-1", local()));
    assert_eq!(preview.finish().at, At::Local);
    let simulated = project.preview(&WorkflowRequest {
        mode: Mode::Simulation,
        ..on_bead("x-1", local())
    });
    assert_eq!(simulated.finish().at, At::Simulation);

    // The steps publish, and the request does not ask for it.
    let publishes = project.preview(&WorkflowRequest {
        inputs: [(Fact::Target, "main".to_owned())].into(),
        ..on_bead("x-1", Steps::Named(examples::ci_before_pr().name))
    });
    let finish = publishes.finish();
    assert_eq!(finish.permission, Needs::Missing);
    assert!(publishes.check().is_err());
    let Preview::Workflow(mut plan) = publishes else {
        unreachable!()
    };
    plan.publishing = Some(Publishing {
        hooks: vec!["pre-push".to_owned()],
        evaluator: true,
        ..publishing("main")
    });
    let finish = Preview::Workflow(plan).finish();
    assert_eq!(finish.permission, Needs::Consent);
    assert_eq!(finish.at, At::PullRequest("main".to_owned()));
    assert_eq!(finish.stops.len(), 2);
    assert!(finish.stops.iter().all(|stop| !stop.can_release));
}
