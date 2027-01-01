//! Push branch and Open PR with a real git repository, a local bare remote behind
//! a fake `ssh` program and a fake `gh`. No test uses the network.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use beadmux_beads::{BeadId, BeadStatus};
use tokio::sync::Notify;

use super::*;
use crate::course::ci::Watcher;
use crate::course::dispatch::Adapters;
use crate::course::intake::Secrets;
use crate::course::publish::{
    Claim, Evidence, Files, Grant, HostRules, Permission, Proof, Proven, Publisher, Rules, permit,
};
use crate::course::question::{Cause, Revision};
use crate::course::runner::{Actions, Observed, Outcome, Progress, Report, Runner, State, Voyage};
use crate::course::worker::WorkerRecord;
use crate::decisions::memory::MemoryBackend;
use crate::delegate::deliver::publish::fake::{Fake, FakePull, git, script};
use crate::expected::SessionPaths;
use crate::promote::{PromoteConfig, SessionPromotion, Stage, StartValues, Via};
use crate::pull_request::{self, Call, Finished, PullRequestError};
use crate::slots::StartSlot;

const URL: &str = "git@github.test:acme/app.git";
const BEAD: &str = "x-1";
const BRANCH: &str = "bead/x-1";

/// The fake programs. A call with the word `stop` does its work, and then the
/// driver never gets the answer.
struct Programs {
    fake: Fake,
    stop: Mutex<Option<&'static str>>,
    stopped: Notify,
    /// When this file exists, somebody edits the pull request before the next
    /// call of `gh`.
    edit: Mutex<Option<PathBuf>>,
}

impl pull_request::Runner for Programs {
    async fn run(&self, call: &Call) -> std::result::Result<Finished, PullRequestError> {
        let is_edit = self.edit.lock().unwrap().take_if(|file| file.exists());
        if is_edit.is_some() {
            let pulls = &mut self.fake.github.lock().unwrap().pulls;
            pulls[0].body.push_str("By hand");
        }
        let done = self.fake.run(call).await;
        let line = call.shown();
        let is_stop = self
            .stop
            .lock()
            .unwrap()
            .take_if(|word| line.contains(*word));
        if is_stop.is_some() {
            self.stopped.notify_one();
            std::future::pending::<()>().await;
        }
        done
    }
}

type Late = Box<dyn FnOnce() + Send>;

/// Evidence for one commit and its base.
#[derive(Clone, Default)]
struct Proofs {
    valid: Arc<Mutex<Option<(String, String)>>>,
    without: Arc<Mutex<Option<Fact>>>,
    asked: Arc<Mutex<Vec<Vec<Fact>>>>,
    /// Runs one time, at the second question.
    late: Arc<Mutex<Option<Late>>>,
    /// Runs one time, at the first question.
    first: Arc<Mutex<Option<Late>>>,
}

impl Evidence for Proofs {
    async fn check(&self, claim: Claim<'_>) -> Proof {
        assert_eq!((claim.bead, claim.branch), (BEAD, BRANCH));
        if let Some(run) = self.first.lock().unwrap().take() {
            run();
        }
        let mut asked = self.asked.lock().unwrap();
        asked.push(claim.facts.to_vec());
        if asked.len() == 2
            && let Some(run) = self.late.lock().unwrap().take()
        {
            run();
        }
        let valid = self.valid.lock().unwrap().clone();
        let Some((_, base)) = valid.filter(|(commit, _)| commit == claim.commit) else {
            return Proof::Missing("it is for another commit".into());
        };
        let without = *self.without.lock().unwrap();
        if without.is_some_and(|fact| claim.facts.contains(&fact)) {
            return Proof::Missing("a required check did not run".into());
        }
        let passed = |fact: &Fact| (*fact, "passed for @octocat".to_owned());
        Proof::Valid(Proven {
            base,
            summaries: claim.facts.iter().map(passed).collect(),
        })
    }
}

/// The rules of the project. An error is a file that nobody can read.
#[derive(Clone)]
struct Shared(Arc<Mutex<std::result::Result<Rules, String>>>);

impl HostRules for Shared {
    async fn rules(&self, bead: &BeadId) -> std::result::Result<Rules, String> {
        assert_eq!(bead.as_str(), BEAD);
        self.0.lock().unwrap().clone()
    }
}

/// The other adapters. A voyage that only publishes never asks them.
struct Nobody;

impl Actions for Nobody {
    async fn launch(&mut self, _: &Voyage, _: &Action, _: Option<StartSlot>) -> Report {
        unreachable!()
    }

    async fn poll(&mut self, _: &Voyage, _: &Action) -> Report {
        unreachable!()
    }

    async fn observe(&mut self, _: &Voyage, _: &Action) -> Observed {
        unreachable!()
    }

    async fn revision(&mut self, _: &Voyage) -> std::result::Result<Revision, String> {
        unreachable!()
    }
}

struct Quay {
    dir: tempfile::TempDir,
    root: PathBuf,
    /// The worktree of the bead.
    tree: PathBuf,
    remote: PathBuf,
    store: CourseStore,
    beads: MemoryBackend,
    programs: Programs,
    proofs: Proofs,
    rules: Shared,
}

impl Quay {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (root, remote) = (base.join("project"), base.join("remotes/acme/app.git"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare", "-b", "main"]);
        git(&root, &["init", "-q", "-b", "main"]);
        let ssh = base.join("ssh");
        let place = base.display();
        script(
            &ssh,
            &format!("for last; do :; done\ncd '{place}/remotes' && exec sh -c \"$last\"\n"),
        );
        for (key, value) in [
            ("user.name", "test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", ".git/hooks"),
            ("remote.origin.url", URL),
        ] {
            git(&root, &["config", key, value]);
        }
        let hooks = root.join(".git/hooks");
        std::fs::remove_dir_all(&hooks).ok();
        std::fs::create_dir(&hooks).unwrap();
        git(&root, &["commit", "-q", "--allow-empty", "-m", "start"]);
        let path = remote.to_str().unwrap();
        git(
            &root,
            &["push", "-q", path, "main:main", "main:development"],
        );
        let tree = base.join("tree");
        let place = tree.to_str().unwrap();
        git(
            &root,
            &["worktree", "add", "-q", "-b", BRANCH, place, "main"],
        );
        let beads = MemoryBackend::new();
        let id = beads.add_task(BEAD, "Add the export for @octocat");
        beads.change(&id, |meta| meta.bead.status = BeadStatus::Closed);
        let quay = Self {
            store: store(&dir, "app"),
            programs: Programs {
                fake: Fake::new(ssh, remote.clone()),
                stop: Mutex::default(),
                stopped: Notify::new(),
                edit: Mutex::default(),
            },
            dir,
            root,
            tree,
            remote,
            beads,
            proofs: Proofs::default(),
            rules: Shared(Arc::new(Mutex::new(Ok(Rules::default())))),
        };
        quay.commit("src/one.txt");
        quay
    }

    /// Commits on the branch. The evidence is then for this commit.
    fn commit(&self, file: &str) -> String {
        let path = self.tree.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file).unwrap();
        git(&self.tree, &["add", file]);
        git(
            &self.tree,
            &["commit", "-q", "-m", &format!("Add {file}, fixes #1")],
        );
        self.prove();
        self.head()
    }

    fn prove(&self) {
        let base = git(&self.root, &["merge-base", "main", BRANCH]);
        *self.proofs.valid.lock().unwrap() = Some((self.head(), base));
    }

    fn head(&self) -> String {
        git(&self.root, &["rev-parse", BRANCH])
    }

    fn remote_head(&self, branch: &str) -> String {
        let name = format!("refs/heads/{branch}");
        git(
            &self.remote,
            &["for-each-ref", "--format=%(objectname)", &name],
        )
    }

    fn pulls(&self) -> Vec<FakePull> {
        self.programs.fake.github.lock().unwrap().pulls.clone()
    }

    fn calls(&self) -> usize {
        self.programs.fake.github.lock().unwrap().calls.len()
    }

    fn start(&self, course: &Course, target: &str) -> CheckedStart {
        let mut inputs = inputs(course);
        inputs.insert(Fact::Bead, BEAD.into());
        inputs.insert(Fact::Target, target.into());
        for fact in [Fact::Commit, Fact::PushedCommit] {
            if let Some(commit) = inputs.get_mut(&fact) {
                *commit = self.head();
            }
        }
        Machine::new().start_with(course, inputs).unwrap()
    }

    async fn permit(&self, course: &Course, target: &str, grant: Grant) -> Result<Permission> {
        let start = self.start(course, target);
        let (config, values) = (PromoteConfig::default(), values());
        permit(&self.programs, &self.root, &config, &start, &values, grant).await
    }

    async fn begin(&self, course: &Course, target: &str, grant: Grant) -> Voyage {
        let permission = self.permit(course, target, grant).await.unwrap();
        let start = self.start(course, target);
        let runner = Runner::for_tests(self.store.clone());
        let begun = runner.begin_permitted(&OPERATOR, "Alice".into(), start, permission);
        begun.await.unwrap()
    }

    /// The voyage has a worker that started at `main`, so its later commits
    /// have a known bead.
    fn add_worker(&self, id: &str) {
        let record = WorkerRecord {
            version: 1,
            branch: Some(BRANCH.into()),
            start_commit: Some(git(&self.root, &["rev-parse", "main"])),
            ..WorkerRecord::default()
        };
        self.store.save_worker(id, &record).unwrap();
    }

    /// The adapter of a new process.
    fn publisher(&self) -> Publisher<'_, Programs, MemoryBackend, Proofs, Shared> {
        let (root, proofs) = (self.root.clone(), self.proofs.clone());
        Publisher::new(
            self.store.clone(),
            root,
            &self.programs,
            &self.beads,
            proofs,
            self.rules.clone(),
        )
        .without_waits()
    }

    fn watcher(&self) -> Watcher<'_, Programs> {
        let secrets = [("LINEAR_API_KEY".to_owned(), "rows_2 ... ".to_owned())];
        let secrets = Secrets::new(secrets.into_iter());
        Watcher::new(
            self.store.clone(),
            self.root.clone(),
            &self.programs,
            secrets,
        )
    }

    async fn drive(&self, id: &str) -> Progress {
        let runner = Runner::for_tests(self.store.clone());
        let mut adapters = Adapters {
            intake: Nobody,
            worker: Nobody,
            verifier: Nobody,
            watcher: self.watcher().without_waits(),
            publisher: self.publisher(),
        };
        let driven = runner.drive(&OPERATOR, id, &mut adapters).await;
        driven.unwrap().progress
    }

    async fn go(&self, course: &Course) -> Progress {
        let voyage = self.begin(course, "main", grant(course)).await;
        self.drive(&voyage.start.id).await
    }

    /// The driver stops just after the call with `word`, and a new one resumes.
    async fn crash(&self, id: &str, word: &'static str) -> Progress {
        *self.programs.stop.lock().unwrap() = Some(word);
        tokio::select! {
            done = self.drive(id) => panic!("no crash at {word}: {:?}", done.reason),
            () = self.programs.stopped.notified() => {}
        }
        let runner = Runner::for_tests(self.store.clone());
        let woken = runner.resume(&OPERATOR, id, None).await.unwrap();
        assert!(woken.needs_driver);
        self.drive(id).await
    }

    /// Nothing of the work is on the remote.
    fn is_local(&self) -> bool {
        self.remote_head(BRANCH).is_empty() && self.pulls().is_empty()
    }
}

fn values() -> StartValues {
    StartValues {
        promotion: None,
        paths: Some(SessionPaths::new(vec!["src".into()])),
    }
}

fn grant(course: &Course) -> Grant {
    let drafts = course.navpoints.iter().any(|n| n.id == "open-draft-pr");
    Grant {
        remote: "origin".into(),
        draft: drafts,
        accept_commits: true,
        ..Grant::default()
    }
}

fn alone(action: &str) -> Course {
    Course::standalone(NavpointDef::plain(action))
}

fn push_then_draft() -> Course {
    let mut course = Course::new("Push then draft", []);
    for action in ["push-branch", "open-draft-pr"] {
        let at = course.navpoints.len();
        course.insert(at, NavpointDef::plain(action), FailureRules::default());
    }
    course.fit_inputs();
    course
}

fn held(progress: &Progress) -> String {
    assert_eq!(progress.state, State::Decision, "{:?}", progress.reason);
    let question = progress.question.as_ref().unwrap();
    assert_eq!(question.cause, Cause::Held);
    question.text.clone()
}

#[tokio::test]
async fn a_permitted_push_and_a_draft_publish_one_commit_and_one_pull_request() {
    let quay = Quay::new();
    let main = quay.remote_head("main");
    let done = quay.go(&push_then_draft()).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert_eq!(quay.remote_head(BRANCH), quay.head());
    assert_eq!(quay.remote_head("main"), main);
    let pulls = quay.pulls();
    assert_eq!(pulls.len(), 1);
    let pull = &pulls[0];
    assert!(pull.draft && pull.base == "main" && pull.head == BRANCH);
    // The text names the change, the bead and the checks, and calls nobody.
    assert!(pull.title.starts_with("Add the export for"));
    for part in [
        "`x-1`",
        "Add src/one.txt",
        "Completeness",
        "Tests",
        "no result yet",
    ] {
        assert!(pull.body.contains(part), "{part}: {}", pull.body);
    }
    assert!(!pull.body.contains("@octocat") && !pull.body.contains("#1"));
    assert_eq!(done.facts[&Fact::PushedCommit], quay.head());
    let url = &done.facts[&Fact::DraftPullRequest];
    let record = quay.store.publication(&done.id).unwrap().unwrap();
    assert_eq!(&record.pull_request.unwrap().url, url);
    assert_eq!(record.pushed, Some(quay.head()));
    let comments = quay.beads.comment_texts(&BeadId::new(BEAD));
    assert_eq!(comments, [format!("PR: {url}")]);
    let permission = quay.store.permission(&done.id).unwrap().unwrap();
    assert_eq!(permission.by, "Alice");
    assert_eq!(permission.files, Files::Only(vec!["src".into()]));
}

#[tokio::test]
async fn a_push_and_a_pull_request_are_separate_actions() {
    let quay = Quay::new();
    // Without the branch on the remote, there is no pull request.
    assert!(held(&quay.go(&alone("open-pr")).await).contains("at no commit"));
    assert!(quay.is_local());
    let quay = Quay::new();
    assert_eq!(quay.go(&alone("push-branch")).await.state, State::Completed);
    assert_eq!(quay.remote_head(BRANCH), quay.head());
    assert!(quay.pulls().is_empty());
    let done = quay.go(&alone("open-pr")).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert!(!quay.pulls()[0].draft);
    assert!(quay.pulls()[0].body.contains("- CI: passed"));
    // Another voyage cannot prove that the pull request is its own.
    let before = quay.pulls();
    assert!(held(&quay.go(&alone("open-pr")).await).contains("did not open"));
    assert_eq!(quay.pulls(), before);
}

#[tokio::test]
async fn development_and_main_are_targets_when_the_project_has_them() {
    for target in ["main", "development"] {
        let quay = Quay::new();
        let course = push_then_draft();
        let voyage = quay.begin(&course, target, grant(&course)).await;
        let done = quay.drive(&voyage.start.id).await;
        assert_eq!(done.state, State::Completed, "{:?}", done.reason);
        assert_eq!(quay.pulls()[0].base, target);
    }
    let quay = Quay::new();
    let stage = |name: &str, branch: &str| Stage {
        name: name.into(),
        branch: branch.into(),
        via: Via::Pr,
    };
    let config = PromoteConfig {
        stages: vec![stage("dev", "development"), stage("live", "main")],
        ..PromoteConfig::default()
    };
    let course = alone("push-branch");
    for (target, base, is_known) in [
        ("development", None, true),
        ("main", None, true),
        ("release", None, false),
        ("feature/x", Some("feature/x"), true),
    ] {
        let start = quay.start(&course, target);
        let mut values = values();
        values.promotion = base.map(|base: &str| SessionPromotion {
            base: base.into(),
            to: "none".into(),
            route: Vec::new(),
        });
        let grant = grant(&course);
        let made = permit(&quay.programs, &quay.root, &config, &start, &values, grant).await;
        assert_eq!(made.is_ok(), is_known, "{target}");
    }
}

#[tokio::test]
async fn a_voyage_without_a_permission_stays_local() {
    let quay = Quay::new();
    let course = push_then_draft();
    let runner = Runner::for_tests(quay.store.clone());
    let start = || quay.start(&course, "main");
    let refused = runner.begin_real(&OPERATOR, "Alice".into(), start()).await;
    assert!(matches!(refused, Err(CourseError::NotPermitted)));
    let refused = runner.begin(&OPERATOR, "Alice".into(), start()).await;
    assert!(matches!(refused, Err(CourseError::Publication)));
    // An agent cannot give the permission or run the voyage.
    let agent = StepCaller::Unknown("agent".into());
    let permission = quay.permit(&course, "main", grant(&course)).await.unwrap();
    let begun = runner.begin_permitted(&agent, "Alice".into(), start(), permission);
    assert!(begun.await.is_err());
    assert!(quay.store.snapshots().unwrap().is_empty());
    let voyage = quay.begin(&course, "main", grant(&course)).await;
    let id = &voyage.start.id;
    let driven = runner.drive(&agent, id, &mut quay.publisher()).await;
    assert!(driven.is_err());

    // The permission is not a part of the definition or the snapshot, and a
    // voyage that lost it publishes nothing.
    let definition = serde_json::to_string(&quay.store.snapshot(id).unwrap()).unwrap();
    assert!(!definition.contains("github.test"));
    let copy = voyage.start.reuse();
    let again = runner.begin_real(&OPERATOR, "Alice".into(), quay.start(&copy, "main"));
    assert!(matches!(again.await, Err(CourseError::NotPermitted)));
    let file = quay.store.voyage_dir(id).unwrap().join("permission.json");
    std::fs::remove_file(file).unwrap();
    let driven = runner.drive(&OPERATOR, id, &mut quay.publisher()).await;
    assert!(matches!(driven, Err(CourseError::NotPermitted)));
    let action = catalog::find("push-branch").unwrap();
    let mut voyage = voyage;
    voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
    let report = quay.publisher().launch(&voyage, action, None).await;
    assert!(matches!(report.outcome, Outcome::Held(why) if why.contains("stays local")));
    assert!(quay.is_local());
    assert_eq!(quay.calls(), 0);
}

#[tokio::test]
async fn a_permission_fits_exactly_one_scope() {
    let quay = Quay::new();
    let (push, draft) = (alone("push-branch"), push_then_draft());
    let is_refused = async |course: &Course, change: &dyn Fn(&mut Grant)| {
        let mut grant = grant(course);
        change(&mut grant);
        quay.permit(course, "main", grant).await.is_err()
    };
    assert!(is_refused(&push, &|g| g.draft = true).await);
    assert!(is_refused(&draft, &|g| g.draft = false).await);
    assert!(is_refused(&push, &|g| g.remote = "other".into()).await);
    assert!(is_refused(&push, &|g| g.paths = vec!["../x".into()]).await);
    let own = quay.permit(&push, BRANCH, grant(&push)).await;
    assert!(matches!(own, Err(CourseError::Permission(_))));
    // The permission for one course or target is not valid for another one.
    let permission = quay.permit(&push, "main", grant(&push)).await.unwrap();
    let runner = Runner::for_tests(quay.store.clone());
    for start in [quay.start(&draft, "main"), quay.start(&push, "development")] {
        let begun = runner.begin_permitted(&OPERATOR, "Alice".into(), start, permission.clone());
        assert!(matches!(begun.await, Err(CourseError::Permission(_))));
    }
    // Without expected paths, the operator names the files or accepts all.
    let start = quay.start(&push, "main");
    let config = PromoteConfig::default();
    for (any_path, is_valid) in [(false, false), (true, true)] {
        let grant = Grant {
            any_path,
            ..grant(&push)
        };
        let values = StartValues::default();
        let made = permit(&quay.programs, &quay.root, &config, &start, &values, grant).await;
        assert_eq!(made.is_ok(), is_valid);
    }
}

#[tokio::test]
async fn a_changed_target_remote_or_source_holds() {
    let quay = Quay::new();
    let course = alone("push-branch");
    let action = catalog::find("push-branch").unwrap();
    let voyage = quay.begin(&course, "main", grant(&course)).await;
    let launch = async |change: &dyn Fn(&mut Voyage)| {
        let mut voyage = voyage.clone();
        voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
        change(&mut voyage);
        match quay.publisher().launch(&voyage, action, None).await.outcome {
            Outcome::Held(why) => why,
            other => panic!("{other:?}"),
        }
    };
    let set = |fact, value: &'static str| {
        move |voyage: &mut Voyage| {
            voyage.progress.facts.insert(fact, value.into());
        }
    };
    let why = launch(&set(Fact::Target, "development")).await;
    assert!(why.contains("only the target main"));
    assert!(launch(&set(Fact::Bead, "x-2")).await.contains("bead/x-2"));
    let other = |voyage: &mut Voyage| voyage.progress.branch = Some("main".into());
    assert!(launch(&other).await.contains("did not permit the branch"));
    let draft = catalog::find("open-draft-pr").unwrap();
    let mut other = voyage.clone();
    other.progress.outstanding = Some(uuid::Uuid::new_v4());
    let report = quay.publisher().launch(&other, draft, None).await;
    assert!(matches!(report.outcome, Outcome::Held(why) if why.contains("did not permit open")));
    assert_eq!(quay.calls(), 0);

    let url = "git@github.test:acme/other.git";
    git(&quay.root, &["config", "remote.origin.url", url]);
    assert!(launch(&|_| {}).await.contains("acme/other"));
    git(&quay.root, &["config", "remote.origin.url", URL]);
    git(&quay.remote, &["branch", "-m", "main", "gone"]);
    assert!(launch(&|_| {}).await.contains("no branch main"));
    assert!(quay.is_local());
}

#[tokio::test]
async fn missing_or_old_evidence_holds_each_action() {
    for action in ["push-branch", "open-pr", "open-draft-pr"] {
        let course = alone(action);
        for fact in catalog::find(action).unwrap().needs {
            if !matches!(fact, Fact::Completeness | Fact::Tests | Fact::Ci) {
                continue;
            }
            let quay = Quay::new();
            *quay.proofs.without.lock().unwrap() = Some(*fact);
            let why = held(&quay.go(&course).await);
            assert!(why.contains("did not run"), "{action}: {why}");
            assert!(quay.is_local());
            assert_eq!(quay.calls(), 0, "no remote call");
        }
        // The evidence is for the commit before.
        let quay = Quay::new();
        let old = quay.proofs.valid.lock().unwrap().clone();
        quay.commit("src/two.txt");
        *quay.proofs.valid.lock().unwrap() = old;
        assert!(held(&quay.go(&course).await).contains("another commit"));
        assert!(quay.is_local());
    }
}

/// The evidence is for the change against `main`. The target has a part of it.
#[tokio::test]
async fn a_target_with_another_base_than_the_evidence_holds() {
    for action in ["push-branch", "open-draft-pr"] {
        let quay = Quay::new();
        let path = quay.remote.to_str().unwrap();
        let refspec = format!("{BRANCH}:development");
        git(&quay.root, &["push", "-q", path, &refspec]);
        quay.commit("src/two.txt");
        let course = alone(action);
        let voyage = quay.begin(&course, "development", grant(&course)).await;
        let why = held(&quay.drive(&voyage.start.id).await);
        assert!(
            why.contains("the change for development starts at"),
            "{why}"
        );
        assert!(quay.is_local());
    }
}

#[tokio::test]
async fn the_facts_are_checked_again_immediately_before_the_push() {
    type Change = fn(&Quay) -> Late;
    let changes: [(Change, &str); 2] = [
        (
            |quay| {
                let valid = quay.proofs.valid.clone();
                Box::new(move || *valid.lock().unwrap() = None)
            },
            "another commit",
        ),
        (
            |quay| {
                let without = quay.proofs.without.clone();
                Box::new(move || *without.lock().unwrap() = Some(Fact::Tests))
            },
            "did not run",
        ),
    ];
    for (change, text) in changes {
        let quay = Quay::new();
        *quay.proofs.late.lock().unwrap() = Some(change(&quay));
        let stopped = quay.go(&alone("push-branch")).await;
        assert!(held(&stopped).contains(text));
        assert!(quay.is_local());
        // Nothing was written, so there is no intent.
        let record = quay.store.publication(&stopped.id).unwrap().unwrap();
        assert!(record.intents.is_empty());
    }
}

#[tokio::test]
async fn a_moved_head_or_unfinished_work_holds() {
    let course = alone("push-branch");
    let quay = Quay::new();
    let voyage = quay.begin(&course, "main", grant(&course)).await;
    quay.commit("src/two.txt");
    let moved = quay.drive(&voyage.start.id).await;
    assert_eq!(moved.state, State::Decision);
    assert_eq!(moved.question.unwrap().cause, Cause::Changed);
    assert!(quay.is_local());
    // The adapter itself refuses it too.
    let action = catalog::find("push-branch").unwrap();
    let mut voyage = voyage;
    voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
    let report = quay.publisher().launch(&voyage, action, None).await;
    assert!(matches!(report.outcome, Outcome::Held(why) if why.contains("not at the commit")));

    let quay = Quay::new();
    std::fs::write(quay.tree.join("src/one.txt"), "changed").unwrap();
    assert!(held(&quay.go(&course).await).contains("not committed"));
    let quay = Quay::new();
    git(&quay.tree, &["checkout", "-q", "--detach"]);
    git(&quay.root, &["checkout", "-q", BRANCH]);
    assert!(held(&quay.go(&course).await).contains("the project root"));
    let quay = Quay::new();
    let id = BeadId::new(BEAD);
    let open = |meta: &mut beadmux_beads::MetaBead| meta.bead.status = BeadStatus::Open;
    quay.beads.change(&id, open);
    assert!(held(&quay.go(&course).await).contains("not closed"));
    assert!(quay.is_local());
}

#[tokio::test]
async fn the_holds_of_a_promotion_apply() {
    let course = alone("push-branch");
    let quay = Quay::new();
    quay.commit("docs/two.txt");
    assert!(held(&quay.go(&course).await).contains("docs/two.txt"));
    assert!(quay.is_local());

    // A workflow needs its own name in the permission.
    let quay = Quay::new();
    quay.commit(".github/workflows/ci.yml");
    let begin = async |paths: &[&str]| {
        let grant = Grant {
            paths: paths.iter().map(|path| (*path).into()).collect(),
            any_path: paths.is_empty(),
            ..grant(&course)
        };
        let values = StartValues::default();
        let start = quay.start(&course, "main");
        let config = PromoteConfig::default();
        let made = permit(&quay.programs, &quay.root, &config, &start, &values, grant).await;
        let runner = Runner::for_tests(quay.store.clone());
        let begun = runner.begin_permitted(&OPERATOR, "Alice".into(), start, made.unwrap());
        let id = begun.await.unwrap().start.id;
        let done = quay.drive(&id).await;
        // The bead must be free for the next voyage.
        let mut ended = done.clone();
        ended.state = State::Completed;
        quay.store.save(&ended).unwrap();
        done
    };
    assert!(held(&begin(&[]).await).contains(".github"));
    assert!(quay.is_local());
    let done = begin(&["src", ".github/workflows/ci.yml"]).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);

    // The work of another bead.
    let quay = Quay::new();
    git(&quay.root, &["branch", "bead/x-2", BRANCH]);
    quay.commit("src/two.txt");
    assert!(held(&quay.go(&course).await).contains("bead/x-2"));
    // A conflict with the target.
    let quay = Quay::new();
    std::fs::create_dir_all(quay.root.join("src")).unwrap();
    std::fs::write(quay.root.join("src/one.txt"), "other").unwrap();
    git(&quay.root, &["add", "."]);
    git(&quay.root, &["commit", "-q", "-m", "other"]);
    let path = quay.remote.to_str().unwrap();
    git(&quay.root, &["push", "-q", path, "main:main"]);
    assert!(held(&quay.go(&course).await).contains("conflict"));
    assert!(quay.is_local());
}

#[tokio::test]
async fn a_hook_holds_and_the_operator_can_push() {
    let quay = Quay::new();
    let ran = quay.dir.path().join("ran");
    let hook = quay.root.join(".git/hooks/pre-push");
    script(&hook, &format!("touch '{}'\n", ran.display()));
    let stopped = quay.go(&alone("push-branch")).await;
    let why = held(&stopped);
    assert!(why.contains("pre-push") && why.contains("git push origin"));
    assert!(!ran.exists() && quay.is_local());
    // The operator pushes with the hook, and a retry finds the commit.
    let (path, refspec) = (quay.remote.to_str().unwrap(), format!("{BRANCH}:{BRANCH}"));
    git(&quay.root, &["push", "-q", path, &refspec]);
    let runner = Runner::for_tests(quay.store.clone());
    let mut publisher = quay.publisher();
    let id = &stopped.id;
    let woken = runner.retry(
        &OPERATOR,
        id,
        "push-branch",
        None,
        "Alice".into(),
        &mut publisher,
    );
    woken.await.unwrap();
    assert_eq!(quay.drive(id).await.state, State::Completed);
}

#[tokio::test]
async fn a_new_driver_finds_the_push_and_the_pull_request() {
    for word in ["push --no-follow-tags", "pr create"] {
        let quay = Quay::new();
        let course = push_then_draft();
        let voyage = quay.begin(&course, "main", grant(&course)).await;
        let done = quay.crash(&voyage.start.id, word).await;
        assert_eq!(done.state, State::Completed, "{word}: {:?}", done.reason);
        assert_eq!(done.attempts.len(), 2, "{word}");
        assert_eq!(quay.remote_head(BRANCH), quay.head());
        assert_eq!(quay.pulls().len(), 1, "{word}");
        let record = quay.store.publication(&done.id).unwrap().unwrap();
        // One push and one pull request.
        assert_eq!(record.intents.len(), 2, "{word}");
        // The text on GitHub has the id that bdm wrote before the call.
        let key = record.key.unwrap().to_string();
        assert!(quay.pulls()[0].body.contains(&key), "{word}");
    }
    // The answer of `gh` is lost, and the voyage tries again by itself.
    let quay = Quay::new();
    quay.programs.fake.github.lock().unwrap().lose_create = true;
    let done = quay.go(&push_then_draft()).await;
    assert_eq!(done.state, State::Completed, "{:?}", done.reason);
    assert_eq!(done.attempts.len(), 3);
    assert_eq!(quay.pulls().len(), 1);
}

#[tokio::test]
async fn a_remote_that_moved_after_a_crash_keeps_its_work() {
    let quay = Quay::new();
    let course = alone("push-branch");
    let voyage = quay.begin(&course, "main", grant(&course)).await;
    // Somebody else has the branch name on the remote.
    let main = git(&quay.root, &["rev-parse", "main"]);
    let tree = format!("{main}^{{tree}}");
    let other = git(
        &quay.root,
        &["commit-tree", &tree, "-p", &main, "-m", "other"],
    );
    let push = |commit: &str| {
        let refspec = format!("+{commit}:refs/heads/{BRANCH}");
        git(
            &quay.root,
            &["push", "-q", quay.remote.to_str().unwrap(), &refspec],
        );
    };
    push(&other);
    assert!(held(&quay.drive(&voyage.start.id).await).contains("does not overwrite"));
    assert_eq!(quay.remote_head(BRANCH), other);

    // An older commit of the same work needs the permission for an update.
    let quay = Quay::new();
    let first = quay.head();
    let refspec = format!("{first}:refs/heads/{BRANCH}");
    git(
        &quay.root,
        &["push", "-q", quay.remote.to_str().unwrap(), &refspec],
    );
    quay.commit("src/two.txt");
    assert!(held(&quay.go(&course).await).contains("did not permit an update"));
    assert_eq!(quay.remote_head(BRANCH), first);
}

/// A second commit in the same voyage, as after a correction.
#[tokio::test]
async fn a_correction_updates_the_same_pull_request_only_with_a_permission() {
    for update in [false, true] {
        let quay = Quay::new();
        let course = push_then_draft();
        let grant = Grant {
            update,
            ..grant(&course)
        };
        let voyage = quay.begin(&course, "main", grant).await;
        let id = &voyage.start.id;
        assert_eq!(quay.drive(id).await.state, State::Completed);
        quay.add_worker(id);
        let first = quay.head();
        let second = quay.commit("src/two.txt");
        let mut voyage = quay.store.status(id).unwrap();
        let mut launch = async |action: &str| {
            voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
            let facts = &mut voyage.progress.facts;
            for fact in [Fact::Completeness, Fact::Tests] {
                facts.insert(fact, value(fact));
            }
            facts.insert(Fact::Commit, second.clone());
            facts.insert(Fact::PushedCommit, second.clone());
            let action = catalog::find(action).unwrap();
            quay.publisher().launch(&voyage, action, None).await.outcome
        };
        let pushed = launch("push-branch").await;
        if !update {
            assert!(matches!(pushed, Outcome::Held(_)));
            assert_eq!(quay.remote_head(BRANCH), first);
            continue;
        }
        assert!(matches!(pushed, Outcome::Passed(_)), "{pushed:?}");
        let opened = launch("open-draft-pr").await;
        assert!(matches!(opened, Outcome::Passed(_)), "{opened:?}");
        assert_eq!(quay.remote_head(BRANCH), second);
        let pulls = quay.pulls();
        assert_eq!(pulls.len(), 1);
        assert!(pulls[0].body.contains(&second) && pulls[0].body.contains("two.txt"));

        // The branch on the remote moves back to a commit of another writer.
        let main = git(&quay.root, &["rev-parse", "main"]);
        git(&quay.remote, &["update-ref", "refs/heads/bead/x-1", &main]);
        let moved = launch("push-branch").await;
        assert!(matches!(moved, Outcome::Held(why) if why.contains("did not push that")));
        assert_eq!(quay.remote_head(BRANCH), main);
    }
}

#[tokio::test]
async fn a_pull_request_that_does_not_match_holds() {
    let pull = |base: &str, state, draft| FakePull {
        number: 1,
        state,
        base: base.into(),
        head: BRANCH.into(),
        title: "By hand".into(),
        body: "Mine".into(),
        draft,
    };
    let cases = [
        (pull("development", "OPEN", false), "not to main"),
        (pull("main", "CLOSED", false), "no second one"),
        (pull("main", "MERGED", false), "no second one"),
        (pull("main", "OPEN", false), "did not open"),
        (pull("main", "OPEN", true), "did not open"),
    ];
    for (found, text) in cases {
        let quay = Quay::new();
        assert_eq!(quay.go(&alone("push-branch")).await.state, State::Completed);
        let github = &quay.programs.fake.github;
        github.lock().unwrap().pulls.push(found.clone());
        assert!(held(&quay.go(&alone("open-pr")).await).contains(text));
        assert_eq!(quay.pulls(), [found]);
    }
}

/// An action of one voyage again, as in a later step or a changed plan.
async fn again(quay: &Quay, id: &str, action: &str) -> Outcome {
    let mut voyage = quay.store.status(id).unwrap();
    voyage.progress.outstanding = Some(uuid::Uuid::new_v4());
    let facts = &mut voyage.progress.facts;
    for fact in [Fact::Completeness, Fact::Tests, Fact::Ci] {
        facts.insert(fact, value(fact));
    }
    for fact in [Fact::Commit, Fact::PushedCommit] {
        facts.insert(fact, quay.head());
    }
    let action = catalog::find(action).unwrap();
    quay.publisher().launch(&voyage, action, None).await.outcome
}

fn why(outcome: Outcome) -> String {
    match outcome {
        Outcome::Held(why) => why,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_failed_create_never_adopts_the_pull_request_of_another_person() {
    let quay = Quay::new();
    let course = push_then_draft();
    let grant = Grant {
        update: true,
        ..grant(&course)
    };
    quay.programs.fake.github.lock().unwrap().fail = Some("pr create");
    let voyage = quay.begin(&course, "main", grant).await;
    let id = &voyage.start.id;
    // The create fails. The next look finds the pull request of another person,
    // with the same branches, commit, draft state and title.
    *quay.programs.stop.lock().unwrap() = Some("pr create");
    tokio::select! {
        done = quay.drive(id) => panic!("{:?}", done.reason),
        () = quay.programs.stopped.notified() => {}
    }
    assert!(quay.pulls().is_empty());
    let record = quay.store.publication(id).unwrap().unwrap();
    let intended = record.intents.last().unwrap().text.clone().unwrap();
    let other = FakePull {
        number: 1,
        state: "OPEN",
        base: "main".into(),
        head: BRANCH.into(),
        title: intended.title,
        body: "Mine".into(),
        draft: true,
    };
    let github = &quay.programs.fake.github;
    github.lock().unwrap().pulls.push(other.clone());
    let runner = Runner::for_tests(quay.store.clone());
    runner.resume(&OPERATOR, id, None).await.unwrap();
    assert!(held(&quay.drive(id).await).contains("did not open"));
    // A later commit with the permission for updates changes nothing there.
    quay.add_worker(id);
    quay.commit("src/two.txt");
    let remote = quay.remote_head(BRANCH);
    for action in ["push-branch", "open-draft-pr"] {
        let found = why(again(&quay, id, action).await);
        let is_expected = found.contains("did not open") || found.contains("not at the commit");
        assert!(is_expected, "{action}: {found}");
    }
    assert_eq!(quay.pulls(), [other]);
    assert_eq!(quay.remote_head(BRANCH), remote);
}

#[tokio::test]
async fn a_changed_or_ambiguous_pull_request_holds_with_a_permission_for_updates() {
    type Change = fn(&mut Vec<FakePull>);
    let cases: [(Change, &str); 8] = [
        (|p| p[0].body.push_str("\nMy note"), "somebody changed"),
        (|p| p[0].title.push('!'), "somebody changed"),
        (|p| p[0].body = "Mine".into(), "replaced its text"),
        (|p| p[0].base = "development".into(), "goes to development"),
        (|p| p[0].state = "CLOSED", "no second one"),
        (|p| p.clear(), "GitHub does not have"),
        (
            |p| {
                p[0].state = "CLOSED";
                let other = FakePull {
                    number: 2,
                    state: "OPEN",
                    ..p[0].clone()
                };
                p.push(other);
            },
            "more than one",
        ),
        (
            |p| {
                let other = FakePull {
                    number: 2,
                    body: "Mine".into(),
                    base: "development".into(),
                    ..p[0].clone()
                };
                p.push(other);
            },
            "more than one open",
        ),
    ];
    for (change, text) in cases {
        let quay = Quay::new();
        let course = push_then_draft();
        let grant = Grant {
            update: true,
            ..grant(&course)
        };
        let id = quay.begin(&course, "main", grant).await.start.id;
        assert_eq!(quay.drive(&id).await.state, State::Completed);
        quay.add_worker(&id);
        // GitHub can change the line ends. That is not an edit.
        {
            let pulls = &mut quay.programs.fake.github.lock().unwrap().pulls;
            pulls[0].body = pulls[0].body.replace('\n', "\r\n");
        }
        let same = again(&quay, &id, "open-draft-pr").await;
        assert!(matches!(same, Outcome::Passed(_)), "{same:?}");
        change(&mut quay.programs.fake.github.lock().unwrap().pulls);
        let (before, remote) = (quay.pulls(), quay.remote_head(BRANCH));
        quay.commit("src/two.txt");
        // Neither the push nor the text gets to the pull request.
        assert!(
            why(again(&quay, &id, "push-branch").await).contains(text),
            "{text}"
        );
        assert_eq!(quay.remote_head(BRANCH), remote);
        let refspec = format!("{BRANCH}:{BRANCH}");
        git(
            &quay.root,
            &["push", "-q", quay.remote.to_str().unwrap(), &refspec],
        );
        assert!(
            why(again(&quay, &id, "open-draft-pr").await).contains(text),
            "{text}"
        );
        assert_eq!(quay.pulls(), before, "{text}");
    }
}

/// Somebody edits the pull request between the checks and the write.
#[tokio::test]
async fn an_edit_during_the_checks_is_not_overwritten() {
    let quay = Quay::new();
    let course = push_then_draft();
    let grant = Grant {
        update: true,
        ..grant(&course)
    };
    let id = quay.begin(&course, "main", grant).await.start.id;
    assert_eq!(quay.drive(&id).await.state, State::Completed);
    quay.add_worker(&id);
    quay.commit("src/two.txt");
    let pushed = again(&quay, &id, "push-branch").await;
    assert!(matches!(pushed, Outcome::Passed(_)), "{pushed:?}");
    // The second look at the evidence comes after the first look at GitHub.
    quay.proofs.asked.lock().unwrap().clear();
    *quay.proofs.late.lock().unwrap() = Some(Box::new({
        let edit = quay.remote.with_file_name("edit");
        move || std::fs::write(edit, "").unwrap()
    }));
    *quay.programs.edit.lock().unwrap() = Some(quay.remote.with_file_name("edit"));
    let stopped = again(&quay, &id, "open-draft-pr").await;
    assert!(why(stopped).contains("somebody changed"));
    assert!(quay.pulls()[0].body.ends_with("By hand"));
}

#[tokio::test]
async fn a_configured_hold_of_the_promotion_stops_before_any_effect() {
    type Change = fn(&mut std::result::Result<Rules, String>);
    let cases: [(Change, &str); 5] = [
        (
            |rules| rules.as_mut().unwrap().promote.evaluator.enabled = true,
            "cannot ask the evaluator",
        ),
        (|rules| *rules = Err("bad file".into()), "bad file"),
        (
            |rules| rules.as_mut().unwrap().working.push("bdm-x-1".into()),
            "bdm-x-1",
        ),
        (
            |rules| {
                rules.as_mut().unwrap().promote.stages = vec![Stage {
                    name: "dev".into(),
                    branch: "development".into(),
                    via: Via::Pr,
                }];
            },
            "not a branch of the stages",
        ),
        (
            |rules| {
                rules.as_mut().unwrap().values.promotion = Some(SessionPromotion {
                    base: "development".into(),
                    to: "review".into(),
                    route: Vec::new(),
                });
            },
            "does not go to main",
        ),
    ];
    for (change, text) in cases {
        for action in ["push-branch", "open-pr", "open-draft-pr"] {
            let quay = Quay::new();
            change(&mut quay.rules.0.lock().unwrap());
            let found = held(&quay.go(&alone(action)).await);
            assert!(found.contains(text), "{action}: {found}");
            assert!(quay.is_local());
            assert_eq!(quay.calls(), 0);
            assert!(quay.proofs.asked.lock().unwrap().is_empty());
        }
        // A rule that comes during the checks also holds.
        let quay = Quay::new();
        let rules = quay.rules.0.clone();
        let late = move || change(&mut rules.lock().unwrap());
        // The evidence of the second look is after its rules, so use the first.
        *quay.proofs.first.lock().unwrap() = Some(Box::new(late));
        assert!(held(&quay.go(&alone("push-branch")).await).contains(text));
        assert!(quay.is_local());
    }
}

#[tokio::test]
async fn commits_without_a_known_bead_need_an_acceptance() {
    let quay = Quay::new();
    let course = alone("push-branch");
    let grant = Grant {
        accept_commits: false,
        ..grant(&course)
    };
    let id = quay.begin(&course, "main", grant).await.start.id;
    assert!(held(&quay.drive(&id).await).contains("--accept-commits"));
    assert!(quay.is_local());
    assert_eq!(quay.calls(), 0);

    // The work of a worker is known, but not a commit that came with a merge.
    let main = git(&quay.root, &["rev-parse", "main"]);
    quay.add_worker(&id);
    let pushed = again(&quay, &id, "push-branch").await;
    assert!(matches!(pushed, Outcome::Passed(_)), "{pushed:?}");
    git(&quay.root, &["branch", "other", "main"]);
    let tree = format!("{main}^{{tree}}");
    let other = git(
        &quay.tree,
        &["commit-tree", &tree, "-p", &main, "-m", "other"],
    );
    git(&quay.tree, &["merge", "-q", "--no-edit", &other]);
    quay.prove();
    assert!(why(again(&quay, &id, "push-branch").await).contains("for sure"));
    assert_ne!(quay.remote_head(BRANCH), quay.head());
}

/// A plan that changed after the start gets no more than the permission.
#[tokio::test]
async fn an_action_that_the_permission_does_not_have_holds() {
    let quay = Quay::new();
    let id = quay
        .begin(&alone("push-branch"), "main", grant(&alone("push-branch")))
        .await;
    let id = &id.start.id;
    assert_eq!(quay.drive(id).await.state, State::Completed);
    for action in ["open-pr", "open-draft-pr"] {
        assert!(why(again(&quay, id, action).await).contains("did not permit open"));
    }
    assert!(quay.pulls().is_empty());
}

#[path = "ci_tests.rs"]
mod ci_tests;
