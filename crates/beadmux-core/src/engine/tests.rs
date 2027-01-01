//! The rules without a file, a process or a clock of a driver.

use chrono::{TimeDelta, Utc};

use super::*;
use crate::course::question::Revision;
use crate::course::{
    Course, Fact, FailureKind, Navpoint, NavpointDef, Response, StartInputs, StartSnapshot,
    examples,
};

fn value(fact: Fact) -> String {
    match fact {
        Fact::Commit => "a".repeat(40),
        fact => format!("value-{fact:?}"),
    }
}

/// A new run of `course`, as the driver gets it.
fn run(course: Course) -> (Progress, Vec<Navpoint>) {
    let steps = course.navpoints.clone();
    let inputs = course.starts_with.iter().map(|&fact| (fact, value(fact)));
    let start = StartSnapshot {
        version: 1,
        id: "voyage-0123456789ab".into(),
        started_at: Utc::now(),
        inputs: inputs.collect(),
        course,
    };
    let progress = Progress::start(&start, "Alice".into(), false).unwrap();
    assert!(progress.is_new(&start));
    (progress, steps)
}

fn single(action: &str) -> Course {
    Course::standalone(NavpointDef::plain(action))
}

fn report(outcome: Outcome) -> Report {
    Report {
        outcome,
        evidence: vec!["report/1".into()],
        session: None,
    }
}

/// One attempt of the present step, as the driver does it. `None`: it passes.
fn step(p: &mut Progress, steps: &[Navpoint], outcome: Option<Outcome>) {
    let at = steps.iter().find(|step| step.id == p.current).unwrap();
    let action = at.def.action().unwrap();
    let passed = || {
        let values = action.gives.iter().map(|&fact| (fact, value(fact)));
        Outcome::Passed(values.collect::<StartInputs>())
    };
    *p = p.begin(Entry::New, TimeDelta::minutes(1));
    assert_eq!((p.state, p.next), (State::Running, Next::Poll));
    assert_eq!(p.outstanding, p.attempts.last().map(|a| a.operation));
    let now = Revision::default();
    let outcome = p
        .take(action, report(outcome.unwrap_or_else(passed)))
        .unwrap();
    let outcome = p.judge(action, outcome, &now);
    p.conclude(steps, action, outcome, now).unwrap();
}

#[test]
fn only_an_active_run_launches_and_nothing_ends_a_handoff() {
    use Command::{HandOff, Pause, Resume};
    use Control::{Active, HandedOff, Paused};
    for (before, command, after) in [
        (Active, Pause, Ok(Paused)),
        (Active, Resume, Ok(Active)),
        (Active, HandOff, Ok(HandedOff)),
        (Paused, Pause, Ok(Paused)),
        (Paused, Resume, Ok(Active)),
        (Paused, HandOff, Ok(HandedOff)),
        (HandedOff, Pause, Err(Stop::Ended)),
        (HandedOff, Resume, Err(Stop::Ended)),
        (HandedOff, HandOff, Err(Stop::Ended)),
    ] {
        assert_eq!(before.apply(command), after, "{before:?} {command:?}");
    }
    assert_eq!(Active.check_launch(), Ok(()));
    assert_eq!(Paused.check_launch(), Err(Stop::Paused));
    assert_eq!(HandedOff.check_launch(), Err(Stop::Ended));
}

#[test]
fn a_doubt_never_gives_a_second_launch() {
    let (yes, unknown) = (
        || Found::Yes("it".into()),
        || Found::Unknown("no answer".into()),
    );
    let doubt = || Recovery::Inspect("no answer".into());
    let left = || Recovery::Inspect("it exists without a result".into());
    for (session, effect, next) in [
        (Found::No, Found::No, Recovery::Repeat),
        (Found::No, yes(), left()),
        (Found::No, unknown(), doubt()),
        (yes(), Found::No, Recovery::Follow("it".into())),
        (yes(), yes(), Recovery::Follow("it".into())),
        (yes(), unknown(), doubt()),
        (unknown(), Found::No, doubt()),
        (unknown(), yes(), doubt()),
        (unknown(), unknown(), doubt()),
    ] {
        let observed = Observed {
            session,
            effect,
            result: None,
        };
        assert_eq!(observed.clone().recovery(), next);
        // A stored result of the operation is certain.
        let result = report(Outcome::Passed(StartInputs::new()));
        let observed = Observed {
            result: Some(result.clone()),
            ..observed
        };
        assert_eq!(observed.recovery(), Recovery::Reuse(result));
    }
}

#[test]
fn a_limit_ends_the_attempts() {
    assert_eq!(next_attempt(0, 2), Some(1));
    assert_eq!(next_attempt(1, 2), Some(2));
    assert_eq!(next_attempt(2, 2), None);
    assert_eq!(next_attempt(3, 2), None);
    assert_eq!(next_attempt(0, 0), None);
}

#[test]
fn a_workflow_and_one_step_have_the_same_transitions() {
    for course in [examples::local(), single("run-tests")] {
        let count = course.navpoints.len();
        let (mut p, steps) = run(course);
        let (id, mut seen) = (p.id.clone(), Vec::new());
        while !p.state.is_final() {
            seen.push(p.current.clone());
            step(&mut p, &steps, None);
        }
        assert_eq!((p.state, p.next), (State::Completed, Next::Stop));
        assert_eq!((p.id.as_str(), p.attempts.len()), (id.as_str(), count));
        let ids: Vec<String> = steps.iter().map(|step| step.id.clone()).collect();
        assert_eq!(seen, ids);
        assert!(p.outstanding.is_none() && !p.owns_issue());
    }
}

#[test]
fn a_retry_stops_at_the_limit_of_its_step() {
    let trouble = || Some(Outcome::Failed(FailureKind::Trouble, "no answer".into()));
    for retries in [0, 1, 3] {
        for mut course in [examples::local(), single("read-bead")] {
            course.navpoints[0].on_failure.trouble = Response::Retry {
                times: Some(retries),
            };
            let (mut p, steps) = run(course);
            for attempt in 1..=retries + 1 {
                assert_eq!((p.attempt, p.next), (attempt, Next::Launch));
                step(&mut p, &steps, trouble());
            }
            assert_eq!(p.attempts.len() as u32, retries + 1);
            assert!(matches!(p.state, State::Decision | State::Failed));
            assert_ne!(p.next, Next::Launch);
            assert!(p.reason.unwrap().contains("budget exhausted"));
        }
    }
}

#[test]
fn a_report_needs_its_outstanding_operation() {
    let (mut p, steps) = run(single("read-bead"));
    let action = steps[0].def.action().unwrap();
    let late = || report(Outcome::Waiting("the agent".into()));
    assert!(p.take(action, late()).is_err());
    step(&mut p, &steps, None);
    let ended = p.clone();
    assert!(p.take(action, late()).is_err());
    assert_eq!(p, ended);
}

#[test]
fn a_repeated_attempt_keeps_its_operation() {
    let (p, _) = run(single("read-bead"));
    let first = p.begin(Entry::New, TimeDelta::minutes(1));
    for entry in [Entry::Again, Entry::Poll] {
        let next = first.begin(entry, TimeDelta::minutes(5));
        assert_eq!(next.outstanding, first.outstanding);
        assert_eq!(next.attempts.len(), 1);
        assert!(next.attempts[0].deadline > first.attempts[0].deadline);
    }
}
