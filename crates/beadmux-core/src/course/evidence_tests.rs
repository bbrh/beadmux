//! A voyage from the work to the pull request: the real verifier gives the
//! evidence to the real publisher. The sessions, `gh` and the remote are fake.

use super::*;
use crate::course::publish::{Grant, Permission, permit};
use crate::delegate::deliver::publish::fake::{FakePull, Trigger, script};
use crate::promote::{PromoteConfig, StartValues};

const URL: &str = "git@github.test:acme/app.git";
const LOCAL: [&str; 3] = ["implement", "verify-completeness", "run-tests"];

/// What a test changes. It has no reference to the port, so the fake GitHub can
/// also do it between the checks of the publisher.
#[derive(Clone)]
struct World {
    repo: PathBuf,
    panel: Panel,
    board: Board,
    store: CourseStore,
    id: String,
}

impl World {
    fn dir(&self) -> PathBuf {
        self.store.voyage_dir(&self.id).unwrap()
    }

    fn replan(&self, change: impl FnOnce(&mut Course)) {
        let voyage = self.store.status(&self.id).unwrap();
        let changed = replanned(&voyage, change);
        self.store.save(&changed.progress).unwrap();
    }
}

/// `port` with a local remote that has `main`.
async fn quay(turns: &[Turn]) -> Port {
    let port = port(turns).await;
    let repo = &port.harbor.crew.repo;
    let place = repo.parent().unwrap();
    let remote = place.join("remotes/acme/app.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    let remotes = place.join("remotes");
    let serve = format!(
        "for last; do :; done\ncd '{}' && exec sh -c \"$last\"\n",
        remotes.display()
    );
    script(&place.join("ssh"), &serve);
    let hooks = repo.join(".git/hooks");
    std::fs::remove_dir_all(&hooks).ok();
    std::fs::create_dir(&hooks).unwrap();
    git(repo, &["config", "core.hooksPath", ".git/hooks"]);
    git(repo, &["config", "remote.origin.url", URL]);
    git(repo, &["push", "-q", remote.to_str().unwrap(), "main:main"]);
    port
}

fn with_target(actions: &[&str]) -> Course {
    let mut course = course(Fact::Bead, actions);
    course.starts_with.insert(Fact::Target);
    course
}

fn then(more: &[&'static str]) -> Course {
    with_target(&[&LOCAL[..], more].concat())
}

impl Port {
    async fn begin_permitted(&mut self, course: &Course, inputs: StartInputs) -> Permission {
        let checked = Machine::new().start_with(course, inputs).unwrap();
        let grant = Grant {
            remote: "origin".into(),
            any_path: true,
            draft: course.navpoints.iter().any(|n| n.id == "open-draft-pr"),
            update: true,
            accept_commits: course.starts_with.contains(&Fact::Commit)
                || course.starts_with.contains(&Fact::PushedCommit),
            ..Grant::default()
        };
        let (config, values) = (PromoteConfig::default(), StartValues::default());
        let repo = &self.harbor.crew.repo;
        let permission = permit(&self.programs, repo, &config, &checked, &values, grant).await;
        let permission = permission.unwrap();
        let runner = Runner::for_tests(self.harbor.store.clone());
        let by = "Alice".to_owned();
        let begun = runner.begin_permitted(&OPERATOR, by, checked, permission.clone());
        self.harbor.id = begun.await.unwrap().start.id;
        permission
    }

    fn world(&self) -> World {
        World {
            repo: self.harbor.crew.repo.clone(),
            panel: self.panel.clone(),
            board: self.board.clone(),
            store: self.harbor.store.clone(),
            id: self.harbor.id.clone(),
        }
    }

    fn voyage(&self) -> Voyage {
        self.harbor.store.status(&self.harbor.id).unwrap()
    }

    fn remote_head(&self) -> String {
        let remote = self.harbor.crew.repo.with_file_name("remotes");
        let name = format!("refs/heads/{BRANCH}");
        let args = ["for-each-ref", "--format=%(objectname)", &name];
        git(&remote.join("acme/app.git"), &args)
    }

    fn pulls(&self) -> Vec<FakePull> {
        self.programs.github.lock().unwrap().pulls.clone()
    }

    fn is_local(&self) -> bool {
        self.remote_head().is_empty() && self.pulls().is_empty()
    }

    /// One action on `voyage` as a new operation.
    async fn publish(&self, mut voyage: Voyage, action: &str) -> Outcome {
        voyage.progress.outstanding = Some(Uuid::new_v4());
        let action = ACTIONS.iter().find(|own| own.id == action).unwrap();
        self.publisher().launch(&voyage, action, None).await.outcome
    }

    async fn pause(&self) {
        let runner = Runner::for_tests(self.harbor.store.clone());
        let paused = runner.pause(&OPERATOR, &self.harbor.id, "Alice".into(), None);
        paused.await.unwrap();
        assert_eq!(self.drive().await.state, State::Paused);
    }

    fn check(&self, course: &Course) -> Result<crate::course::plan::CheckedPlan> {
        let machine = Machine::new();
        let env = Environment {
            agents: &machine.agents,
            config: &machine.config,
            project_root: Path::new("/app"),
        };
        self.voyage().check_plan(course, &env)
    }

    async fn revise(&self, plan: crate::course::plan::CheckedPlan) -> Result<Voyage> {
        let runner = Runner::for_tests(self.harbor.store.clone());
        let id = &self.harbor.id;
        let revised = runner.revise(&OPERATOR, id, plan, Vec::new(), "Alice".into());
        revised.await
    }

    async fn resume(&self) -> Result<Progress> {
        let runner = Runner::for_tests(self.harbor.store.clone());
        runner.resume(&OPERATOR, &self.harbor.id, None).await?;
        self.try_drive().await
    }
}

fn bead_and_target() -> StartInputs {
    [
        (Fact::Bead, BEAD.to_owned()),
        (Fact::Target, "main".to_owned()),
    ]
    .into()
}

fn why(outcome: Outcome) -> String {
    match outcome {
        Outcome::Held(why) => why,
        Outcome::Passed(_) => panic!("it published"),
        other => panic!("{other:?}"),
    }
}

/// A voyage with all evidence. Only the evaluator holds its push.
async fn ready_to_push() -> Port {
    let mut port = quay(&[Turn::Finish("one.txt")]).await;
    port.board.0.lock().unwrap().promote.evaluator.enabled = true;
    port.begin_permitted(&then(&["push-branch"]), bead_and_target())
        .await;
    assert!(held(&port.drive().await).contains("cannot ask the evaluator"));
    assert!(port.is_local());
    assert!(port.programs.github.lock().unwrap().calls.is_empty());
    port.board.0.lock().unwrap().promote.evaluator.enabled = false;
    port
}

#[tokio::test]
async fn one_voyage_goes_from_the_work_to_a_draft_with_its_own_evidence() {
    let mut port = quay(&[Turn::Finish("one.txt")]).await;
    let course = then(&["push-branch", "open-draft-pr"]);
    port.begin_permitted(&course, bead_and_target()).await;
    let done = port.drive().await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert_eq!(port.remote_head(), port.harbor.head());
    let pulls = port.pulls();
    assert!(pulls.len() == 1 && pulls[0].draft && pulls[0].base == "main");
    let body = &pulls[0].body;
    for part in ["2 acceptance criteria met", "test passed", "no result yet"] {
        assert!(body.contains(part), "{part}: {body}");
    }
    // Neither the report of a session nor the output of a check goes out.
    assert!(!body.contains(SECRET) && !body.contains("FAILED") && !body.contains("examiner"));
    assert_eq!(port.tracker.comments.lock().unwrap().len(), 1);

    // The evidence is good, but the pull request is not the one of the voyage.
    port.programs.github.lock().unwrap().pulls[0].body = "Mine".into();
    let before = port.pulls();
    let again = port.publish(port.voyage(), "open-draft-pr").await;
    assert!(why(again).contains("did not open"));
    assert_eq!(port.pulls(), before);
}

/// Each change happens before the action, and between its two rounds of checks.
#[tokio::test]
async fn a_change_after_the_evidence_stops_each_effect() {
    type Change = fn(&World);
    let cases: [(Change, &str, &str); 11] = [
        (
            |w| add_work(&w.repo, "later.txt"),
            "not at the commit",
            "not at the commit",
        ),
        (
            |w| {
                let mut changed = the_bead();
                changed.status = BeadStatus::Closed;
                changed.acceptance_criteria = Some("- Another thing".into());
                w.panel.crew.beads.set_beads(vec![changed]);
            },
            "the bead x-1 changed",
            "the bead x-1 changed",
        ),
        (
            |w| w.panel.act(Event::EditChecks),
            "configuration of the checks",
            "configuration of the checks",
        ),
        (
            |w| {
                git(&w.repo, &["merge", "-q", "--ff-only", BRANCH]);
            },
            "the base of the change",
            "the base of the change",
        ),
        (
            |w| w.replan(|c| c.navpoints[1].def.settings.instructions = Some("New".into())),
            "settings of the navpoint verify-completeness",
            "the steps of the voyage changed",
        ),
        (
            |w| w.replan(|c| c.navpoints[2].def.settings.checks = vec!["test".into()]),
            "settings of the navpoint run-tests",
            "the steps of the voyage changed",
        ),
        (
            |w| {
                w.replan(|c| {
                    c.navpoints.pop();
                });
            },
            "no step push-branch now",
            "the steps of the voyage changed",
        ),
        (
            |w| std::fs::remove_file(w.dir().join("evidence.json")).unwrap(),
            "it has no record",
            "it has no record",
        ),
        (
            |w| std::fs::remove_file(w.dir().join("permission.json")).unwrap(),
            "stays local",
            "stays local",
        ),
        (
            |w| {
                let url = "git@github.test:acme/other.git";
                git(&w.repo, &["config", "remote.origin.url", url]);
            },
            "acme/other",
            "acme/other",
        ),
        (
            |w| w.board.0.lock().unwrap().promote.evaluator.enabled = true,
            "cannot ask the evaluator",
            "cannot ask the evaluator",
        ),
    ];
    for (change, early, late) in cases {
        let port = ready_to_push().await;
        change(&port.world());
        let found = why(port.publish(port.voyage(), "push-branch").await);
        assert!(found.contains(early), "{early}: {found}");
        assert!(port.is_local(), "{early}");

        let port = ready_to_push().await;
        let world = port.world();
        let run = move || change(&world);
        port.programs.github.lock().unwrap().at_list = Some(Box::new(run));
        let found = why(port.publish(port.voyage(), "push-branch").await);
        assert!(found.contains(late), "{late}: {found}");
        assert!(port.is_local(), "{late}");
        let record = port.harbor.store.publication(&port.harbor.id).unwrap();
        assert!(record.unwrap().intents.is_empty(), "{late}");
    }
}

#[tokio::test]
async fn a_value_without_its_evidence_does_not_publish() {
    let port = ready_to_push().await;
    let good = port.voyage();
    let tests = good.progress.facts[&Fact::Tests].clone();
    let cases = [
        (Fact::Completeness, None, "does not have"),
        (Fact::Tests, None, "does not have"),
        (Fact::Commit, None, "has no commit"),
        (Fact::Tests, Some("report/1".into()), "not a reference"),
        (Fact::Completeness, Some(tests), "another bead, commit"),
        (Fact::Bead, Some("x-2".into()), "bead/x-2"),
        (Fact::Target, Some("other".into()), "only the target main"),
    ];
    for (fact, value, text) in cases {
        let mut voyage = good.clone();
        let facts = &mut voyage.progress.facts;
        match value {
            Some(value) => facts.insert(fact, value),
            None => facts.remove(&fact),
        };
        let found = why(port.publish(voyage, "push-branch").await);
        assert!(found.contains(text), "{text}: {found}");
        assert!(port.is_local(), "{text}");
    }
    // The review is not a pass any more.
    let file = port.world().dir().join("evidence.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let failed = text.replace("\"met\"", "\"missing\"");
    assert_ne!(failed, text);
    std::fs::write(&file, failed).unwrap();
    let found = why(port.publish(good.clone(), "push-branch").await);
    assert!(found.contains("not a pass"), "{found}");
    assert!(port.is_local());
    // Without a change, the same action publishes.
    std::fs::write(&file, text).unwrap();
    let pushed = port.publish(good, "push-branch").await;
    assert!(matches!(pushed, Outcome::Passed(_)), "{pushed:?}");
    assert_eq!(port.remote_head(), port.harbor.head());
}

#[tokio::test]
async fn an_action_alone_uses_the_evidence_of_a_local_voyage_and_needs_the_ci() {
    let mut port = quay(&[Turn::Finish("one.txt")]).await;
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let local = port.drive().await;
    assert_eq!(local.state, State::Completed);
    assert!(port.is_local());
    let alone = |action: &str, commit: Fact| {
        let mut inputs = bead_and_target();
        for fact in [Fact::Completeness, Fact::Tests] {
            inputs.insert(fact, local.facts[&fact].clone());
        }
        inputs.insert(commit, local.facts[&Fact::Commit].clone());
        (Course::standalone(NavpointDef::plain(action)), inputs)
    };
    let (push, inputs) = alone("push-branch", Fact::Commit);
    port.begin_permitted(&push, inputs).await;
    let pushed = port.drive().await;
    assert_eq!(pushed.state, State::Completed, "{:?}", pushed.reason);
    assert_eq!(port.remote_head(), port.harbor.head());

    // The value alone proves no CI result, so it opens nothing.
    let (open, mut inputs) = alone("open-pr", Fact::PushedCommit);
    inputs.insert(Fact::Ci, "run/1".into());
    port.begin_permitted(&open, inputs).await;
    assert!(held(&port.drive().await).contains("not a reference"));
    assert!(port.pulls().is_empty());
}

#[tokio::test]
async fn a_changed_plan_keeps_the_permission_and_never_gets_more() {
    let mut port = quay(&[Turn::Finish("one.txt")]).await;
    let given = port
        .begin_permitted(&then(&["push-branch"]), bead_and_target())
        .await;
    port.pause().await;
    let course = port.voyage().course().clone();
    let more = |course: &Course, action: &str| {
        let mut more = course.clone();
        more.insert(usize::MAX, NavpointDef::plain(action), FailureRules::stop());
        more
    };
    // The operator did not permit a pull request at the start.
    let refused = port.check(&more(&course, "open-draft-pr"));
    assert!(matches!(refused, Err(CourseError::NotPermitted)));
    // Another review of the same publication is possible.
    let mut changed = course.clone();
    changed.navpoints[1].def.settings.instructions = Some("Count the rows".into());
    let plan = port.check(&changed).unwrap();
    // The permission goes away between the check and the change.
    let file = port.world().dir().join("permission.json");
    let text = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let revised = port.revise(plan.clone()).await;
    assert!(matches!(revised, Err(CourseError::NotPermitted)));
    assert_eq!(port.voyage().course(), &course);
    std::fs::write(&file, text).unwrap();
    port.revise(plan).await.unwrap();
    let done = port.resume().await.unwrap();
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    port.panel
        .set(|room| assert!(room.prompts[0].contains("Count the rows")));
    assert_eq!(port.remote_head(), port.harbor.head());
    let kept = port.harbor.store.permission(&done.id).unwrap().unwrap();
    assert_eq!(kept.actions, given.actions);
}

#[tokio::test]
async fn a_plan_or_a_history_with_a_publication_gives_no_permission() {
    // A local voyage does not get a push.
    let mut port = quay(&[Turn::Finish("one.txt")]).await;
    port.begin(&OPERATOR, &with_target(&LOCAL)).await.unwrap();
    port.pause().await;
    let mut course = port.voyage().course().clone();
    let push = NavpointDef::plain("push-branch");
    course.insert(usize::MAX, push, FailureRules::stop());
    let refused = port.check(&course);
    assert!(matches!(refused, Err(CourseError::NotPermitted)));
    // The record itself has the push, as after a copy of another voyage.
    port.world().replan(|own| *own = course);
    let resumed = port.resume().await;
    assert!(matches!(resumed, Err(CourseError::NotPermitted)));
    assert!(port.harbor.launches().is_empty() && port.is_local());

    // With a permission for the push, the record has one more action.
    let mut port = quay(&[Turn::Finish("one.txt")]).await;
    port.begin_permitted(&then(&["push-branch"]), bead_and_target())
        .await;
    port.pause().await;
    port.world().replan(|own| {
        let draft = NavpointDef::plain("open-draft-pr");
        own.insert(usize::MAX, draft, FailureRules::stop());
    });
    let resumed = port.resume().await;
    assert!(matches!(resumed, Err(CourseError::Permission(_))));
    assert!(port.harbor.launches().is_empty() && port.is_local());
}

/// The complete course of a project whose CI runs only for pull requests. The
/// CI fails, the same worker corrects the work, and the same draft gets ready.
#[tokio::test]
async fn a_failed_job_goes_back_to_the_worker_and_the_same_draft_gets_ready() {
    let mut port = quay(&[Turn::Finish("one.txt"), Turn::Finish("two.txt")]).await;
    {
        let workflow = &mut port.programs.github.lock().unwrap().workflow;
        workflow.trigger = Trigger::PullRequest;
        workflow.scripts = [
            vec![vec![
                ("ubuntu-latest", "FAILURE"),
                ("macos-latest", "SUCCESS"),
            ]],
            vec![
                vec![("ubuntu-latest", "QUEUED")],
                vec![("ubuntu-latest", "SUCCESS"), ("macos-latest", "SUCCESS")],
            ],
        ]
        .into();
    }
    port.begin_permitted(&examples::draft_pr_before_ci(), bead_and_target())
        .await;
    let done = port.drive().await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    let local = ["implement", "verify-completeness", "run-tests"];
    let remote = ["push-branch", "open-draft-pr", "check-ci"];
    let round = [&local[..], &remote[..]].concat();
    let expected = [&["read-bead"], &round[..], &round[..], &["mark-ready"]].concat();
    assert_eq!(steps(&done), expected);

    // The same worker got the evidence of the CI.
    let texts = port.harbor.texts();
    let correction = texts.last().unwrap();
    for part in ["check-ci (attempt 1)", "ubuntu-latest", "rows_1 ... FAILED"] {
        assert!(correction.contains(part), "{part}: {correction}");
    }
    // One branch, one pull request, and evidence for the last commit.
    let pulls = port.pulls();
    assert!(pulls.len() == 1 && !pulls[0].draft);
    assert_eq!(port.remote_head(), port.harbor.head());
    // The merge stays with the operator.
    let next = port.harbor.store.status(&done.id).unwrap().status().next;
    assert!(next.starts_with("merge https://"), "{next}");
    let entries = port.harbor.store.ci(&done.id).unwrap().entries;
    let commits: Vec<&str> = entries.iter().map(|entry| entry.commit.as_str()).collect();
    let pushed = done
        .attempts
        .iter()
        .filter_map(|attempt| match &attempt.outcome {
            Some(Outcome::Passed(values)) => values.get(&Fact::PushedCommit),
            _ => None,
        });
    assert_eq!(commits, pushed.collect::<Vec<_>>());
    assert_eq!(commits[1], port.harbor.head());
}

/// The CI fails each time, so the budget of the course ends the corrections.
#[tokio::test]
async fn an_empty_budget_of_corrections_asks() {
    let turns = ["one.txt", "two.txt", "three.txt"].map(Turn::Finish);
    let mut port = quay(&turns).await;
    let failed = vec![vec![("ubuntu-latest", "FAILURE")]];
    port.programs.github.lock().unwrap().workflow.scripts = vec![failed; 3].into();
    let mut course = examples::ci_before_pr();
    let ci = course.navpoints.iter_mut().find(|n| n.id == "check-ci");
    ci.unwrap().on_failure.defect = Response::ReturnTo {
        navpoint: "implement".into(),
        times: Some(2),
    };
    port.begin_permitted(&course, bead_and_target()).await;
    let stopped = port.drive().await;
    assert_eq!(stopped.state, State::Decision, "{:?}", stopped.reason);
    let question = stopped.question.as_ref().unwrap();
    assert_eq!(question.cause, Cause::Exhausted);
    assert!(question.text.contains("budget exhausted: the CI failed"));
    let count = |id: &str| steps(&stopped).iter().filter(|step| **step == id).count();
    assert_eq!((count("implement"), count("check-ci")), (3, 3));
    assert!(port.pulls().is_empty());
}
