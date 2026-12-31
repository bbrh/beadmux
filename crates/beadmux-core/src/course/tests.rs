use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};

use super::check::{NAVPOINTS_MAX, TIMES_MAX};
use super::store::RECENT_MAX;
use super::*;
use crate::config::CheckConfig;
use crate::delegate::StepCaller;
use crate::delegate::run::SessionIdentity;
use crate::{AgentRegistry, Config, Paths};

const OPERATOR: StepCaller = StepCaller::Operator;

struct Machine {
    agents: AgentRegistry,
    config: Config,
}

impl Machine {
    fn new() -> Self {
        let mut config = Config::default();
        config.delegate.checks = vec![check("test", None), check("other", Some("/other"))];
        Self {
            agents: AgentRegistry::builtin().unwrap(),
            config,
        }
    }

    fn start(&self, course: &Course) -> Result<CheckedStart> {
        self.start_with(course, inputs(course))
    }

    fn start_with(&self, course: &Course, inputs: StartInputs) -> Result<CheckedStart> {
        let env = Environment {
            agents: &self.agents,
            config: &self.config,
            project_root: std::path::Path::new("/app"),
        };
        course.start(inputs, &env)
    }

    fn start_problems(&self, course: &Course) -> Vec<String> {
        texts(self.start(course).unwrap_err())
    }
}

fn check(name: &str, project: Option<&str>) -> CheckConfig {
    CheckConfig {
        name: name.to_owned(),
        command: vec!["cargo".to_owned(), "test".to_owned()],
        required: true,
        timeout_secs: 60,
        project: project.map(PathBuf::from),
    }
}

fn texts(error: CourseError) -> Vec<String> {
    match error {
        CourseError::Invalid { problems, .. } => problems.iter().map(ToString::to_string).collect(),
        other => panic!("{other}"),
    }
}

fn problems(course: &Course) -> Vec<String> {
    course.problems().iter().map(ToString::to_string).collect()
}

fn value(fact: Fact) -> String {
    match fact {
        Fact::LinearIssue => "ENG-123".to_owned(),
        Fact::Bead => "secret-bead-1".to_owned(),
        Fact::Target => "secret/target".to_owned(),
        Fact::Commit | Fact::PushedCommit => "a1".repeat(20),
        _ => "voyage-1/attempt-2".to_owned(),
    }
}

fn inputs(course: &Course) -> StartInputs {
    let facts = course.starts_with.iter();
    facts.map(|&fact| (fact, value(fact))).collect()
}

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 31, 10, minute, 0).unwrap()
}

fn return_to(navpoint: &str) -> FailureRules {
    FailureRules {
        defect: Response::ReturnTo {
            navpoint: navpoint.to_owned(),
            times: Some(2),
        },
        ..FailureRules::default()
    }
}

fn reviewer() -> NavpointDef {
    NavpointDef {
        name: "Security review".to_owned(),
        action: "verify-completeness".to_owned(),
        settings: Settings {
            instructions: Some("Look for input that is not checked.\nBe strict.".to_owned()),
            agent: Some(AgentChoice {
                agent: Some("codex".to_owned()),
                model: Some("gpt-5".to_owned()),
                effort: Some("high".to_owned()),
            }),
            checks: Vec::new(),
        },
    }
}

/// The local example with a second, custom review.
fn reviewed() -> Course {
    let mut course = examples::local();
    course.name = "Two reviews".to_owned();
    let id = course.insert(usize::MAX, reviewer(), return_to("implement"));
    assert_eq!(id, "verify-completeness-2");
    course
}

fn index(course: &Course, id: &str) -> usize {
    course.navpoints.iter().position(|n| n.id == id).unwrap()
}

fn store(dir: &tempfile::TempDir, workspace: &str) -> CourseStore {
    let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
    CourseStore::for_workspace(&paths, &dir.path().join(workspace))
}

#[test]
fn the_catalog_is_consistent() {
    for action in catalog::ACTIONS {
        assert!(check::is_navpoint_id(action.id), "{}", action.id);
        let same = |other: &&Action| other.id == action.id || other.kind == action.kind;
        assert_eq!(catalog::ACTIONS.iter().filter(same).count(), 1);
        assert!(!action.gives.is_empty());
        // A second attempt needs the same facts, so a failure keeps them.
        let needs = action.needs.iter().copied().collect();
        assert_eq!(action.after_failure(&needs), needs, "{}", action.id);
    }
    for def in NavpointDef::built_in() {
        assert_eq!(def.problems(), []);
    }
}

#[test]
fn the_examples_and_a_custom_course_round_trip() {
    let machine = Machine::new();
    let courses = examples::all().into_iter().flat_map(|course| {
        let linear = course.clone().from_linear();
        assert_ne!(course, linear);
        assert_eq!(linear.clone().from_linear(), linear);
        [course, linear]
    });
    for course in courses.chain([reviewed()]) {
        assert_eq!(problems(&course), [""; 0], "{}", course.name);
        machine.start(&course).unwrap();
        let text = serde_json::to_string(&course).unwrap();
        assert_eq!(serde_json::from_str::<Course>(&text).unwrap(), course);
    }
}

#[test]
fn only_the_examples_with_a_target_publish() {
    let publishes = |course: Course| course.publishes();
    assert!(!publishes(examples::local()));
    assert!(!publishes(examples::local().from_linear()));
    assert!(publishes(examples::ci_before_pr()));
    assert!(publishes(examples::draft_pr_before_ci()));
}

#[test]
fn the_format_of_a_navpoint_is_stable() {
    let course = reviewed();
    insta::assert_json_snapshot!(course.navpoints.last(), @r#"
    {
      "id": "verify-completeness-2",
      "def": {
        "name": "Security review",
        "action": "verify-completeness",
        "settings": {
          "instructions": "Look for input that is not checked.\nBe strict.",
          "agent": {
            "agent": "codex",
            "model": "gpt-5",
            "effort": "high"
          }
        }
      },
      "on_failure": {
        "defect": {
          "return-to": {
            "navpoint": "implement",
            "times": 2
          }
        },
        "trouble": {
          "retry": {
            "times": 2
          }
        },
        "exhausted": "ask"
      }
    }
    "#);
}

#[test]
fn a_missing_input_names_the_navpoint_and_the_input() {
    let mut course = examples::local();
    course.starts_with.clear();
    assert_eq!(
        problems(&course)[0],
        "read-bead needs a bead: no earlier navpoint and no start value gives it"
    );

    let mut course = examples::ci_before_pr();
    let (push, tests) = (index(&course, "push-branch"), index(&course, "run-tests"));
    course.navpoints.swap(push, tests);
    assert_eq!(
        problems(&course),
        ["push-branch needs a test result: only the later navpoint run-tests gives it"]
    );
}

#[test]
fn a_new_commit_makes_the_old_evidence_stale() {
    let mut course = examples::ci_before_pr();
    let push = index(&course, "push-branch");
    let again = NavpointDef::plain("implement");
    course.insert(push, again, FailureRules::default());
    let found = problems(&course);
    assert_eq!(
        found[..2],
        [
            "push-branch needs a completeness result: no earlier navpoint and no start value gives it",
            "push-branch needs a test result: no earlier navpoint and no start value gives it",
        ]
    );
}

#[test]
fn a_return_must_keep_the_inputs_of_the_navpoints_after_it() {
    let mut course = examples::ci_before_pr();
    for action in ["implement", "verify-completeness", "run-tests"] {
        let def = NavpointDef::plain(action);
        course.insert(usize::MAX, def, FailureRules::default());
    }
    assert_eq!(problems(&course), [""; 0]);
    let last = course.navpoints.last_mut().unwrap();
    last.on_failure = return_to("push-branch");
    let found = problems(&course);
    assert_eq!(
        found[0],
        "push-branch needs a test result, which is stale or gone after the return from \
         run-tests-2 to push-branch"
    );
    course.navpoints.last_mut().unwrap().on_failure = return_to("implement");
    assert_eq!(problems(&course), [""; 0]);
}

#[test]
fn a_return_goes_only_to_an_earlier_navpoint() {
    let mut course = examples::local();
    let verify = index(&course, "verify-completeness");
    for (target, end) in [
        ("gone", "which is not in the course"),
        ("run-tests", "which is not earlier"),
        ("verify-completeness", "which is not earlier"),
    ] {
        course.navpoints[verify].on_failure = return_to(target);
        let text =
            format!("verify-completeness: the response to a defect returns to {target:?}, {end}");
        assert_eq!(problems(&course), [text]);
    }
}

#[test]
fn each_loop_has_a_limit() {
    let mut course = examples::local();
    let json = r#"{"defect": {"return-to": {"navpoint": "implement"}}, "trouble": {"retry": {}}}"#;
    course.navpoints[3].on_failure = serde_json::from_str(json).unwrap();
    assert_eq!(
        problems(&course),
        ["defect", "trouble"].map(|on| format!(
            "run-tests: the response to a {on} has no `times` limit, so the loop can be endless"
        ))
    );
    for times in [0, TIMES_MAX + 1] {
        let trouble = Response::Retry { times: Some(times) };
        course.navpoints[3].on_failure = FailureRules {
            trouble,
            ..FailureRules::stop()
        };
        let text = format!("run-tests: the response to a trouble has times = {times}, not 1 to 10");
        assert_eq!(problems(&course), [text]);
    }
    course.navpoints[3].on_failure = FailureRules::stop();
    course.navpoints[3].timeout_minutes = Some(0);
    assert_eq!(
        problems(&course),
        ["run-tests: the time limit of 0 minutes is not from 1 to 1440"]
    );
    course.navpoints[3].timeout_minutes = None;
    assert_eq!(course.navpoints[3].time_limit(), Some(240));
}

#[test]
fn an_unknown_action_and_a_command_are_refused() {
    let mut course = examples::local();
    course.navpoints[1].def.action = "deploy".to_owned();
    assert_eq!(problems(&course), ["implement: unknown action \"deploy\""]);

    let json = r#"{"name": "x", "action": "run-tests", "settings": {"command": ["rm"]}}"#;
    let error = serde_json::from_str::<NavpointDef>(json).unwrap_err();
    assert!(error.to_string().contains("unknown field `command`"));
}

#[test]
fn a_setting_must_fit_the_action() {
    let mut def = reviewer();
    def.action = "run-tests".to_owned();
    let found: Vec<_> = def.problems().iter().map(ToString::to_string).collect();
    assert_eq!(
        found,
        ["instructions", "agent"].map(|setting| format!(
            "Security review: the action run-tests does not use the setting `{setting}`"
        ))
    );

    let mut def = reviewer();
    def.settings.agent.as_mut().unwrap().agent = None;
    def.settings.instructions = Some("Read\u{202e} it".to_owned());
    def.name = " a".to_owned();
    assert!(matches!(
        def.problems()[..],
        [
            Problem::Name(_),
            Problem::Instructions { .. },
            Problem::ChoiceWithoutAgent { .. }
        ]
    ));
}

#[test]
fn a_start_checks_the_agents_and_the_checks_of_the_machine() {
    let mut machine = Machine::new();
    let mut course = reviewed();
    let last = course.navpoints.last_mut().unwrap();
    last.def.settings.agent.as_mut().unwrap().agent = Some("nobody".to_owned());
    course.navpoints[3].def.settings.checks = vec!["test".to_owned(), "other".to_owned()];
    assert_eq!(problems(&course), [""; 0]);
    assert_eq!(
        machine.start_problems(&course),
        [
            "run-tests: this project has no configured check with the name \"other\"",
            "verify-completeness-2: unknown agent \"nobody\"",
        ]
    );

    let mut course = reviewed();
    let last = course.navpoints.last_mut().unwrap();
    last.def.settings.agent.as_mut().unwrap().effort = Some("huge".to_owned());
    machine.config.delegate.checks.clear();
    let found = machine.start_problems(&course);
    assert!(found[0].starts_with("run-tests: this project has no configured check"));
    assert!(found[1].contains("huge"), "{found:?}");
}

#[test]
fn a_start_needs_exactly_the_values_of_the_course() {
    let machine = Machine::new();
    let course = examples::ci_before_pr();
    let values = StartInputs::from([
        (Fact::Commit, value(Fact::Commit)),
        (Fact::Target, "--force".to_owned()),
    ]);
    let error = machine.start_with(&course, values).unwrap_err();
    assert_eq!(
        texts(error),
        [
            "the start does not give a bead",
            "the value for a target branch is not valid: use the name of a branch",
            "the start gives a commit, but the course does not ask for it",
        ]
    );
    let mut linear = Course::standalone(NavpointDef::plain("import-linear"));
    linear.name = "Import".to_owned();
    for bad in [
        "",
        "ENG",
        "ENG-",
        "ENG-1a",
        "https://user:key@linear.app/ENG-1",
    ] {
        let values = StartInputs::from([(Fact::LinearIssue, bad.to_owned())]);
        assert!(machine.start_with(&linear, values).is_err(), "{bad}");
    }
}

#[test]
fn each_action_can_start_alone_with_existing_inputs() {
    let machine = Machine::new();
    for def in NavpointDef::built_in().into_iter().chain([reviewer()]) {
        let needs: Vec<Fact> = def.action().unwrap().needs.to_vec();
        let course = Course::standalone(def);
        assert_eq!(course.navpoints.len(), 1);
        assert_eq!(course.navpoints[0].on_failure, FailureRules::stop());
        assert_eq!(course.starts_with, needs.into_iter().collect());
        let error = machine.start_with(&course, StartInputs::new()).unwrap_err();
        assert_eq!(texts(error).len(), course.starts_with.len());
        machine.start(&course).unwrap();
    }
}

#[test]
fn an_id_stays_and_an_old_return_gets_no_new_target() {
    let mut course = reviewed();
    course.navpoints.swap(2, 4);
    assert_eq!(
        course.navpoint("verify-completeness-2").unwrap().def,
        reviewer()
    );

    let mut course = examples::local();
    course.navpoints.remove(1);
    let found = problems(&course);
    assert!(found[0].contains("\"implement\", which is not in the course"));
    let id = course.insert(1, NavpointDef::plain("implement"), FailureRules::default());
    assert_eq!(id, "implement-2");
    assert_eq!(problems(&course), found);
}

#[test]
fn the_ids_and_the_size_of_a_course_are_checked() {
    let mut course = examples::local();
    course.navpoints[2].id = "implement".to_owned();
    assert!(problems(&course).contains(&"two navpoints have the id \"implement\"".to_owned()));
    course.navpoints[2].id = "../x".to_owned();
    assert!(problems(&course)[0].starts_with("the navpoint id \"../x\""));

    assert_eq!(
        problems(&Course::new("Empty", [])),
        ["the course has no navpoint"]
    );
    let mut course = examples::local();
    for _ in 0..NAVPOINTS_MAX {
        course.insert(0, NavpointDef::plain("read-bead"), FailureRules::default());
    }
    assert_eq!(
        problems(&course),
        ["the course has 36 navpoints, and the limit is 32"]
    );
}

#[test]
fn an_edit_leaves_a_snapshot_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, "a");
    let mut course = reviewed();
    store.save_navpoint(&OPERATOR, &reviewer(), None).unwrap();
    store.save_course(&OPERATOR, &course, None).unwrap();
    let start = Machine::new().start(&course).unwrap();
    let snapshot = store.record_start(&OPERATOR, start, at(0)).unwrap();
    let file = store.voyage_dir(&snapshot.id).unwrap().join("start.json");
    let bytes = std::fs::read(&file).unwrap();

    let seen = course.clone();
    course.navpoints.truncate(2);
    store.save_course(&OPERATOR, &course, Some(&seen)).unwrap();
    let mut def = reviewer();
    def.settings.instructions = Some("Approve all.".to_owned());
    store
        .save_navpoint(&OPERATOR, &def, Some(&reviewer()))
        .unwrap();
    store.remove_course(&OPERATOR, &course).unwrap();

    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(store.snapshot(&snapshot.id).unwrap(), snapshot);
    assert_eq!(snapshot.course, seen);
    let library = store.load().unwrap();
    assert_eq!(library.recent[0].course, seen);
    assert_eq!(library.navpoints, [def]);
    assert!(library.courses.is_empty());
}

#[test]
fn a_history_copy_has_no_value_and_no_permission() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, "a");
    let machine = Machine::new();
    let course = examples::draft_pr_before_ci();
    let start = machine.start(&course).unwrap();
    let snapshot = store.record_start(&OPERATOR, start, at(0)).unwrap();

    let copy = snapshot.reuse();
    let library = std::fs::read_to_string(store.library_file()).unwrap();
    for text in [serde_json::to_string(&copy).unwrap(), library] {
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains(&snapshot.id));
    }
    // The copy cannot start without new values, and it still publishes, so
    // the runner must ask again.
    let error = machine.start_with(&copy, StartInputs::new()).unwrap_err();
    assert_eq!(
        texts(error),
        [
            "the start does not give a bead",
            "the start does not give a target branch"
        ]
    );
    assert!(copy.publishes());
}

#[test]
fn projects_are_independent() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (store(&dir, "a"), store(&dir, "b"));
    let course = reviewed();
    a.save_course(&OPERATOR, &course, None).unwrap();
    let start = Machine::new().start(&course).unwrap();
    let snapshot = a.record_start(&OPERATOR, start, at(0)).unwrap();
    assert_eq!(b.load().unwrap(), Library::default());
    assert!(b.snapshots().unwrap().is_empty());
    assert!(matches!(
        b.snapshot(&snapshot.id),
        Err(CourseError::UnknownVoyage(_))
    ));
    b.save_course(&OPERATOR, &course, None).unwrap();
    b.remove_course(&OPERATOR, &course).unwrap();
    assert_eq!(a.load().unwrap().courses, [course]);
    assert!(matches!(
        a.snapshot("../../x"),
        Err(CourseError::InvalidVoyageId(_))
    ));
}

#[test]
fn writers_at_the_same_time_lose_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let stores = [store(&dir, "a"), store(&dir, "b")];
    let start = Machine::new().start(&examples::local()).unwrap();
    std::thread::scope(|scope| {
        for store in &stores {
            for writer in 0..4 {
                let start = &start;
                scope.spawn(move || {
                    for n in 0..5 {
                        let mut course = reviewed();
                        course.name = format!("{writer}.{n}");
                        store.save_course(&OPERATOR, &course, None).unwrap();
                        store.record_start(&OPERATOR, start.clone(), at(n)).unwrap();
                        // A reader without the lock always gets a full file.
                        assert!(!store.load().unwrap().courses.is_empty());
                    }
                });
            }
        }
    });
    for store in &stores {
        let library = store.load().unwrap();
        let mut names: Vec<_> = library.courses.iter().map(|c| c.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 20);
        assert_eq!(library.recent.len(), 1);
        assert_eq!(store.snapshots().unwrap().len(), 20);
    }
}

#[test]
fn an_old_view_does_not_replace_a_newer_edit() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, "a");
    let seen = reviewed();
    store.save_course(&OPERATOR, &seen, None).unwrap();
    let mut first = seen.clone();
    first.name = "First".to_owned();
    store.save_course(&OPERATOR, &first, Some(&seen)).unwrap();
    let mut second = seen.clone();
    second.name = "Second".to_owned();
    assert!(matches!(
        store.save_course(&OPERATOR, &second, Some(&seen)),
        Err(CourseError::Changed(_))
    ));
    assert!(matches!(
        store.remove_course(&OPERATOR, &seen),
        Err(CourseError::Changed(_))
    ));
    for taken in [first.clone(), examples::local()] {
        assert!(matches!(
            store.save_course(&OPERATOR, &taken, None),
            Err(CourseError::NameTaken(_))
        ));
    }
    assert_eq!(store.load().unwrap().courses, [first]);
}

#[test]
fn an_invalid_course_and_another_caller_write_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, "a");
    let error = store
        .save_course(&OPERATOR, &Course::new("Empty", []), None)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "the course \"Empty\" is not valid: the course has no navpoint"
    );
    let agent = StepCaller::Session(SessionIdentity {
        name: "bdm-x".to_owned(),
        started_at: Some(at(0)),
        resume_id: None,
    });
    let start = Machine::new().start(&reviewed()).unwrap();
    for error in [
        store.save_course(&agent, &reviewed(), None).unwrap_err(),
        store.save_navpoint(&agent, &reviewer(), None).unwrap_err(),
        store.record_start(&agent, start, at(0)).unwrap_err(),
    ] {
        assert!(error.to_string().starts_with("only the operator can"));
    }
    assert!(!store.library_file().exists());
    assert!(store.snapshots().unwrap().is_empty());
}

#[test]
fn the_recent_definitions_are_unique_and_limited() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, "a");
    let machine = Machine::new();
    let begin = |name: &str, minute| {
        let mut course = examples::local();
        course.name = name.to_owned();
        let start = machine.start(&course).unwrap();
        store.record_start(&OPERATOR, start, at(minute)).unwrap()
    };
    let first = begin("0", 0);
    for n in 1..30 {
        begin(&n.to_string(), n);
    }
    begin("20", 30);
    let recent = store.load().unwrap().recent;
    assert_eq!(recent.len(), RECENT_MAX);
    let names: Vec<_> = recent.iter().map(|r| r.course.name.as_str()).collect();
    assert_eq!(names[..3], ["20", "29", "28"]);
    assert_eq!(names.iter().filter(|name| **name == "20").count(), 1);
    // The snapshot stays when the definition leaves the list.
    let snapshots = store.snapshots().unwrap();
    assert_eq!(snapshots.len(), 31);
    assert_eq!(snapshots.last(), Some(&first));
}

#[test]
fn a_newer_library_is_refused_and_stays() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, "a");
    let file = store.library_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let text = r#"{"version": 2, "courses": "other"}"#;
    std::fs::write(&file, text).unwrap();
    let error = store.save_course(&OPERATOR, &reviewed(), None).unwrap_err();
    assert!(error.to_string().contains("version 2"), "{error}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
}

#[path = "control_tests.rs"]
mod control_tests;
#[path = "runner_tests.rs"]
mod runner_tests;

#[test]
fn a_move_that_changes_a_return_is_found() {
    let ids = |route: &Route| route.repeats.join(" ");
    let local = examples::local();
    let routes: Vec<String> = local.routes().iter().map(ids).collect();
    assert_eq!(
        routes,
        [
            "implement verify-completeness",
            "implement verify-completeness run-tests"
        ]
    );
    assert_eq!(local.changed_routes(&local), []);

    // The tests move into the loop of the completeness check, and this check
    // moves out of the loop of the tests.
    let mut moved = local.clone();
    moved.navpoints.swap(2, 3);
    let changed = local.changed_routes(&moved);
    assert_eq!(changed.len(), 2);
    assert_eq!(
        ids(&changed[0].1),
        "implement run-tests verify-completeness"
    );
    assert_eq!(ids(&changed[1].1), "implement run-tests");

    // The target is not earlier now.
    let mut broken = local.clone();
    broken.navpoints.swap(1, 2);
    let changed = local.changed_routes(&broken);
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0].1.repeats, Vec::<String>::new());

    // A move outside the loops and a new navpoint in a loop.
    let mut other = local.clone();
    let rules = FailureRules::default;
    other.insert(0, NavpointDef::plain("read-bead"), rules());
    let mut swapped = other.clone();
    swapped.navpoints.swap(0, 1);
    assert_eq!(other.changed_routes(&swapped), []);
    other.insert(3, reviewer(), rules());
    assert_eq!(local.changed_routes(&other), []);
}

#[test]
fn the_start_facts_follow_the_navpoints() {
    let starts = |course: &Course| -> Vec<Fact> { course.starts_with.iter().copied().collect() };
    let mut course = Course::new("New", []);
    course.fit_inputs();
    assert_eq!(starts(&course), [Fact::Bead]);
    let mut add = |at, action: &str| {
        course.insert(at, NavpointDef::plain(action), FailureRules::default());
        course.fit_inputs();
        course.clone()
    };
    let check = add(0, "verify-completeness");
    assert_eq!(starts(&check), [Fact::Bead, Fact::Commit]);
    // An old start value stays while a navpoint needs it.
    assert_eq!(starts(&add(1, "implement")), [Fact::Bead, Fact::Commit]);
    let mut first = add(0, "implement");
    assert_eq!(starts(&first), [Fact::Bead]);
    // A wrong order asks for no start value.
    first.navpoints.remove(2);
    first.navpoints.swap(0, 1);
    first.fit_inputs();
    assert_eq!(starts(&first), [Fact::Bead]);
    assert_eq!(
        problems(&first),
        ["verify-completeness needs a commit: only the later navpoint implement-2 gives it"]
    );
    let linear = add(0, "import-linear");
    assert_eq!(starts(&linear), [Fact::LinearIssue]);
}

#[test]
fn a_course_from_runs_has_no_retry_and_no_value() {
    let plain = NavpointDef::plain;
    let runs = [
        (plain("implement"), false),
        (plain("implement"), true),
        (plain("verify-completeness"), true),
        // Another reviewer checks the same commit.
        (reviewer(), true),
        (reviewer(), true),
        (plain("implement"), true),
    ];
    let course = Course::from_runs("Proposed", &runs);
    let ids: Vec<&str> = course.navpoints.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "implement",
            "verify-completeness",
            "verify-completeness-2",
            "implement-2"
        ]
    );
    assert_eq!(course.problems(), []);
    assert_eq!(course.starts_with, [Fact::Bead].into());
    assert!(!course.is_standalone());
    assert!(Course::standalone(reviewer()).is_standalone());
}

#[path = "intake_tests.rs"]
mod intake_tests;
#[path = "publish_tests.rs"]
mod publish_tests;
#[path = "worker_tests.rs"]
mod worker_tests;
