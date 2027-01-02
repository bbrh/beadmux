use super::*;
use crate::course::examples;
use crate::promote::RouteStep;

fn stage(route: &[(&str, Via)]) -> SessionPromotion {
    SessionPromotion {
        base: "develop".to_owned(),
        to: if route.is_empty() { "none" } else { "x" }.to_owned(),
        route: route
            .iter()
            .map(|(branch, via)| RouteStep {
                branch: (*branch).to_owned(),
                via: *via,
            })
            .collect(),
    }
}

fn plan(stage: Option<&SessionPromotion>, outlook: &Outlook) -> Finish {
    let paths = SessionPaths::new(vec!["src".to_owned()]);
    let work = AgentWork {
        bead: "x-1",
        branch: Some("bead/x-1"),
        promotion: stage,
        paths: Some(&paths),
        outlook,
    };
    Finish::of_agent(&PromoteConfig::default(), &work)
}

fn effects(plan: &Finish) -> Vec<Effect> {
    plan.steps.iter().map(|step| step.effect).collect()
}

#[test]
fn the_default_stays_local() {
    let local = plan(None, &Outlook::default());
    assert_eq!((&local.at, local.permission), (&At::Local, Needs::Nothing));
    assert_eq!(effects(&local), [Effect::Local]);
    assert_eq!((local.remote, local.updates), (None, false));
    // The stage `none` keeps its base branch.
    let none = plan(Some(&stage(&[])), &Outlook::default());
    assert_eq!((none.at, none.permission), (At::Local, Needs::Nothing));
    assert_eq!(none.base.as_deref(), Some("develop"));
}

#[test]
fn the_plan_gives_each_branch_and_each_step_of_the_operator() {
    let outlook = Outlook {
        has_remote: Some(true),
        holds: vec![Hold::NoChecks, Hold::NoRemote],
        unread: None,
    };
    let route = [
        ("develop", Via::Merge),
        ("main", Via::Pr),
        ("live", Via::Pr),
    ];
    let plan = plan(Some(&stage(&route)), &outlook);
    assert_eq!(plan.at, At::PullRequest("live".to_owned()));
    assert_eq!(plan.permission, Needs::Consent);
    let text = plan.lines().join("\n");
    for part in [
        "Finish at: a pull request to live",
        "1. an agent works on bead/x-1, from develop\n",
        "push bead/x-1 to origin, for its checks (remote write)",
        "merge bead/x-1 into the local branch develop\n",
        "push develop to origin",
        "open a pull request from develop to main (remote write)",
        "you merge it to main (only you)",
        "open a pull request from main to live",
        "permitted files: src",
        "permission: only your yes",
        "next steps: bdm promote x-1",
        "Finish at: a pull request to live\n  then you: merge the pull request\n  held: ",
    ] {
        assert!(text.contains(part), "{part:?} is not in\n{text}");
    }
    let released: Vec<bool> = plan.stops.iter().map(|stop| stop.can_release).collect();
    assert_eq!(released, [true, false]);
}

#[test]
fn a_project_without_a_remote_sends_nothing() {
    let outlook = Outlook {
        has_remote: Some(false),
        ..Outlook::default()
    };
    let plan = plan(Some(&stage(&[("develop", Via::Merge)])), &outlook);
    assert_eq!(plan.at, At::Merged("develop".to_owned()));
    assert_eq!(effects(&plan), [Effect::Local, Effect::Local]);
    assert_eq!(plan.remote, None);
}

#[test]
fn a_failed_read_never_gives_a_plan_that_looks_local() {
    let route = stage(&[("develop", Via::Merge)]);
    for has_remote in [Some(true), None] {
        let outlook = Outlook {
            has_remote,
            unread: Some("git stopped".to_owned()),
            ..Outlook::default()
        };
        let plan = plan(Some(&route), &outlook);
        assert!(effects(&plan).contains(&Effect::External));
        assert_eq!(plan.remote.as_ref().unwrap().name, "origin");
        assert!(plan.updates);
        let text = plan.lines().join("\n");
        assert!(text.contains("push bead/x-1 to origin"), "{text}");
        assert!(text.contains("git stopped"), "{text}");
        let unknown = ["if the project has origin", "so this plan can push to it"];
        for part in unknown {
            assert_eq!(text.contains(part), has_remote.is_none(), "{text}");
        }
    }
}

#[test]
fn no_workflow_merges_a_pull_request() {
    for (course, at) in [
        (examples::requirements(), At::Result),
        (examples::local(), At::Local),
        (examples::ci_before_pr(), At::PullRequest("main".to_owned())),
        (
            examples::draft_pr_before_ci(),
            At::PullRequest("main".to_owned()),
        ),
    ] {
        let inputs = [(Fact::Target, "main".to_owned())].into();
        let plan = Finish::of_workflow(&course, &inputs, false, None, Vec::new());
        assert_eq!(plan.at, at, "{}", course.name);
        assert!(plan.steps.iter().all(|step| !step.text.contains("merge")));
        let merges = plan.remains().is_some_and(|text| text.starts_with("merge"));
        assert_eq!(merges, matches!(at, At::PullRequest(_)));
        let simulated = Finish::of_workflow(&course, &inputs, true, None, Vec::new());
        assert_eq!(simulated.at, At::Simulation);
        assert!(effects(&simulated).iter().all(|e| *e == Effect::Local));
    }
}

#[test]
fn each_result_gives_the_action_of_the_operator() {
    let route = stage(&[("develop", Via::Merge), ("main", Via::Pr)]);
    let at = |target: &str, outcome| {
        let step = crate::promoter::Step {
            source: "bead/x-1".to_owned(),
            target: target.to_owned(),
            via: Via::Merge,
            commit: "a".repeat(40),
        };
        let step = Some(step);
        next("bdm-x-1", Some(&route), &Report { step, outcome })
    };
    let url = || "https://example.test/pull/1".to_owned();
    for (found, text) in [
        (
            at("develop", Outcome::Merged("b".repeat(40))),
            "for the next step",
        ),
        (
            at("main", Outcome::PullRequest(url())),
            "merge https://example.test/pull/1",
        ),
        (
            at("develop", Outcome::Waits(Wait::PullRequest(url()))),
            "then run bdm promote bdm-x-1",
        ),
        (at("main", Outcome::Waits(Wait::Checks)), "after the checks"),
        (
            at("main", Outcome::Held(vec![Hold::NoChecks])),
            "release the holds",
        ),
        (
            at("main", Outcome::Held(vec![Hold::BeadOpen])),
            "remove the causes",
        ),
    ] {
        let found = found.unwrap();
        assert!(found.ends_with(text) || found.contains(text), "{found}");
    }
    assert_eq!(at("main", Outcome::Finished("main".to_owned())), None);
    let merge = stage(&[("develop", Via::Merge)]);
    let done = Report {
        step: None,
        outcome: Outcome::Finished("develop".to_owned()),
    };
    let found = next("bdm-x-1", Some(&merge), &done).unwrap();
    assert!(found.starts_with("push develop"));
}
