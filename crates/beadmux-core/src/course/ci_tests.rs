//! Check CI and Mark PR ready with the fake GitHub of the parent module. No test
//! uses the network.

use serde_json::{Value, json};

use super::*;
use crate::course::ci::{CheckState, CiEntry};
use crate::delegate::deliver::publish::fake::{Look, Trigger, Workflow, answer};
use crate::github::fixtures;
use crate::pr_list;

/// The workflow of this project.
const CI_YML: &str = include_str!("../../../../.github/workflows/ci.yml");
const PASSED: [(&str, &str); 2] = [("ubuntu-latest", "SUCCESS"), ("macos-latest", "SUCCESS")];

/// The trigger of a feature branch in the text of a workflow.
fn trigger_of(text: &str) -> Trigger {
    let events = text.split_once("\non:\n").unwrap().1;
    let events: Vec<&str> = events
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with(' '))
        .map(str::trim)
        .collect();
    if events.contains(&"push:") && !events.contains(&"branches: [main]") {
        Trigger::Push
    } else if events.contains(&"pull_request:") {
        Trigger::PullRequest
    } else {
        Trigger::Never
    }
}

fn steps(actions: &[&str]) -> Course {
    let mut course = Course::new("Publish", []);
    for action in actions {
        let rules = FailureRules::default();
        course.insert(usize::MAX, NavpointDef::plain(action), rules);
    }
    course.fit_inputs();
    course
}

fn branch_first() -> Course {
    steps(&["push-branch", "check-ci", "open-pr"])
}

fn draft_first() -> Course {
    steps(&["push-branch", "open-draft-pr", "check-ci", "mark-ready"])
}

impl Quay {
    fn workflow<T>(&self, change: impl FnOnce(&mut Workflow) -> T) -> T {
        change(&mut self.programs.fake.github.lock().unwrap().workflow)
    }

    fn script(&self, looks: &[&[(&'static str, &'static str)]]) {
        let looks: Vec<Look> = looks.iter().map(|look| look.to_vec()).collect();
        self.workflow(|workflow| workflow.scripts.push_back(looks));
    }

    fn push(&self) {
        let refspec = format!("{BRANCH}:{BRANCH}");
        let path = self.remote.to_str().unwrap();
        git(&self.root, &["push", "-q", path, &refspec]);
    }

    fn ci(&self, id: &str) -> Vec<CiEntry> {
        self.store.ci(id).unwrap().entries
    }

    /// The calls that write to GitHub.
    fn writes(&self) -> Vec<String> {
        let calls = self.programs.fake.github.lock().unwrap().calls.clone();
        let words = ["pr create", "pr ready", "--method="];
        let is_write = |call: &String| words.iter().any(|word| call.contains(word));
        calls.into_iter().filter(is_write).collect()
    }

    /// Check CI alone, on the head of the branch, without a permission.
    async fn begin_check(&self) -> String {
        let course = alone("check-ci").for_bead();
        let inputs = [
            (Fact::Bead, BEAD.to_owned()),
            (Fact::PushedCommit, self.head()),
        ];
        let start = Machine::new().start_with(&course, inputs.into()).unwrap();
        let runner = Runner::for_tests(self.store.clone());
        let begun = runner.begin_real(&OPERATOR, "Alice".into(), start);
        begun.await.unwrap().start.id
    }

    async fn check(&self) -> Progress {
        self.drive(&self.begin_check().await).await
    }
}

fn failure(progress: &Progress) -> (FailureKind, String) {
    match &progress.attempts.last().unwrap().outcome {
        Some(Outcome::Failed(kind, why)) => (*kind, why.clone()),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_green_branch_comes_before_the_pull_request() {
    let quay = Quay::new();
    quay.script(&[
        &[("ubuntu-latest", "QUEUED")],
        &[
            ("ubuntu-latest", "SUCCESS"),
            ("macos-latest", "IN_PROGRESS"),
        ],
        &PASSED,
    ]);
    let done = quay.go(&branch_first()).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    let pulls = quay.pulls();
    assert!(pulls.len() == 1 && !pulls[0].draft);
    let [entry] = &quay.ci(&done.id)[..] else {
        panic!("not one attempt");
    };
    assert_eq!(entry.commit, quay.head());
    assert_eq!(entry.target.as_deref(), Some("main"));
    assert_eq!(entry.repository.as_deref(), Some("github.test/acme/app"));
    let check = &entry.found.checks[0];
    assert_eq!(
        (check.name.as_str(), check.state),
        ("ubuntu-latest", CheckState::Passed)
    );
    assert_eq!(check.workflow.as_deref(), Some("CI"));
    assert!(check.link.as_ref().unwrap().ends_with("/runs/7/job/1"));
    // Each look is for the exact commit.
    assert!(quay.workflow(|w| w.looks.iter().all(|look| *look == quay.head())));
}

#[tokio::test]
async fn the_ci_of_this_project_needs_the_draft_first() {
    let trigger = trigger_of(CI_YML);
    assert_eq!(trigger, Trigger::PullRequest);
    for (name, _) in PASSED {
        assert!(CI_YML.contains(name));
    }
    let quay = Quay::new();
    quay.workflow(|workflow| workflow.trigger = trigger);
    let done = quay.go(&draft_first()).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    let pulls = quay.pulls();
    assert!(pulls.len() == 1 && !pulls[0].draft);
    let url = &done.facts[&Fact::PullRequest];
    assert_eq!(Some(url), quay.ci(&done.id)[0].pull_request.as_ref());
    assert_eq!(url, &done.facts[&Fact::DraftPullRequest]);
    let writes = quay.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");

    // The other order gets no run, and the operator sees why.
    let quay = Quay::new();
    quay.workflow(|workflow| workflow.trigger = trigger);
    let why = held(&quay.go(&steps(&["push-branch", "check-ci"])).await);
    assert!(why.contains("no workflow was triggered"), "{why}");
    assert!(why.contains("Draft PR before CI"), "{why}");
    assert!(quay.pulls().is_empty());
}

#[tokio::test]
async fn a_check_alone_only_reads() {
    let quay = Quay::new();
    quay.push();
    let done = quay.check().await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert!(quay.store.permission(&done.id).unwrap().is_none());
    assert!(quay.store.publication(&done.id).unwrap().is_none());
    assert!(quay.writes().is_empty() && quay.pulls().is_empty());
    let evidence = &done.attempts[0].evidence;
    assert_eq!(evidence[0], done.facts[&Fact::Ci]);
    assert!(
        evidence
            .iter()
            .any(|line| line.contains("macos-latest (CI): success"))
    );

    // A failure ends the voyage with its evidence, and corrects nothing.
    let quay = Quay::new();
    quay.push();
    quay.script(&[&[("ubuntu-latest", "FAILURE"), ("macos-latest", "FAILURE")]]);
    let failed = quay.check().await;
    assert_eq!((failed.state, failed.attempts.len()), (State::Failed, 1));
    let (kind, why) = failure(&failed);
    assert_eq!(kind, FailureKind::Defect);
    assert!(
        why.contains("job/1") && why.contains("test rows_1 ... FAILED"),
        "{why}"
    );
    // Neither a control character, the time nor a secret is in the text.
    assert!(!why.contains('\u{1b}') && !why.contains("10:00:00"));
    assert!(!why.contains("rows_2 ... "), "{why}");
    assert!(quay.writes().is_empty());

    // The commit is not on the remote.
    let quay = Quay::new();
    let absent = quay.check().await;
    assert_eq!(absent.state, State::Failed);
    assert!(failure(&absent).1.contains("at no commit"));
}

#[tokio::test]
async fn only_checks_that_passed_are_a_pass() {
    for (state, text) in [
        ("CANCELLED", "cancelled"),
        ("TIMED_OUT", "timed_out"),
        ("STALE", "stale"),
        ("ACTION_REQUIRED", "action_required"),
        ("NEW_WORD", "new_word"),
    ] {
        let quay = Quay::new();
        quay.script(&[&[("ubuntu-latest", "SUCCESS"), ("macos-latest", state)]]);
        let stopped = quay.go(&branch_first()).await;
        let why = held(&stopped);
        assert!(why.contains(text), "{state}: {why}");
        assert!(!stopped.facts.contains_key(&Fact::Ci));
        assert!(quay.pulls().is_empty());
    }
    let quay = Quay::new();
    quay.push();
    quay.script(&[&[("ubuntu-latest", "SKIPPED")]]);
    assert!(
        failure(&quay.check().await)
            .1
            .contains("skipped each check")
    );
}

#[tokio::test(start_paused = true)]
async fn a_pending_or_absent_check_waits_and_never_passes() {
    let quay = Quay::new();
    quay.push();
    let id = quay.begin_check().await;
    let mut voyage = quay.store.status(&id).unwrap();
    voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
    let action = catalog::find("check-ci").unwrap();
    quay.script(&[&[("ubuntu-latest", "SUCCESS"), ("macos-latest", "QUEUED")]]);
    let mut watcher = quay.watcher();
    let began = tokio::time::Instant::now();
    let mut report = watcher.launch(&voyage, action, None).await;
    for _ in 0..20 {
        assert!(matches!(&report.outcome, Outcome::Waiting(why) if why.contains("macos-latest")));
        report = watcher.poll(&voyage, action).await;
    }
    // The polls have a fixed distance.
    assert_eq!(began.elapsed().as_secs(), 20 * 30);
    assert_eq!(quay.workflow(|workflow| workflow.looks.len()), 21);

    // A delayed start is not an absent workflow.
    let quay = Quay::new();
    quay.push();
    quay.script(&[&[], &[], &[], &PASSED]);
    let delayed = quay.watched().await;
    assert!(matches!(&delayed, Outcome::Passed(_)), "{delayed:?}");
    // After some minutes, it is one.
    let quay = Quay::new();
    quay.push();
    quay.workflow(|workflow| workflow.trigger = Trigger::Never);
    let absent = quay.watched().await;
    let Outcome::Failed(FailureKind::Trouble, why) = absent else {
        panic!("{absent:?}");
    };
    assert!(why.contains("no workflow was triggered"), "{why}");
}

impl Quay {
    /// Check CI alone with the real waits, without a runner.
    async fn watched(&self) -> Outcome {
        let mut voyage = self.store.status(&self.begin_check().await).unwrap();
        voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
        let action = catalog::find("check-ci").unwrap();
        let mut watcher = self.watcher();
        let mut report = watcher.launch(&voyage, action, None).await;
        while report.outcome.is_wait() {
            report = watcher.poll(&voyage, action).await;
        }
        report.outcome
    }
}

#[tokio::test]
async fn the_required_checks_decide() {
    // The target needs both names, from its protection and from a ruleset.
    let required = vec!["ubuntu-latest", "macos-latest"];
    let quay = Quay::new();
    quay.workflow(|workflow| workflow.required = required.clone());
    quay.script(&[&[
        ("ubuntu-latest", "SUCCESS"),
        ("macos-latest", "SUCCESS"),
        ("nightly", "FAILURE"),
    ]]);
    let done = quay.go(&branch_first()).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    let entry = &quay.ci(&done.id)[0];
    let states: Vec<(bool, CheckState)> = entry
        .found
        .checks
        .iter()
        .map(|check| (check.required, check.state))
        .collect();
    assert_eq!(states[2], (false, CheckState::Failed));
    assert!(states[0].0 && states[1].0);

    // One of them never starts.
    let quay = Quay::new();
    quay.workflow(|workflow| workflow.required = required);
    quay.script(&[&[("ubuntu-latest", "SUCCESS")]]);
    let why = held(&quay.go(&steps(&["push-branch", "check-ci"])).await);
    assert!(why.contains("did not start: macos-latest"), "{why}");
}

const APP: i64 = 123;
const OTHER_APP: i64 = 456;

fn app(id: i64) -> Value {
    json!({ "databaseId": id })
}

/// What one look tells about `jobs` with their apps.
async fn look(
    jobs: &[(&'static str, &'static str, Value)],
    protection: Value,
    ruleset: Value,
) -> (Quay, Outcome) {
    let quay = Quay::new();
    let course = steps(&["push-branch", "check-ci"]);
    let id = quay.begin(&course, "main", grant(&course)).await.start.id;
    quay.push();
    let looks: Vec<_> = jobs
        .iter()
        .map(|(name, state, _)| (*name, *state))
        .collect();
    quay.script(&[&looks]);
    quay.workflow(|workflow| {
        workflow.apps = jobs.iter().map(|(.., app)| app.clone()).collect();
        workflow.protection = Some(protection);
        workflow.ruleset = Some(ruleset);
    });
    let mut voyage = quay.store.status(&id).unwrap();
    voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
    let head = quay.head();
    voyage.progress.facts.insert(Fact::PushedCommit, head);
    let action = catalog::find("check-ci").unwrap();
    let outcome = quay.watcher().launch(&voyage, action, None).await.outcome;
    (quay, outcome)
}

#[tokio::test]
async fn a_required_check_of_an_app_accepts_only_this_app() {
    // GitHub puts the name also in the plain list.
    let protection = json!({"contexts": ["unit"], "checks": [{"context": "unit", "app_id": APP}]});
    let ruleset = json!([{"context": "unit", "integration_id": APP}]);
    let sources = [(protection, json!([])), (json!({"contexts": []}), ruleset)];
    for (protection, ruleset) in &sources {
        let look = async |jobs: &[_]| look(jobs, protection.clone(), ruleset.clone()).await.1;
        // Another app, no app, and an app without an id.
        for wrong in [app(OTHER_APP), Value::Null, json!({"databaseId": null})] {
            let absent = look(&[("unit", "SUCCESS", wrong)]).await;
            assert!(
                matches!(&absent, Outcome::Waiting(why)
                    if why.contains("did not start: unit (app 123)")),
                "{absent:?}"
            );
        }
        let passed = look(&[("unit", "SUCCESS", app(APP))]).await;
        assert!(matches!(passed, Outcome::Passed(_)), "{passed:?}");
        // The same name of another app decides nothing, in each order.
        let own = ("unit", "SUCCESS", app(APP));
        let other = ("unit", "FAILURE", app(OTHER_APP));
        for jobs in [[own.clone(), other.clone()], [other, own]] {
            let passed = look(&jobs).await;
            assert!(matches!(passed, Outcome::Passed(_)), "{passed:?}");
        }
        let failed = [
            ("unit", "SUCCESS", app(OTHER_APP)),
            ("unit", "FAILURE", app(APP)),
        ];
        let failed = look(&failed).await;
        assert!(matches!(failed, Outcome::Failed(FailureKind::Defect, _)));
    }
}

#[tokio::test]
async fn each_app_of_the_same_name_is_necessary() {
    let both = json!([
        {"context": "unit", "integration_id": APP},
        {"context": "unit", "integration_id": OTHER_APP},
    ]);
    let none = json!({"contexts": []});
    let one = [("unit", "SUCCESS", app(APP))];
    let absent = look(&one, none.clone(), both.clone()).await.1;
    assert!(matches!(&absent, Outcome::Waiting(why) if why.contains("unit (app 456)")));
    let two = [one[0].clone(), ("unit", "SUCCESS", app(OTHER_APP))];
    let passed = look(&two, none, both).await.1;
    assert!(matches!(passed, Outcome::Passed(_)), "{passed:?}");
    // The plain name of the protection does not release the app of a ruleset.
    let pinned = json!([{"context": "unit", "integration_id": APP}]);
    let other = [("unit", "SUCCESS", app(OTHER_APP))];
    let absent = look(&other, json!({"contexts": ["unit"]}), pinned).await.1;
    assert!(matches!(&absent, Outcome::Waiting(why) if why.contains("unit (app 123)")));
}

#[tokio::test]
async fn a_required_check_without_an_app_accepts_each_source() {
    let none = json!({"contexts": []});
    let cases = [
        (json!({"contexts": ["unit"]}), json!([])),
        (
            json!({"checks": [{"context": "unit", "app_id": -1}]}),
            json!([]),
        ),
        (
            json!({"checks": [{"context": "unit", "app_id": null}]}),
            json!([]),
        ),
        (
            none.clone(),
            json!([{"context": "unit", "integration_id": -1}]),
        ),
        (
            none.clone(),
            json!([{"context": "unit", "integration_id": null}]),
        ),
        (none, json!([{"context": "unit"}])),
    ];
    for (protection, ruleset) in cases {
        for source in [app(OTHER_APP), Value::Null] {
            let jobs = [("unit", "SUCCESS", source)];
            let passed = look(&jobs, protection.clone(), ruleset.clone()).await.1;
            assert!(
                matches!(passed, Outcome::Passed(_)),
                "{protection} {ruleset}"
            );
        }
    }
}

#[tokio::test]
async fn a_required_name_is_compared_completely() {
    // The names differ only after the part that a message shows.
    let start: &'static str = "n".repeat(250).leak();
    let required = json!([{"context": format!("{start}-a"), "integration_id": APP}]);
    let none = json!({"contexts": []});
    let other: &'static str = format!("{start}-b").leak();
    let absent = look(
        &[(other, "SUCCESS", app(APP))],
        none.clone(),
        required.clone(),
    )
    .await;
    assert!(matches!(&absent.1, Outcome::Waiting(why) if why.contains("did not start")));
    let own: &'static str = format!("{start}-a").leak();
    let (quay, passed) = look(&[(own, "SUCCESS", app(APP))], none, required).await;
    assert!(matches!(passed, Outcome::Passed(_)), "{passed:?}");
    let id = &quay.store.voyage_ids().unwrap()[0];
    let check = &quay.ci(id)[0].found.checks[0];
    assert_eq!((check.name.as_str(), check.app), (own, Some(APP)));
}

/// The app of the check changes to another one after the recorded pass.
#[tokio::test]
async fn no_pull_request_opens_or_gets_ready_with_the_check_of_another_app() {
    let rule = json!([{"context": "ubuntu-latest", "integration_id": APP}]);
    for (course, action) in [(branch_first(), "open-pr"), (draft_first(), "mark-ready")] {
        let quay = Quay::new();
        quay.workflow(|workflow| {
            workflow.ruleset = Some(rule.clone());
            workflow.apps = vec![app(OTHER_APP)];
        });
        // The list of the pull requests shows the same checks as green.
        let found = answer("a1", &PASSED.to_vec(), &[app(OTHER_APP)]);
        let rollup = &found["data"]["repository"]["object"]["statusCheckRollup"];
        let nodes = rollup["contexts"]["nodes"].as_array().unwrap();
        let shown = fixtures::shown(nodes).await;
        assert_eq!(shown, Some(pr_list::Checks::Passing));
        let stopped = quay.go(&course).await;
        assert!(held(&stopped).contains("ubuntu-latest (app 123)"));
        assert!(!stopped.facts.contains_key(&Fact::Ci));
        assert!(quay.pulls().iter().all(|pull| pull.draft));

        let quay = Quay::new();
        quay.workflow(|workflow| {
            workflow.ruleset = Some(rule.clone());
            workflow.apps = vec![app(APP)];
        });
        *quay.proofs.without.lock().unwrap() = Some(Fact::Ci);
        let id = quay.begin(&course, "main", grant(&course)).await.start.id;
        assert!(held(&quay.drive(&id).await).contains("did not run"));
        *quay.proofs.without.lock().unwrap() = None;
        quay.workflow(|workflow| workflow.apps = vec![app(OTHER_APP)]);
        let mut voyage = quay.store.status(&id).unwrap();
        voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
        let action = catalog::find(action).unwrap();
        let refused = quay.publisher().launch(&voyage, action, None).await.outcome;
        assert!(
            matches!(&refused, Outcome::Held(why) if why.contains("ubuntu-latest (app 123)")),
            "{refused:?}"
        );
        assert!(quay.pulls().iter().all(|pull| pull.draft));
        let writes = quay.writes();
        let is_final = |call: &String| call.contains("pr ready") || !call.contains("--draft");
        assert!(!writes.iter().any(is_final), "{writes:?}");
    }
}

#[tokio::test]
async fn an_outage_is_not_a_result_and_stays_at_the_check() {
    let quay = Quay::new();
    quay.push();
    // The first three looks find no network.
    quay.programs.fake.github.lock().unwrap().outage = 3;
    let done = quay.check().await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert_eq!(done.attempts.len(), 1);

    // A longer one uses the budget of the navpoint.
    let quay = Quay::new();
    quay.push();
    quay.programs.fake.github.lock().unwrap().outage = usize::MAX;
    let mut alone = steps(&["check-ci"]);
    alone.navpoints[0].on_failure.trouble = Response::Retry { times: Some(1) };
    let mut inputs = inputs(&alone);
    inputs.insert(Fact::Bead, BEAD.into());
    inputs.insert(Fact::PushedCommit, quay.head());
    let start = Machine::new().start_with(&alone, inputs).unwrap();
    let runner = Runner::for_tests(quay.store.clone());
    let begun = runner.begin_real(&OPERATOR, "Alice".into(), start);
    let stopped = quay.drive(&begun.await.unwrap().start.id).await;
    assert_eq!(stopped.state, State::Decision);
    assert_eq!(stopped.question.as_ref().unwrap().cause, Cause::Exhausted);
    assert_eq!(stopped.attempts.len(), 2);
    let (kind, why) = failure(&stopped);
    assert_eq!(kind, FailureKind::Trouble);
    assert!(why.contains("error connecting"), "{why}");
}

/// The old commit gets green only after the correction is on the branch.
#[tokio::test]
async fn a_late_green_result_of_the_old_commit_does_not_advance_the_new_one() {
    let quay = Quay::new();
    let course = draft_first();
    let grant = Grant {
        update: true,
        ..grant(&course)
    };
    quay.workflow(|workflow| workflow.trigger = Trigger::PullRequest);
    quay.script(&[&[("ubuntu-latest", "IN_PROGRESS")]]);
    let id = quay.begin(&course, "main", grant).await.start.id;
    *quay.programs.stop.lock().unwrap() = Some("graphql");
    tokio::select! {
        done = quay.drive(&id) => panic!("{:?}", done.reason),
        () = quay.programs.stopped.notified() => {}
    }
    quay.add_worker(&id);
    let old = quay.head();
    let new = quay.commit("src/two.txt");
    quay.workflow(|w| w.runs[0].1 = [PASSED.to_vec()].into());
    let mut voyage = quay.store.status(&id).unwrap();
    voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
    let action = catalog::find("check-ci").unwrap();
    // The branch on the remote has the new commit, but the voyage the old one.
    quay.push();
    let stale = quay.watcher().launch(&voyage, action, None).await.outcome;
    assert!(why(stale).contains(&format!("not at the pushed commit {old}")));
    // The new commit has its own checks.
    quay.script(&[&[("ubuntu-latest", "QUEUED")]]);
    for fact in [Fact::Commit, Fact::PushedCommit] {
        voyage.progress.facts.insert(fact, new.clone());
    }
    voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
    let fresh = quay.watcher().launch(&voyage, action, None).await.outcome;
    assert!(
        matches!(&fresh, Outcome::Waiting(why) if why.contains(&new)),
        "{fresh:?}"
    );
    // A CI result of the old commit does not make the draft ready.
    let ready = again(&quay, &id, "mark-ready").await;
    assert!(!matches!(ready, Outcome::Passed(_)));
    assert!(quay.pulls()[0].draft);
}

#[tokio::test]
async fn a_push_during_the_look_rejects_the_green_result() {
    let quay = Quay::new();
    quay.push();
    let remote = quay.remote.clone();
    let main = git(&quay.root, &["rev-parse", "main"]);
    let move_away = move || {
        git(&remote, &["update-ref", "refs/heads/bead/x-1", &main]);
    };
    quay.programs.fake.github.lock().unwrap().at_checks = Some(Box::new(move_away));
    let stopped = quay.check().await;
    assert_eq!(stopped.state, State::Failed);
    assert!(failure(&stopped).1.contains("not at the pushed commit"));
    assert!(!stopped.facts.contains_key(&Fact::Ci));
}

#[tokio::test]
async fn an_interrupted_check_continues_with_the_same_operation() {
    let quay = Quay::new();
    quay.script(&[&[("ubuntu-latest", "QUEUED")], &PASSED]);
    let course = draft_first();
    let voyage = quay.begin(&course, "main", grant(&course)).await;
    let done = quay.crash(&voyage.start.id, "graphql").await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    // One attempt for each step, one pull request, and one record.
    assert_eq!(done.attempts.len(), 4);
    assert_eq!(quay.pulls().len(), 1);
    assert_eq!(quay.ci(&done.id).len(), 1);
    // The driver stops after `gh` marked the pull request.
    let quay = Quay::new();
    let voyage = quay.begin(&course, "main", grant(&course)).await;
    let done = quay.crash(&voyage.start.id, "pr ready").await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert!(!quay.pulls()[0].draft);
    assert_eq!(quay.writes().len(), 2);
}

/// Each change comes after the check passed and before the pull request is
/// ready.
#[tokio::test]
async fn mark_ready_compares_the_ci_and_the_pull_request_again() {
    type Change = fn(&Quay);
    let cases: [(Change, &str); 5] = [
        (
            |quay| quay.workflow(|w| w.runs[0].1 = [vec![("ubuntu-latest", "FAILURE")]].into()),
            "failed now",
        ),
        (
            |quay| quay.workflow(|w| w.runs[0].1 = [vec![("ubuntu-latest", "QUEUED")]].into()),
            "ubuntu-latest (queued)",
        ),
        (
            |quay| {
                quay.programs.fake.github.lock().unwrap().pulls[0]
                    .body
                    .push('!');
            },
            "somebody changed",
        ),
        (
            |quay| {
                quay.programs.fake.github.lock().unwrap().pulls[0].state = "CLOSED";
            },
            "closed or merged",
        ),
        (
            |quay| {
                let main = git(&quay.root, &["rev-parse", "main"]);
                git(&quay.remote, &["update-ref", "refs/heads/bead/x-1", &main]);
            },
            "to show the commit",
        ),
    ];
    for (change, text) in cases {
        let quay = Quay::new();
        let course = draft_first();
        let id = quay.begin(&course, "main", grant(&course)).await.start.id;
        *quay.proofs.without.lock().unwrap() = Some(Fact::Ci);
        assert!(held(&quay.drive(&id).await).contains("did not run"));
        assert!(quay.pulls()[0].draft);
        *quay.proofs.without.lock().unwrap() = None;
        change(&quay);
        let mut voyage = quay.store.status(&id).unwrap();
        voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
        let action = catalog::find("mark-ready").unwrap();
        let report = quay.publisher().launch(&voyage, action, None).await;
        match report.outcome {
            Outcome::Held(why) | Outcome::Waiting(why) => assert!(why.contains(text), "{why}"),
            other => panic!("{text}: {other:?}"),
        }
        assert!(quay.pulls()[0].draft, "{text}");
        let writes = quay.writes();
        assert!(
            !writes.iter().any(|call| call.contains("pr ready")),
            "{text}"
        );
    }
}

#[tokio::test]
async fn mark_ready_alone_uses_the_draft_of_another_voyage() {
    let quay = Quay::new();
    let drafted = quay.go(&push_then_draft()).await;
    let url = drafted.facts[&Fact::DraftPullRequest].clone();
    let course = alone("mark-ready");
    let begin = async |url: &str| {
        let mut inputs = quay.start(&course, "main").inputs().clone();
        inputs.insert(Fact::DraftPullRequest, url.to_owned());
        let start = Machine::new().start_with(&course, inputs).unwrap();
        let (config, values, grant) = (PromoteConfig::default(), values(), grant(&course));
        let made = permit(&quay.programs, &quay.root, &config, &start, &values, grant).await;
        let runner = Runner::for_tests(quay.store.clone());
        let begun = runner.begin_permitted(&OPERATOR, "Alice".into(), start, made.unwrap());
        quay.drive(&begun.await.unwrap().start.id).await
    };
    let done = begin(&url).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert!(quay.pulls().len() == 1 && !quay.pulls()[0].draft);
    // The record of no voyage has this pull request.
    let other = begin("https://github.test/acme/app/pull/9").await;
    assert!(held(&other).contains("did not open"));
}
