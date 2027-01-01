//! The change of the remaining steps, and the status of a voyage.

use super::*;
use crate::course::plan::{CheckedPlan, ScopeChange};
use crate::course::status::{Need, Phase, SUMMARY_MAX, StepState, Verdict};

impl Trip {
    fn voyage(&self) -> Voyage {
        self.store.status(&self.id).unwrap()
    }

    async fn pause(&self) {
        let reason = Some("look at it".into());
        let runner = self.runner();
        let pause = runner.pause(&OPERATOR, &self.id, "Alice".into(), reason);
        pause.await.unwrap();
    }

    /// Runs until `outcomes` are used, then the voyage is paused.
    async fn paused_after(outcomes: impl IntoIterator<Item = Outcome>) -> Self {
        let trip = Self::new(examples::local()).await;
        let outcomes: Vec<Outcome> = outcomes.into_iter().collect();
        let Some((last, first)) = outcomes.split_last() else {
            trip.pause().await;
            assert_eq!(trip.drive().await.state, State::Paused);
            return trip;
        };
        // The last action has no result until the pause is there.
        trip.world.set(|f| {
            f.script = first.iter().cloned().collect();
            f.script.push_back(Outcome::Waiting("the pause".into()));
        });
        let task = trip.spawn();
        let operation = loop {
            let p = trip.progress();
            if p.state == State::Waiting && p.attempts.len() == outcomes.len() {
                break p.outstanding.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        trip.pause().await;
        trip.world
            .set(|f| f.results.insert(operation, last.clone()));
        let stopped = task.await.unwrap().unwrap();
        assert_eq!(stopped.progress.state, State::Paused);
        trip
    }

    fn check(&self, course: &Course) -> Result<CheckedPlan> {
        let machine = Machine::new();
        let env = Environment {
            agents: &machine.agents,
            config: &machine.config,
            project_root: std::path::Path::new("/app"),
        };
        self.voyage().check_plan(course, &env)
    }

    async fn revise(&self, plan: CheckedPlan, authorized: Vec<ScopeChange>) -> Result<Voyage> {
        let runner = self.runner();
        runner
            .revise(&OPERATOR, &self.id, plan, authorized, "Alice".into())
            .await
    }

    fn start_file(&self) -> Vec<u8> {
        let dir = self.store.voyage_dir(&self.id).unwrap();
        std::fs::read(dir.join("start.json")).unwrap()
    }
}

fn read() -> Outcome {
    passed_with(Fact::Requirements)
}

fn implemented() -> Outcome {
    passed_with(Fact::Commit)
}

fn refusal(result: Result<CheckedPlan>) -> String {
    match result {
        Err(error @ CourseError::Refused { .. }) => error.to_string(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_paused_voyage_continues_with_new_steps_and_keeps_its_history() {
    let trip = Trip::paused_after([read()]).await;
    let (before, start) = (trip.voyage(), trip.start_file());
    let mut course = before.course().clone();
    course.name = "Another name".into();
    course.navpoints[1].def.settings.instructions = Some("Use the API.".into());
    course.navpoints[1].timeout_minutes = Some(7);
    course.navpoints.remove(3);
    let plan = trip.check(&course).unwrap();
    assert_eq!(plan.scope(), []);
    let revised = trip.revise(plan, vec![]).await.unwrap();
    assert_eq!(revised, trip.voyage());
    let p = &revised.progress;
    // The voyage waits for the operator, at the same step.
    assert_eq!((p.state, p.current.as_str()), (State::Paused, "implement"));
    assert_eq!(p.attempts, before.progress.attempts);
    assert_eq!(p.limits_minutes["implement"], 7);
    assert_eq!(revised.course().name, before.start.course.name);
    assert_eq!(revised.start, before.start);
    assert_eq!(trip.start_file(), start);
    assert_eq!(trip.world.launched(), ["read-bead"]);
    let done = trip.resume().await;
    assert_eq!(done.state, State::Completed);
    let ran = ["read-bead", "implement", "verify-completeness"];
    assert_eq!(trip.world.launched(), ran);
}

#[tokio::test]
async fn the_present_step_can_go_away_but_the_work_cannot_end() {
    let trip = Trip::paused_after([read(), implemented()]).await;
    let mut course = trip.voyage().course().clone();
    course.navpoints.remove(2);
    let plan = trip.check(&course).unwrap();
    let revised = trip.revise(plan, vec![]).await.unwrap();
    assert_eq!(revised.progress.current, "run-tests");
    assert_eq!(revised.status().next, "resume at Run tests");
    course.navpoints.remove(2);
    assert!(refusal(trip.check(&course)).contains("no step remains"));
}

#[tokio::test]
async fn a_change_cannot_touch_the_completed_history() {
    let trip = Trip::paused_after([read(), implemented(), defect()]).await;
    let course = trip.voyage().course().clone();
    // The voyage returned to Implement. Verify has an attempt.
    assert_eq!(trip.progress().current, "implement");
    let mut other = course.clone();
    other.navpoints[0].timeout_minutes = Some(1);
    assert!(refusal(trip.check(&other)).contains("completed step"));
    let mut other = course.clone();
    other.navpoints.remove(0);
    assert!(refusal(trip.check(&other)).contains("completed step"));
    let mut other = course.clone();
    other.navpoints[2].def = NavpointDef::plain("run-tests");
    assert!(refusal(trip.check(&other)).contains("attempts of another action"));
    // A step with attempts can go away, and its name stays in the history.
    let mut other = course.clone();
    other.navpoints.remove(2);
    let plan = trip.check(&other).unwrap();
    let revised = trip.revise(plan, vec![]).await.unwrap();
    assert_eq!(revised.past()[2].name, "Verify completeness");
    assert_eq!(revised.past()[2].verdict, Verdict::Defect);
}

#[tokio::test]
async fn an_invalid_or_old_change_writes_nothing() {
    let trip = Trip::paused_after([read()]).await;
    let mut course = trip.voyage().course().clone();
    course.navpoints[2].on_failure = return_to("nowhere");
    assert!(matches!(
        trip.check(&course),
        Err(CourseError::Invalid { .. })
    ));
    let mut course = trip.voyage().course().clone();
    course.navpoints.pop();
    let plan = trip.check(&course).unwrap();
    let before = trip.voyage();
    let agent = StepCaller::Unknown("bdm-unknown".into());
    let runner = trip.runner();
    let by_agent = runner.revise(&agent, &trip.id, plan.clone(), vec![], "x".into());
    assert!(by_agent.await.is_err());
    assert_eq!(trip.voyage(), before);
    trip.revise(plan.clone(), vec![]).await.unwrap();
    let changed = trip.voyage();
    assert!(matches!(
        trip.revise(plan, vec![]).await,
        Err(CourseError::Changed(_))
    ));
    assert_eq!(trip.voyage(), changed);
    // Between the check and the change, the operator resumed the voyage.
    let mut course = changed.course().clone();
    course.navpoints[1].timeout_minutes = Some(9);
    let plan = trip.check(&course).unwrap();
    trip.runner()
        .resume(&OPERATOR, &trip.id, None)
        .await
        .unwrap();
    assert!(trip.revise(plan, vec![]).await.is_err());
    assert_eq!(trip.voyage().course(), changed.course());
    assert_eq!(trip.drive().await.state, State::Completed);
    assert!(refusal(trip.check(&course)).contains("pause the run"));
}

#[tokio::test]
async fn more_external_scope_needs_the_permission_for_exactly_that_scope() {
    let trip = Trip::paused_after([read()]).await;
    let before = trip.voyage();
    let mut course = before.course().clone();
    course.navpoints[1].def.settings.agent = Some(AgentChoice {
        agent: Some("codex".into()),
        ..AgentChoice::default()
    });
    let plan = trip.check(&course).unwrap();
    let scope = vec![ScopeChange::Agent("codex".into())];
    assert_eq!(plan.scope(), scope);
    for wrong in [vec![], vec![ScopeChange::Agent("claude".into())]] {
        match trip.revise(plan.clone(), wrong).await {
            Err(CourseError::Scope(missing)) => assert_eq!(missing, scope),
            other => panic!("{other:?}"),
        }
        assert_eq!(trip.voyage(), before);
    }
    let revised = trip.revise(plan, scope.clone()).await.unwrap();
    assert_eq!(revised.progress.plans[0].authorized, scope);
    assert_eq!(revised.progress.plans[0].by, "Alice");
    // The permission stays with the voyage.
    assert_eq!(trip.check(revised.course()).unwrap().scope(), []);
}

#[tokio::test]
async fn the_status_tells_a_return_from_the_work_to_do() {
    let trip = Trip::paused_after([read(), implemented(), defect()]).await;
    let voyage = trip.voyage();
    let status = voyage.status();
    assert_eq!(status.issue, Some(value(Fact::Bead)));
    assert_eq!((status.navpoint.as_str(), status.attempt), ("Implement", 2));
    assert_eq!((status.step, status.steps), (2, 4));
    assert_eq!(status.need, Some(Need::Paused));
    assert_eq!(
        status.reason.as_deref(),
        Some("paused by Alice: look at it")
    );
    assert_eq!(status.next, "resume at Implement");
    assert_eq!(status.session.as_deref(), Some("bdm-worker"));
    assert!(!status.implementation_finished);
    let states: Vec<StepState> = voyage.steps().iter().map(|step| step.state).collect();
    let wanted = [
        StepState::Done,
        StepState::Current,
        StepState::Again,
        StepState::Ahead,
    ];
    assert_eq!(states, wanted);
    let failed = &voyage.past()[2];
    assert_eq!(failed.text.as_deref(), Some("page or API?"));
    assert_eq!(failed.then.as_deref(), Some("returned to Implement"));
    assert_eq!(failed.evidence.len(), 1);
    // The new attempt shows what it corrects.
    trip.world.set(|f| f.held = true);
    trip.runner()
        .resume(&OPERATOR, &trip.id, None)
        .await
        .unwrap();
    let task = trip.spawn();
    trip.until(State::Waiting).await;
    let voyage = trip.voyage();
    assert_eq!(voyage.status().need, None);
    assert_eq!(voyage.status().phase, Phase::Running);
    let past = voyage.past();
    assert_eq!(past[2].then.as_deref(), Some("returned to Implement"));
    assert_eq!(past[3].then, None);
    task.abort();
}

#[tokio::test]
async fn a_finished_implementation_is_not_a_finished_voyage() {
    let trip = Trip::paused_after([read(), implemented()]).await;
    let status = trip.voyage().status();
    assert!(status.implementation_finished);
    let text = status.milestone().unwrap();
    assert!(text.contains("The voyage is not: 2 steps left"), "{text}");
    trip.resume().await;
    let mut voyage = trip.voyage();
    let status = voyage.status();
    assert_eq!((status.phase, status.need), (Phase::Completed, None));
    assert_eq!(status.milestone().unwrap(), "The voyage is finished.");
    assert_eq!(status.tests, Some(value(Fact::Tests)));
    // A simulation leaves no work.
    assert_eq!(status.next, "nothing");
    let pull_request = "https://example.test/pull/7".to_owned();
    voyage
        .progress
        .facts
        .insert(Fact::PullRequest, pull_request.clone());
    let status = voyage.status();
    assert_eq!(status.pull_request, Some(pull_request));
    assert!(status.milestone().unwrap().contains("pull/7"));
}

#[tokio::test]
async fn a_dialog_and_a_question_are_different_needs() {
    let trip = Trip::new(single("implement")).await;
    let dialog = Outcome::Dialog("bdm-worker".into());
    trip.world.set(|f| f.script.push_back(dialog));
    let task = trip.spawn();
    trip.until(State::Waiting).await;
    let status = trip.voyage().status();
    assert_eq!(status.need, Some(Need::Dialog));
    assert_eq!(status.phase, Phase::Waiting);
    assert_eq!(status.session.as_deref(), Some("bdm-worker"));
    assert_eq!(status.decision, None);
    task.abort();

    let asking = Asking::new().await;
    asking.trip.world.set(|f| f.script.push_back(defect()));
    asking.drive().await;
    let status = asking.trip.voyage().status();
    assert_eq!(status.need, Some(Need::Decision));
    let record = status.decision.unwrap();
    assert!(status.next.contains(&record), "{}", status.next);
}

#[tokio::test]
async fn the_summary_is_short_and_changes_no_file() {
    let trip = Trip::paused_after([read()]).await;
    let root = trip.dir.path();
    let files = || {
        let mut files = BTreeMap::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                } else {
                    let time = entry.metadata().unwrap().modified().unwrap();
                    files.insert(entry.path(), (time, std::fs::read(entry.path()).unwrap()));
                }
            }
        }
        files
    };
    let before = files();
    let mut fleet = trip.store.fleet().unwrap();
    let summary = fleet.summary(Utc::now());
    assert_eq!(files(), before);
    assert_eq!(trip.world.launched(), ["read-bead"]);
    assert_eq!((summary.voyages.len(), summary.more), (1, 0));

    // The voyages that need the operator are first, and the list has a limit.
    let paused = fleet.voyages[0].clone();
    let state = |state: State, reason: &str| {
        let mut voyage = paused.clone();
        voyage.progress.state = state;
        voyage.progress.reason = Some(reason.into());
        voyage
    };
    fleet.voyages = vec![state(State::Running, "a"); SUMMARY_MAX];
    fleet.voyages.push(paused.clone());
    fleet
        .voyages
        .push(state(State::Interrupted, &"long\nx".repeat(200)));
    fleet.voyages.push(state(State::Completed, "b"));
    fleet.voyages.push(state(State::Failed, "c"));
    fleet.voyages.push(state(State::HandedOff, "d"));
    let summary = fleet.summary(Utc::now());
    assert_eq!((summary.voyages.len(), summary.more), (SUMMARY_MAX, 2));
    assert_eq!((summary.finished, summary.failed), (1, 1));
    assert_eq!(summary.voyages[0].need, Some(Need::Inspect));
    assert_eq!(summary.voyages[1].need, Some(Need::Paused));
    let reason = summary.voyages[0].reason.as_deref().unwrap();
    assert!(!reason.contains('\n') && reason.chars().count() <= 200);
    let later = Utc::now() + chrono::TimeDelta::hours(25);
    assert_eq!(fleet.summary(later).finished, 0);

    // One bad record does not hide the others.
    let dir = trip.store.voyage_dir(&trip.id).unwrap();
    std::fs::write(dir.join("progress.json"), "{").unwrap();
    let fleet = trip.store.fleet().unwrap();
    assert_eq!((fleet.voyages.len(), fleet.unreadable), (0, 1));
}
