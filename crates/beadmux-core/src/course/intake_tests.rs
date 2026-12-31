//! The import and the read with a fake Linear, fake beads and fake readers.
//! They stay when a driver stops, as the real ones do.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use beadmux_beads::fake::{bead, dependency, detail_from_bead};
use beadmux_beads::{
    Bead, BeadDetail, BeadId, BeadStatus, BeadsError, Comment, DepKind, ExternalBead, LinearPull,
};
use uuid::Uuid;

use super::*;
use crate::course::control::Decided;
use crate::course::intake::{Intake, IssueSource, Reader, ReaderStatus, Readers};
use crate::course::question::{Cause, Choice, Place};
use crate::course::runner::{Actions, Outcome, Runner, State, Voyage};
use crate::decisions::memory::MemoryBackend;
use crate::slots::StartSlot;

const URL: &str = "https://linear.app/acme/issue/ENG-123";
const SECRET: &str = "very-secret-key";

/// What Linear does with a pull.
#[derive(Clone, Debug)]
enum Remote {
    /// It imports the issue.
    Has,
    /// It imports the issue, and `bd` stops before it reports that.
    TimesOut,
    /// `bd` cannot tell the issue from a wrong key.
    Missing,
    NoCredentials,
}

/// What a reader writes when it starts.
#[derive(Clone, Debug)]
enum Answer {
    Clear,
    Unclear(&'static str),
    Text(&'static str),
    Nothing,
}

struct Facts {
    remote: Remote,
    beads: Vec<Bead>,
    links: Vec<ExternalBead>,
    comments: Vec<Comment>,
    pulls: Vec<String>,
    broken: Option<BeadsError>,
    /// The answers of the readers, in order. Without one: clear.
    answers: std::collections::VecDeque<Answer>,
    status: ReaderStatus,
    readers: BTreeMap<Uuid, Reader>,
    prompts: Vec<String>,
    stopped: Vec<String>,
}

#[derive(Clone)]
struct World(Arc<Mutex<Facts>>);

impl World {
    fn new(remote: Remote) -> Self {
        Self(Arc::new(Mutex::new(Facts {
            remote,
            beads: Vec::new(),
            links: Vec::new(),
            comments: Vec::new(),
            pulls: Vec::new(),
            broken: None,
            answers: std::collections::VecDeque::new(),
            status: ReaderStatus::Idle,
            readers: BTreeMap::new(),
            prompts: Vec::new(),
            stopped: Vec::new(),
        })))
    }

    fn set<T>(&self, change: impl FnOnce(&mut Facts) -> T) -> T {
        change(&mut self.0.lock().unwrap())
    }

    /// A bead with the link `link`.
    fn link(&self, id: &str, link: &str) {
        self.set(|facts| facts.add(id, link));
    }

    fn intake(&self) -> Intake<Self, Self> {
        let env = [
            ("LINEAR_API_KEY".to_owned(), SECRET.to_owned()),
            ("OTHER_KEY".to_owned(), "description".to_owned()),
        ];
        Intake::new(self.clone(), self.clone(), env.into_iter())
    }
}

impl Facts {
    fn add(&mut self, id: &str, link: &str) {
        let mut new = bead(id, "Log in with a key");
        new.description = Some("The description".to_owned());
        self.beads.push(new);
        self.links.push(ExternalBead {
            id: BeadId::new(id),
            title: "Log in with a key".to_owned(),
            status: BeadStatus::Open,
            external_ref: link.to_owned(),
        });
    }

    fn check(&self) -> Result<(), BeadsError> {
        self.broken.clone().map_or(Ok(()), Err)
    }
}

fn bd_failed(message: &str) -> BeadsError {
    BeadsError::Failed {
        command: "linear pull".to_owned(),
        code: Some(1),
        message: message.to_owned(),
        stderr: String::new(),
    }
}

impl IssueSource for World {
    async fn external(&self, text: &str) -> Result<Vec<ExternalBead>, BeadsError> {
        self.set(|facts| {
            facts.check()?;
            let has = |link: &&ExternalBead| link.external_ref.to_uppercase().contains(text);
            Ok(facts.links.iter().filter(has).cloned().collect())
        })
    }

    async fn pull(&self, key: &str) -> Result<LinearPull, BeadsError> {
        self.set(|facts| {
            facts.pulls.push(key.to_owned());
            match facts.remote {
                Remote::Has => facts.add("t-new", URL),
                Remote::TimesOut => {
                    facts.add("t-new", URL);
                    return Err(BeadsError::Timeout {
                        command: "linear pull".to_owned(),
                        timeout: std::time::Duration::from_secs(1),
                    });
                }
                Remote::Missing => {
                    return Ok(LinearPull {
                        warnings: vec![format!("Issue {key} not found in Linear")],
                    });
                }
                Remote::NoCredentials => {
                    return Err(bd_failed(&format!(
                        "Linear authentication not configured, {SECRET} lin_api_AbC123 is wrong"
                    )));
                }
            }
            Ok(LinearPull::default())
        })
    }

    async fn bead(&self, id: &BeadId) -> Result<Option<Bead>, BeadsError> {
        self.set(|facts| {
            facts.check()?;
            Ok(facts.beads.iter().find(|bead| bead.id == *id).cloned())
        })
    }

    async fn detail(&self, id: &BeadId) -> Result<BeadDetail, BeadsError> {
        self.set(|facts| {
            facts.check()?;
            let found = facts.beads.iter().find(|bead| bead.id == *id);
            let found = found.ok_or_else(|| BeadsError::NotFound(id.clone()))?;
            Ok(detail_from_bead(found, &facts.beads))
        })
    }

    async fn comments(&self, _id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        Ok(self.set(|facts| facts.comments.clone()))
    }
}

impl Readers for World {
    async fn start(
        &mut self,
        bead: &BeadId,
        operation: Uuid,
        prompt: String,
        _slot: Option<StartSlot>,
    ) -> Result<String, String> {
        self.set(|facts| {
            facts.prompts.push(prompt);
            let session = format!("bdm-read-{bead}-{}", facts.prompts.len());
            let clear = |clear: bool, problems: &[&str]| {
                serde_json::json!({
                    "operation": operation, "clear": clear, "problems": problems,
                    "summary": "A login\u{1b}[31m page",
                })
                .to_string()
            };
            let result = match facts.answers.pop_front().unwrap_or(Answer::Clear) {
                Answer::Clear => Some(Ok(clear(true, &[]))),
                Answer::Unclear(problem) => Some(Ok(clear(false, &[problem]))),
                Answer::Text(text) => Some(Ok(text.to_owned())),
                Answer::Nothing => None,
            };
            let reader = Reader {
                session: session.clone(),
                status: facts.status,
                result,
            };
            facts.readers.insert(operation, reader);
            Ok(session)
        })
    }

    async fn find(&mut self, operation: Uuid) -> Result<Option<Reader>, String> {
        Ok(self.set(|facts| facts.readers.get(&operation).cloned()))
    }

    async fn stop(&mut self, session: &str) {
        self.set(|facts| {
            facts.stopped.push(session.to_owned());
            for reader in facts.readers.values_mut() {
                if reader.session == session {
                    reader.status = ReaderStatus::Ended;
                }
            }
        });
    }
}

struct Project {
    _dir: tempfile::TempDir,
    store: CourseStore,
    world: World,
}

impl Project {
    fn new(remote: Remote) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            store: store(&dir, "app"),
            _dir: dir,
            world: World::new(remote),
        }
    }

    async fn begin(&self, course: &Course, fact: Fact, issue: &str) -> Result<Voyage> {
        let inputs = [(fact, issue.to_owned())].into();
        let checked = Machine::new().start_with(course, inputs).unwrap();
        Runner::for_tests(self.store.clone())
            .begin_real(&OPERATOR, "Alice".into(), checked)
            .await
    }

    async fn drive(&self, id: &str) -> Voyage {
        let runner = Runner::for_tests(self.store.clone());
        let actions = &mut self.world.intake();
        let driven = runner.drive(&OPERATOR, id, actions).await.unwrap();
        assert!(!driven.progress.simulation);
        driven
    }

    async fn play(&self, course: &Course, fact: Fact, issue: &str) -> Voyage {
        let start = self.begin(course, fact, issue).await.unwrap();
        self.drive(&start.start.id).await
    }

    /// The import alone.
    async fn import(&self) -> Voyage {
        let course = Course::standalone(NavpointDef::plain("import-linear"));
        self.play(&course, Fact::LinearIssue, "eng-123").await
    }

    async fn answer(&self, voyage: &Voyage, text: &str) -> Voyage {
        let decided = Decided {
            question: voyage.progress.question.as_ref().unwrap().id,
            choice: Choice::Retry,
            text: Some(text.to_owned()),
        };
        let id = &voyage.start.id;
        let runner = Runner::for_tests(self.store.clone());
        let actions = &mut self.world.intake();
        let woken = runner
            .answer(&OPERATOR, id, decided, "Alice".into(), actions)
            .await
            .unwrap();
        assert!(woken.needs_driver);
        self.drive(id).await
    }
}

fn reason(voyage: &Voyage) -> &str {
    voyage.progress.reason.as_deref().unwrap_or_default()
}

#[tokio::test]
async fn a_new_issue_gives_one_bead_and_a_second_start_uses_it() {
    let project = Project::new(Remote::Has);
    for _ in 0..2 {
        let done = project.import().await;
        assert_eq!(done.progress.state, State::Completed, "{done:?}");
        assert_eq!(done.progress.facts[&Fact::Bead], "t-new");
        assert_eq!(done.progress.branch.as_deref(), Some("bead/t-new"));
        assert_eq!(done.progress.attempts[0].evidence, [URL]);
    }
    project.world.set(|facts| {
        assert_eq!(facts.pulls, ["ENG-123"]);
        assert_eq!(facts.links.len(), 1);
        assert!(facts.prompts.is_empty());
    });
}

#[tokio::test]
async fn an_existing_bead_is_used_without_a_pull() {
    let project = Project::new(Remote::Has);
    // Other issues and other trackers do not count.
    project
        .world
        .link("t-0", "https://linear.app/acme/issue/ENG-1234/other");
    project
        .world
        .link("t-1", "https://tracker.example/browse/ENG-123");
    project.world.link("t-2", "XENG-123");
    project
        .world
        .link("t-3", "https://linear.app/acme/issue/eng-123/log-in");
    let done = project.import().await;
    assert_eq!(done.progress.facts[&Fact::Bead], "t-3");
    assert!(project.world.set(|facts| facts.pulls.is_empty()));
}

#[tokio::test]
async fn an_issue_has_one_voyage_at_a_time() {
    let project = Project::new(Remote::Has);
    let course = examples::requirements().from_linear();
    let first = project
        .begin(&course, Fact::LinearIssue, "ENG-123")
        .await
        .unwrap();
    let second = project.begin(&course, Fact::LinearIssue, "eng-123").await;
    assert!(
        matches!(second, Err(CourseError::Owned { .. })),
        "{second:?}"
    );
    // The bead of the import belongs to the voyage too.
    project
        .world
        .set(|facts| facts.answers = [Answer::Unclear("Which key?")].into());
    let open = project.drive(&first.start.id).await;
    assert_eq!(open.progress.state, State::Decision);
    let other = project
        .begin(&examples::requirements(), Fact::Bead, "t-new")
        .await;
    assert!(matches!(other, Err(CourseError::Owned { .. })), "{other:?}");
}

#[tokio::test]
async fn an_interrupted_import_looks_for_its_bead_before_it_pulls_again() {
    // The pull has its effect, but its report is lost.
    let project = Project::new(Remote::TimesOut);
    let done = project.import().await;
    assert_eq!(done.progress.facts[&Fact::Bead], "t-new");
    assert_eq!(project.world.set(|facts| facts.pulls.len()), 1);

    // The driver stops in the import: before the pull, and after it.
    for has_bead in [false, true] {
        let project = Project::new(Remote::Has);
        let course = Course::standalone(NavpointDef::plain("import-linear"));
        let start = project
            .begin(&course, Fact::LinearIssue, "ENG-123")
            .await
            .unwrap();
        let id = start.start.id.clone();
        let mut progress = start.progress;
        progress.attempts.push(crate::course::runner::Attempt {
            navpoint: progress.current.clone(),
            number: 1,
            started_at: progress.updated_at,
            deadline: progress.updated_at,
            operation: Uuid::new_v4(),
            outcome: None,
            evidence: Vec::new(),
            finished_at: None,
            session: None,
        });
        progress.outstanding = Some(progress.attempts[0].operation);
        progress.interrupt("the driver stopped");
        project.store.save(&progress).unwrap();
        if has_bead {
            project.world.link("t-new", URL);
        }
        let runner = Runner::for_tests(project.store.clone());
        assert!(runner.resume(&OPERATOR, &id).await.unwrap().needs_driver);
        let done = project.drive(&id).await;
        assert_eq!(done.progress.state, State::Completed, "{done:?}");
        assert_eq!(done.progress.facts[&Fact::Bead], "t-new");
        assert_eq!(done.progress.attempts.len(), 1);
        project.world.set(|facts| {
            assert_eq!(facts.links.len(), 1);
            assert_eq!(facts.pulls.len(), usize::from(!has_bead));
        });
    }
}

#[tokio::test]
async fn the_operator_settles_an_ambiguous_match() {
    let project = Project::new(Remote::Has);
    project.world.link("t-1", URL);
    project.world.link("t-2", "linear:ENG-123");
    let course = examples::requirements().from_linear();
    let open = project.play(&course, Fact::LinearIssue, "ENG-123").await;
    assert_eq!(open.progress.state, State::Decision);
    for part in ["t-1", "t-2", "ENG-123", URL] {
        assert!(reason(&open).contains(part), "{}", reason(&open));
    }
    let question = open.progress.question.as_ref().unwrap();
    assert_eq!(question.place, Place::Voyage);
    project.world.set(|facts| {
        assert!(facts.pulls.is_empty());
        facts.links.pop();
    });
    let done = project.answer(&open, "t-1 is the right one").await;
    assert_eq!(done.progress.state, State::Completed, "{done:?}");
    assert_eq!(done.progress.facts[&Fact::Bead], "t-1");
    // The question names another bead, so the reader does not get it.
    let prompt = project.world.set(|facts| facts.prompts.remove(0));
    assert!(!prompt.contains("t-2"), "{prompt}");

    // One link that is not the URL is not sure either, and a closed bead is
    // not ready for work.
    for (link, status) in [("ENG-123", BeadStatus::Open), (URL, BeadStatus::Closed)] {
        let project = Project::new(Remote::Has);
        project.world.link("t-1", link);
        project.world.set(|facts| facts.links[0].status = status);
        let failed = project.import().await;
        assert_eq!(failed.progress.state, State::Failed);
        assert!(reason(&failed).contains("t-1"), "{}", reason(&failed));
        assert!(project.world.set(|facts| facts.pulls.is_empty()));
    }
}

#[tokio::test]
async fn missing_credentials_and_a_missing_issue_give_a_reason_and_no_bead() {
    for (remote, part) in [
        (
            Remote::NoCredentials,
            "Linear authentication not configured",
        ),
        (Remote::Missing, "Issue ENG-123 not found in Linear"),
    ] {
        let project = Project::new(remote);
        let failed = project.import().await;
        assert_eq!(failed.progress.state, State::Failed);
        for part in [part, "ENG-123", "LINEAR_API_KEY", "linear.team_id"] {
            assert!(reason(&failed).contains(part), "{}", reason(&failed));
        }
        let record = serde_json::to_string(&failed).unwrap();
        assert!(!record.contains(SECRET) && !record.contains("AbC123"));
        assert!(!failed.progress.facts.contains_key(&Fact::Bead));
    }
}

#[tokio::test]
async fn an_unreadable_bead_shows_its_id_and_the_reason_and_starts_no_agent() {
    let project = Project::new(Remote::Missing);
    let check = async |issue: &str, part: &str| {
        let course = examples::requirements();
        let stopped = project.play(&course, Fact::Bead, issue).await;
        assert_eq!(stopped.progress.state, State::Interrupted);
        for part in [issue, part] {
            assert!(reason(&stopped).contains(part), "{}", reason(&stopped));
        }
        assert!(project.world.set(|facts| facts.prompts.is_empty()));
        stopped
    };
    check("t-gone", "does not exist").await;
    project.world.link("t-closed", "");
    project
        .world
        .set(|facts| facts.beads[0].status = BeadStatus::Closed);
    check("t-closed", "is closed").await;
    project.world.link("t-1", "");
    project
        .world
        .set(|facts| facts.broken = Some(bd_failed("the database is broken")));
    let stopped = check("t-1", "the database is broken").await;

    // The voyage continues after the repair.
    project.world.set(|facts| facts.broken = None);
    let id = &stopped.start.id;
    let runner = Runner::for_tests(project.store.clone());
    runner.resume(&OPERATOR, id).await.unwrap();
    assert_eq!(project.drive(id).await.progress.state, State::Completed);
}

#[tokio::test]
async fn an_unclear_bead_waits_for_the_operator_and_is_read_again_with_the_answer() {
    let project = Project::new(Remote::Missing);
    project.world.link("t-1", "");
    project
        .world
        .set(|facts| facts.answers = [Answer::Unclear("Page or API?")].into());
    let open = project
        .play(&examples::requirements(), Fact::Bead, "t-1")
        .await;
    let p = &open.progress;
    assert_eq!(p.state, State::Decision);
    let question = p.question.as_ref().unwrap();
    assert_eq!(question.cause, Cause::Unclear);
    assert!(question.text.contains("Page or API?"));
    assert_eq!(p.attempts[0].session.as_deref(), Some("bdm-read-t-1-1"));
    assert!(!p.facts.contains_key(&Fact::Requirements));

    // The new text of the bead is in the second read, with the answer.
    project
        .world
        .set(|facts| facts.beads[0].description = Some("The new text".to_owned()));
    let done = project.answer(&open, "Only the API").await;
    let p = &done.progress;
    assert_eq!(p.state, State::Completed, "{done:?}");
    assert_eq!(p.facts[&Fact::Requirements], "bdm-read-t-1-2/reading.json");
    assert_eq!(p.attempts[1].evidence[1], "summary: A login [31m page");
    project.world.set(|facts| {
        assert!(!facts.prompts[0].contains("Answers of the operator"));
        for part in ["The new text", "Page or API?", "Only the API"] {
            assert!(facts.prompts[1].contains(part), "{}", facts.prompts[1]);
        }
        assert_eq!(facts.stopped, ["bdm-read-t-1-1", "bdm-read-t-1-2"]);
        assert!(facts.pulls.is_empty());
    });
}

#[tokio::test]
async fn the_question_of_a_real_voyage_goes_to_the_inbox() {
    let project = Project::new(Remote::Missing);
    project.world.link("t-1", "");
    project
        .world
        .set(|facts| facts.answers = [Answer::Unclear("Page or API?")].into());
    let start = project
        .begin(&examples::requirements(), Fact::Bead, "t-1")
        .await
        .unwrap();
    let backend = MemoryBackend::new();
    backend.add_task("t-1", "Log in with a key");
    let inbox = crate::decisions::Decisions::new(backend, "Alice".to_owned());
    let runner = Runner::for_tests(project.store.clone()).with_inbox(inbox);
    let actions = &mut project.world.intake();
    let open = runner
        .drive(&OPERATOR, &start.start.id, actions)
        .await
        .unwrap();
    let question = open.progress.question.unwrap();
    assert!(matches!(question.place, Place::Inbox(_)), "{question:?}");
}

#[tokio::test]
async fn a_reader_gets_the_bead_its_open_blockers_and_the_comments_only() {
    let project = Project::new(Remote::Missing);
    project.world.link("t-1", "");
    project.world.link("t-2", "");
    project.world.link("t-3", "");
    project.world.link("t-4", "");
    project.world.set(|facts| {
        for (at, title) in [(1, "Open blocker"), (2, "Old blocker"), (3, "Other issue")] {
            facts.beads[at].title = title.to_owned();
            facts.beads[at].description = Some("Text of another issue".to_owned());
        }
        facts.beads[2].status = BeadStatus::Closed;
        let first = &mut facts.beads[0];
        first.acceptance_criteria = Some(format!("The key {SECRET} works"));
        first.dependencies = Some(vec![
            dependency("t-1", "t-2", DepKind::Blocks),
            dependency("t-1", "t-3", DepKind::Blocks),
        ]);
        facts.comments = (0..4)
            .map(|n| Comment {
                id: n.to_string(),
                issue_id: BeadId::new("t-1"),
                author: "Bob".to_owned(),
                text: format!("comment {n} {}", "x".repeat(9 * 1024)),
                created_at: at(n),
            })
            .collect();
    });
    let done = project
        .play(&examples::requirements(), Fact::Bead, "t-1")
        .await;
    assert_eq!(done.progress.state, State::Completed);
    let prompt = project.world.set(|facts| facts.prompts.remove(0));
    for part in [
        "The description",
        "The key [hidden] works",
        "- t-2 (open): Open blocker",
        "(2 older entries are not in this text.)",
        "comment 2",
        "comment 3",
    ] {
        assert!(prompt.contains(part), "{part}: {prompt}");
    }
    for part in ["Old blocker", "Other issue", "Text of another", "comment 1"] {
        assert!(!prompt.contains(part), "{part}");
    }

    // A reader never judges a part of a bead.
    project
        .world
        .set(|facts| facts.beads[0].design = Some("x".repeat(40 * 1024)));
    let open = project
        .play(&examples::requirements(), Fact::Bead, "t-1")
        .await;
    assert_eq!(open.progress.state, State::Decision);
    assert!(reason(&open).contains("t-1"), "{}", reason(&open));
    assert!(project.world.set(|facts| facts.prompts.is_empty()));
}

#[tokio::test]
async fn a_result_that_is_not_valid_is_never_a_clear_bead() {
    let project = Project::new(Remote::Missing);
    project.world.link("t-1", "");
    let other =
        r#"{"operation":"00000000-0000-4000-8000-000000000001","clear":true,"summary":"x"}"#;
    project.world.set(|facts| {
        facts.status = ReaderStatus::Ended;
        facts.answers = [Answer::Nothing, Answer::Text("{"), Answer::Text(other)].into();
    });
    let open = project
        .play(&examples::requirements(), Fact::Bead, "t-1")
        .await;
    assert_eq!(open.progress.state, State::Decision);
    let reasons: Vec<_> = open.progress.attempts.iter().map(|a| &a.outcome).collect();
    for (outcome, part) in
        reasons
            .iter()
            .zip(["gave no result", "no valid result", "another operation"])
    {
        assert!(
            matches!(outcome, Some(Outcome::Failed(FailureKind::Trouble, why)) if why.contains(part)),
            "{outcome:?}"
        );
    }
}

#[tokio::test]
async fn a_new_driver_finds_the_reader_of_the_operation() {
    let project = Project::new(Remote::Missing);
    project.world.link("t-1", "");
    project
        .world
        .set(|facts| facts.answers = [Answer::Nothing].into());
    let start = project
        .begin(&examples::requirements(), Fact::Bead, "t-1")
        .await
        .unwrap();
    let id = start.start.id.clone();
    let (store, world, key) = (project.store.clone(), project.world.clone(), id.clone());
    let task = tokio::spawn(async move {
        let actions = &mut world.intake();
        let _ = Runner::for_tests(store)
            .drive(&OPERATOR, &key, actions)
            .await;
    });
    while project.store.status(&id).unwrap().progress.state != State::Waiting {
        tokio::task::yield_now().await;
    }
    task.abort();
    let _ = task.await;
    let operation = project.store.status(&id).unwrap().progress.outstanding;
    project.world.set(|facts| {
        let reader = facts.readers.get_mut(&operation.unwrap()).unwrap();
        reader.result = Some(Ok(serde_json::json!({
            "operation": operation, "clear": true, "summary": "A page",
        })
        .to_string()));
    });
    beadmux_testutil::until_free_async(async || {
        let runner = Runner::for_tests(project.store.clone());
        runner.resume(&OPERATOR, &id).await.ok()
    })
    .await;
    let done = project.drive(&id).await;
    assert_eq!(done.progress.state, State::Completed, "{done:?}");
    assert_eq!(done.progress.attempts.len(), 1);
    assert_eq!(project.world.set(|facts| facts.prompts.len()), 1);
}

#[tokio::test]
async fn a_dialog_waits_for_the_operator_and_an_idle_reader_does_not_wait_forever() {
    let project = Project::new(Remote::Missing);
    project.world.link("t-1", "");
    project.world.set(|facts| {
        facts.answers = [Answer::Nothing].into();
        facts.status = ReaderStatus::Dialog;
    });
    let start = project
        .begin(&examples::requirements(), Fact::Bead, "t-1")
        .await
        .unwrap();
    let mut voyage = start;
    let operation = Uuid::new_v4();
    voyage.progress.outstanding = Some(operation);
    let action = catalog::find("read-bead").unwrap();
    let mut intake = project.world.intake();
    let first = intake.launch(&voyage, action, None).await;
    assert!(matches!(first.outcome, Outcome::Waiting(_)));
    let dialog = intake.poll(&voyage, action).await;
    assert!(matches!(dialog.outcome, Outcome::Dialog(_)));
    project
        .world
        .set(|facts| facts.readers.get_mut(&operation).unwrap().status = ReaderStatus::Idle);
    tokio::time::pause();
    let idle = intake.poll(&voyage, action).await;
    assert!(matches!(idle.outcome, Outcome::Waiting(_)));
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    let ended = intake.poll(&voyage, action).await;
    assert!(matches!(
        ended.outcome,
        Outcome::Failed(FailureKind::Trouble, _)
    ));
    assert_eq!(project.world.set(|facts| facts.stopped.len()), 1);
}

#[tokio::test]
async fn a_course_with_another_action_cannot_start_for_real() {
    let project = Project::new(Remote::Has);
    let refused = project.begin(&examples::local(), Fact::Bead, "t-1").await;
    assert!(
        matches!(refused, Err(CourseError::Unavailable("implement"))),
        "{refused:?}"
    );
    assert!(project.store.snapshots().unwrap().is_empty());
}
