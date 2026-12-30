//! The tests of the publishing with a local bare remote behind a fake `ssh`
//! program, and with a fake `gh`. No test uses the network.

use std::sync::Mutex;

use beadmux_beads::{BeadStatus, BeadsError};
use chrono::TimeZone;

use super::*;
use crate::decisions::memory::{MemoryBackend, Op};
use crate::delegate::deliver::record::{
    CheckEvidence, CheckResult, Finding, FindingState, ReviewEvidence, ReviewState, Severity,
};
use crate::delegate::deliver::{IntegrationInput, NotReadyReason, integrate, prepare};
use crate::delegate::run::{
    BeadEntry, BeadState, NewRun, RunAgent, RunLimits, RunMode, RunRecord, RunScope, RunState,
};
use crate::pull_request::{Call, Finished, Program, PullRequestError};

const URL: &str = "git@github.test:acme/app.git";

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 29, 10, minute, 0).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{text}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A pull request of the fake GitHub.
#[derive(Debug, Clone, PartialEq)]
struct FakePull {
    number: u64,
    state: &'static str,
    base: String,
    head: String,
    title: String,
    body: String,
}

#[derive(Default)]
struct GitHub {
    pulls: Vec<FakePull>,
    calls: Vec<String>,
    /// The next call with this word fails and does nothing.
    fail: Option<&'static str>,
    /// The next `pr create` does its work, but `bdm` gets no result.
    lose_create: bool,
    /// Runs one time, at the next `pr list`.
    at_list: Option<Box<dyn FnOnce() + Send>>,
}

/// Runs the real git with the fake `ssh`, and answers `gh` itself. The
/// variable `GIT_SSH_COMMAND` wins over the configuration, so a variable of
/// the caller cannot give the tests a real connection.
struct Fake {
    ssh: PathBuf,
    github: Mutex<GitHub>,
}

impl Fake {
    fn gh(&self, call: &Call) -> std::result::Result<Finished, PullRequestError> {
        let line = call.shown();
        let mut github = self.github.lock().unwrap();
        github.calls.push(line.clone());
        let args: Vec<&str> = call.args.iter().map(|a| a.to_str().unwrap()).collect();
        let value = |name: &str| {
            let found = args.iter().find_map(|arg| arg.strip_prefix(name));
            found.unwrap_or_else(|| panic!("no {name} in {line}"))
        };
        let ok = |stdout: String| {
            Ok(Finished {
                success: true,
                code: Some(0),
                stdout,
                stderr: String::new(),
            })
        };
        if github.fail.is_some_and(|word| line.contains(word)) {
            github.fail = None;
            return Ok(Finished {
                code: Some(1),
                stderr: "HTTP 502".to_owned(),
                ..Finished::default()
            });
        }
        let url = |number| format!("https://github.test/acme/app/pull/{number}");
        match (args[0], args[1]) {
            ("pr", "list") => {
                assert_eq!(value("--repo="), "github.test/acme/app");
                if let Some(run) = github.at_list.take() {
                    run();
                }
                let pulls: Vec<_> = github
                    .pulls
                    .iter()
                    .rev()
                    .filter(|pull| pull.head == value("--head="))
                    .map(|pull| {
                        serde_json::json!({
                            "number": pull.number, "url": url(pull.number),
                            "state": pull.state, "headRefName": pull.head,
                            "baseRefName": pull.base, "isCrossRepository": false,
                        })
                    })
                    .collect();
                ok(serde_json::to_string(&pulls).unwrap())
            }
            ("pr", "create") => {
                assert_eq!(value("--repo="), "github.test/acme/app");
                let number = github.pulls.len() as u64 + 1;
                github.pulls.push(FakePull {
                    number,
                    state: "OPEN",
                    base: value("--base=").to_owned(),
                    head: value("--head=").to_owned(),
                    title: value("--title=").to_owned(),
                    body: std::fs::read_to_string(value("--body-file=")).unwrap(),
                });
                if std::mem::take(&mut github.lose_create) {
                    return Err(PullRequestError::Timeout {
                        command: line,
                        secs: 60,
                    });
                }
                ok(format!("{}\n", url(number)))
            }
            ("api", "--method=PATCH") => {
                assert_eq!(value("--hostname="), "github.test");
                let number: u64 = value("repos/acme/app/pulls/").parse().unwrap();
                let text = std::fs::read_to_string(value("--input=")).unwrap();
                let new: serde_json::Value = serde_json::from_str(&text).unwrap();
                let pull = github.pulls.iter_mut().find(|p| p.number == number);
                let pull = pull.unwrap();
                pull.title = new["title"].as_str().unwrap().to_owned();
                pull.body = new["body"].as_str().unwrap().to_owned();
                ok(String::new())
            }
            _ => panic!("unexpected call: {line}"),
        }
    }
}

impl Runner for Fake {
    async fn run(&self, call: &Call) -> std::result::Result<Finished, PullRequestError> {
        match call.program {
            Program::Gh => self.gh(call),
            _ => {
                let output = std::process::Command::new("git")
                    .args(&call.args)
                    .current_dir(&call.dir)
                    .env("GIT_SSH_COMMAND", &self.ssh)
                    .env("GIT_SSH_VARIANT", "ssh")
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env_remove("GIT_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .output()
                    .unwrap();
                Ok(Finished {
                    success: output.status.success(),
                    code: output.status.code(),
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                })
            }
        }
    }
}

/// A project with two worker branches, an integrated proposal with complete
/// evidence, and the bare remote `acme/app.git`.
struct World {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    remote: PathBuf,
    main: String,
    runs: RunStore,
    beads: MemoryBackend,
    fake: Fake,
    sessions: Vec<AgentSession>,
    checks: Vec<CheckConfig>,
    run: String,
}

impl World {
    async fn new() -> Self {
        Self::with(true).await
    }

    async fn with(authorized: bool) -> Self {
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
            &format!(
                "echo call >> '{place}/ssh.log'\n\
                 if [ -e '{place}/down' ]; then echo 'the network is down' >&2; exit 255; fi\n\
                 for last; do :; done\ncd '{place}/remotes' && exec sh -c \"$last\"\n"
            ),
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
        let main = git(&root, &["rev-parse", "HEAD"]);
        git(
            &root,
            &["push", "-q", remote.to_str().unwrap(), "main:main"],
        );
        let mut world = Self {
            _dir: dir,
            runs: RunStore::new(base.join("runs")),
            beads: MemoryBackend::new(),
            fake: Fake {
                ssh,
                github: Mutex::default(),
            },
            sessions: Vec::new(),
            checks: vec![CheckConfig {
                name: "test".to_owned(),
                command: vec!["cargo".to_owned(), "test".to_owned()],
                required: true,
                timeout_secs: 60,
                project: None,
            }],
            run: String::new(),
            base,
            root,
            remote,
            main,
        };
        world.start(authorized).await;
        world
    }

    async fn start(&mut self, authorized: bool) {
        for id in ["a", "b"] {
            self.beads.add_task(id, &format!("Bead {id} for @octocat"));
            let tree = self.base.join("trees").join(id);
            let (path, branch) = (tree.to_str().unwrap(), format!("bead/{id}"));
            let args = ["worktree", "add", "-q", "-b", &branch, path, "main"];
            git(&self.root, &args);
            let session = serde_json::json!({
                "name": format!("bdm-{id}"), "bead_id": id, "agent": "claude",
                "workdir": path, "agent_session_id": null,
                "created_at": "2026-12-29T09:00:00Z",
                "worktree": {"path": path, "branch": branch},
                "start_commit": self.main,
            });
            self.sessions.push(serde_json::from_value(session).unwrap());
            self.commit(id, "Fixes #1");
        }
        let new = |mode, source_run| NewRun {
            mode,
            source_run,
            goal: "Make the parser fast.".to_owned(),
            scope: RunScope::default(),
            limits: RunLimits {
                max_workers: 1,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: self.root.clone(),
            routing: None,
        };
        let source = self.runs.create(new(RunMode::Implement, None), at(0));
        let source = source.unwrap().id;
        let entries = ["a", "b"].map(|id| {
            let mut entry = BeadEntry::new(BeadState::Verified, at(0));
            entry.session = Some(format!("bdm-{id}"));
            entry.branch = Some(format!("bead/{id}"));
            entry.commit = Some(self.head(id));
            (id.to_owned(), entry)
        });
        let source = self
            .runs
            .update(&source, at(0), |run| {
                run.state = RunState::HandedOff;
                run.beads.extend(entries);
                Ok(run.clone())
            })
            .unwrap();
        let beads: Vec<_> = ["a", "b"]
            .map(|id| self.beads.bead(&BeadId::new(id)).unwrap().bead)
            .into();
        let mut proposal = prepare(&self.fake, &source, &[], &beads, "main")
            .await
            .unwrap();
        if authorized {
            let authority = authorize(&self.fake, &self.root, "origin", "main").await;
            proposal.authority = Some(authority.unwrap());
        }
        let run = new(RunMode::Deliver, Some(source.id));
        let run = self.runs.create(run, at(1)).unwrap();
        self.store().create(&run, proposal, at(1)).unwrap();
        self.run = run.id;
        self.integrate().await;
        self.evidence();
    }

    fn store(&self) -> ProposalStore {
        ProposalStore::new(&self.runs)
    }

    fn proposal(&self) -> ProposalRecord {
        self.store().load(&self.run).unwrap()
    }

    fn edit(&self, change: impl FnOnce(&mut ProposalRecord)) {
        let result = self.store().update(&self.run, at(2), |record| {
            change(record);
            Ok(())
        });
        result.unwrap();
    }

    fn edit_run(&self, change: impl FnOnce(&mut RunRecord)) {
        let result = self.runs.update(&self.run, at(2), |run| {
            change(run);
            Ok(())
        });
        result.unwrap();
    }

    fn commit(&self, bead: &str, subject: &str) -> String {
        let tree = self.base.join("trees").join(bead);
        let file = tree.join(format!("{bead}.txt"));
        let old = std::fs::read_to_string(&file).unwrap_or_default();
        std::fs::write(&file, old + subject + "\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", subject]);
        self.head(bead)
    }

    fn head(&self, bead: &str) -> String {
        git(
            &self.root,
            &["rev-parse", &format!("refs/heads/bead/{bead}")],
        )
    }

    /// Verifies the present commits and makes the combined revision.
    async fn integrate(&self) -> String {
        let heads = ["a", "b"].map(|id| self.head(id));
        self.edit(|record| {
            for (bead, head) in record.beads.iter_mut().zip(heads) {
                bead.verified = head;
            }
        });
        let input = IntegrationInput {
            sessions: &self.sessions,
            always_permitted: &[],
        };
        let report = integrate(&self.fake, &self.runs, &self.run, &input, at(2)).await;
        report.unwrap().proposal.head.unwrap()
    }

    /// Records a review and a check of the present head that passed.
    fn evidence(&self) {
        self.edit(|record| {
            let commit = record.head.clone().unwrap();
            let session = format!("bdm-review-{}", record.reviews.len() + 1);
            record.reviews.push(ReviewEvidence {
                session,
                agent: "codex".to_owned(),
                model: None,
                pull_request: None,
                base: record.base.commit.clone(),
                commit: commit.clone(),
                state: ReviewState::Completed,
                result: None,
                started_at: at(2),
                ended_at: Some(at(2)),
            });
            record.checks.push(CheckEvidence {
                name: "test".to_owned(),
                command: vec!["cargo".to_owned(), "test".to_owned()],
                required: true,
                commit,
                session: "bdm-checks-1".to_owned(),
                sandbox: "bubblewrap".to_owned(),
                result: CheckResult::Passed,
                duration_ms: None,
                output: Some("SECRET OUTPUT".to_owned()),
                recorded_at: at(2),
            });
        });
    }

    fn publisher(&self) -> Publisher<'_, Fake, MemoryBackend> {
        Publisher {
            runner: &self.fake,
            runs: &self.runs,
            beads: &self.beads,
        }
    }

    fn input(&self) -> PublishInput<'_> {
        PublishInput {
            checks: &self.checks,
            sessions: &self.sessions,
        }
    }

    /// One publish. The target branch of the remote never changes, and the
    /// record keeps the error of the last try.
    async fn publish(&self) -> Result<PublishReport> {
        let head = self.proposal().head;
        let result = self
            .publisher()
            .publish(&self.run, &self.input(), at(5))
            .await;
        assert_eq!(self.remote_head("main").as_ref(), Some(&self.main));
        let after = self.proposal();
        assert_eq!(after.head, head);
        if let Ok(report) = &result {
            assert_eq!(report.proposal, after);
        }
        result
    }

    /// A publish that works: the pull request, created, pushed.
    async fn done(&self) -> (u64, bool, bool) {
        let report = self.publish().await.unwrap();
        let publication = &report.proposal.publication;
        let head = report.proposal.head.as_ref();
        assert_eq!(publication.pushed.as_ref(), head);
        assert_eq!(publication.described.as_ref(), head);
        assert_eq!(publication.error, None);
        assert_eq!(self.remote_head(&report.proposal.branch).as_ref(), head);
        match report.result {
            Published::Done {
                pull_request,
                created,
                pushed,
                failed_comments,
            } => {
                assert_eq!(failed_comments, []);
                assert_eq!(publication.pull_request.as_ref(), Some(&pull_request));
                assert_eq!(publication.commented, ["a", "b"]);
                (pull_request.number, created, pushed)
            }
            Published::Held(hold) => panic!("{hold:?}"),
        }
    }

    async fn refused(&self) -> DelegateError {
        self.publish().await.unwrap_err()
    }

    async fn held(&self) -> Hold {
        let report = self.publish().await.unwrap();
        let Published::Held(hold) = report.result else {
            panic!("{:?}", report.result);
        };
        assert_eq!(report.proposal.holds, std::slice::from_ref(&hold));
        assert_eq!(hold.kind, HoldKind::PullRequestClosed);
        hold
    }

    fn remote_head(&self, branch: &str) -> Option<String> {
        let name = format!("refs/heads/{branch}");
        let text = git(
            &self.remote,
            &["for-each-ref", "--format=%(objectname)", &name],
        );
        Some(text).filter(|text| !text.is_empty())
    }

    /// The numbers of the remote calls of git and of `gh`.
    fn remote_calls(&self) -> (usize, usize) {
        let log = std::fs::read_to_string(self.base.join("ssh.log"));
        let ssh = log.unwrap_or_default().lines().count();
        (ssh, self.github(|github| github.calls.len()))
    }

    fn github<T>(&self, change: impl FnOnce(&mut GitHub) -> T) -> T {
        change(&mut self.fake.github.lock().unwrap())
    }

    fn pulls(&self) -> Vec<FakePull> {
        self.github(|github| github.pulls.clone())
    }

    fn comments(&self) -> [Vec<String>; 2] {
        ["a", "b"].map(|id| self.beads.comment_texts(&BeadId::new(id)))
    }
}

fn open_finding(record: &mut ProposalRecord) {
    let review = record.reviews.last().unwrap();
    let finding = Finding {
        id: 1,
        review: review.session.clone(),
        commit: review.commit.clone(),
        bead: None,
        severity: Severity::High,
        text: "A problem.".to_owned(),
        state: FindingState::Open,
    };
    record.findings.push(finding);
}

const COMMENT: &str = "PR: https://github.test/acme/app/pull/1";

#[tokio::test]
async fn a_local_only_run_makes_the_summary_and_no_remote_call() {
    let w = World::with(false).await;
    let report = w.publisher().summary(&w.run, &w.input()).await.unwrap();
    assert!(report.verdict.is_ready());
    assert_eq!(
        report.path,
        w.base.join("runs").join(&w.run).join("summary.md")
    );
    let text = std::fs::read_to_string(&report.path).unwrap();
    assert!(text.starts_with("# Make the parser fast."), "{text}");
    assert!(text.ends_with(&report.summary.body));
    let record = w.proposal();
    // The two worker commits, and one merge that belongs to no bead.
    let merge = &record.head.as_ref().unwrap()[..12];
    assert!(text.contains(&format!("of no bead: `{merge}`")), "{text}");
    for part in ["Bead a for @ octocat", "Fixes # 1", "has no expected paths"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("SECRET"));
    assert!(!text.contains(w.base.to_str().unwrap()), "{text}");

    let err = w.refused().await;
    assert!(matches!(err, DelegateError::NotAuthorized { .. }), "{err}");
    assert_eq!(w.remote_calls(), (0, 0));
    assert_eq!(w.proposal(), record);
}

#[tokio::test]
async fn a_publish_pushes_the_commit_opens_one_pull_request_and_comments_one_time() {
    let w = World::new().await;
    assert_eq!(w.remote_calls(), (0, 0));
    let refs = git(&w.root, &["for-each-ref"]);
    assert_eq!(w.done().await, (1, true, true));
    let pulls = w.pulls();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].base, "main");
    assert_eq!(pulls[0].head, format!("bdm-deliver/{}", w.run));
    assert_eq!(pulls[0].title, "Make the parser fast.");
    assert!(pulls[0].body.contains("- State: ready\n"));
    assert!(!pulls[0].body.contains("SECRET"));
    assert_eq!(w.comments(), [[COMMENT], [COMMENT]]);
    // No local ref changes, and the remote has no other branch.
    assert_eq!(git(&w.root, &["for-each-ref"]), refs);
    let remote = git(&w.remote, &["for-each-ref", "--format=%(refname)"]);
    assert_eq!(remote.lines().count(), 2);

    // Nothing is left to push.
    assert_eq!(w.done().await, (1, false, false));
    assert_eq!(w.pulls(), pulls);
    assert_eq!(w.comments(), [[COMMENT], [COMMENT]]);
}

#[tokio::test]
async fn a_changed_remote_gives_no_remote_call() {
    let w = World::new().await;
    let other = "git@github.test:evil/app.git";
    let rewrite = "url.git@github.test:evil/.pushInsteadOf";
    let changes: [(&str, &str, &str); 4] = [
        ("remote.origin.url", other, URL),
        ("remote.origin.pushurl", other, ""),
        (rewrite, "git@github.test:acme/", ""),
        (
            "url.git@github.test:evil/.insteadOf",
            "git@github.test:acme/",
            "",
        ),
    ];
    for (key, value, old) in changes {
        git(&w.root, &["config", key, value]);
        let err = w.refused().await;
        assert!(matches!(err, DelegateError::RemoteChanged { .. }), "{err}");
        assert!(err.to_string().contains("evil/app.git"), "{err}");
        assert_eq!(w.proposal().publication.error, Some(err.to_string()));
        if old.is_empty() {
            git(&w.root, &["config", "--unset", key]);
        } else {
            git(&w.root, &["config", key, old]);
        }
    }
    // A second push URL next to the authorized one.
    git(&w.root, &["config", "remote.origin.pushurl", URL]);
    git(
        &w.root,
        &["config", "--add", "remote.origin.pushurl", other],
    );
    let err = w.refused().await;
    assert!(matches!(err, DelegateError::RemoteChanged { .. }), "{err}");
    git(&w.root, &["config", "--unset-all", "remote.origin.pushurl"]);
    git(&w.root, &["remote", "rename", "origin", "old"]);
    let err = w.refused().await;
    assert!(matches!(err, DelegateError::PublishTarget { .. }), "{err}");
    assert_eq!(w.remote_calls(), (0, 0));

    git(&w.root, &["remote", "rename", "old", "origin"]);
    assert_eq!(w.done().await, (1, true, true));
}

#[tokio::test]
async fn a_proposal_that_is_not_ready_or_a_paused_run_gives_no_remote_call() {
    let mut w = World::new().await;
    let names = |err: DelegateError| match err {
        DelegateError::ProposalNotReady { reasons } => {
            reasons.iter().map(NotReadyReason::name).collect::<Vec<_>>()
        }
        err => panic!("{err}"),
    };
    w.edit(open_finding);
    assert_eq!(names(w.refused().await), ["finding_open"]);
    w.edit(|record| record.findings.clear());

    // The operator changed the checks.
    let checks = std::mem::take(&mut w.checks);
    assert_eq!(names(w.refused().await), ["no_required_check"]);
    w.checks = checks;

    let decision = w.beads.add_task("d", "Which API?");
    w.beads.change(&decision, |meta| {
        meta.bead.issue_type = "decision".to_owned();
        meta.bead.labels = vec!["bdm-decision".to_owned()];
    });
    w.edit(|record| record.decisions.push("d".to_owned()));
    assert_eq!(names(w.refused().await), ["decision_open"]);
    w.edit(|record| record.decisions.clear());

    // An open question that names the run counts without a finding. After it
    // was withdrawn, it counts only while a finding waits for it.
    let id = BeadId::new("d");
    let set = |data: serde_json::Value| {
        w.beads.change(&id, |meta| {
            meta.metadata = Some(serde_json::json!({"bdm_decision": data}));
        });
    };
    set(serde_json::json!({"v": 1, "run": w.run}));
    assert_eq!(names(w.refused().await), ["decision_open"]);
    w.edit(open_finding);
    w.edit(|record| {
        record.decisions.push("d".to_owned());
        record.findings[0].state = FindingState::Disputed {
            decision: "d".to_owned(),
        };
    });
    let closure = serde_json::json!({"outcome": "withdrawn", "at": at(2)});
    set(serde_json::json!({"v": 1, "run": w.run, "closure": closure}));
    let closed = |meta: &mut beadmux_beads::MetaBead| meta.bead.status = BeadStatus::Closed;
    w.beads.change(&id, closed);
    let disputed = ["finding_disputed", "decision_open"];
    assert_eq!(names(w.refused().await), disputed);
    let runs = &w.runs;
    let facts = ProposalFacts::load(&w.fake, runs, &w.beads, &w.run).await;
    let mut facts = facts.unwrap();
    facts.decisions[0].disputed = false;
    facts.proposal.findings.clear();
    assert!(facts.verdict(&w.checks).is_ready());
    w.edit(|record| {
        record.findings.clear();
        record.decisions.clear();
    });

    // The worker made a commit after the verify.
    let old = w.head("a");
    w.commit("a", "later");
    assert_eq!(names(w.refused().await), ["branch_moved"]);
    git(&w.base.join("trees/a"), &["reset", "-q", "--hard", &old]);

    // Somebody moved the proposal branch.
    let (branch, head) = (w.proposal().branch, w.proposal().head.unwrap());
    let name = format!("refs/heads/{branch}");
    git(&w.root, &["update-ref", &name, &w.main]);
    let err = w.refused().await;
    assert!(matches!(err, DelegateError::ProposalMoved { .. }), "{err}");
    git(&w.root, &["update-ref", &name, &head]);

    w.edit_run(|run| run.state = RunState::Paused);
    assert!(matches!(w.refused().await, DelegateError::RunPaused { .. }));
    w.edit_run(|run| run.state = RunState::HandedOff);
    assert!(matches!(w.refused().await, DelegateError::RunEnded { .. }));
    assert_eq!(w.remote_calls(), (0, 0));

    w.edit_run(|run| run.state = RunState::Active);
    assert_eq!(w.done().await, (1, true, true));
}

#[tokio::test]
async fn the_verdict_counts_again_just_before_the_push() {
    let w = World::new().await;
    let (store, id) = (w.store(), w.run.clone());
    let change = move || {
        let result = store.update(&id, at(3), |record| {
            open_finding(record);
            Ok(())
        });
        result.unwrap();
    };
    w.github(|github| github.at_list = Some(Box::new(change)));
    let err = w.refused().await;
    assert!(
        matches!(err, DelegateError::ProposalNotReady { .. }),
        "{err}"
    );
    let record = w.proposal();
    assert_eq!(w.remote_head(&record.branch), None);
    assert_eq!(record.publication.pushed, None);
    assert_eq!(w.pulls(), []);
}

#[tokio::test]
async fn a_bead_that_is_not_verified_gives_no_remote_call() {
    let w = World::new().await;
    let set = |state| {
        w.edit_run(|run| {
            run.beads
                .insert("a".to_owned(), BeadEntry::new(state, at(2)));
        });
    };
    let names = |err: DelegateError| match err {
        DelegateError::ProposalNotReady { reasons } => {
            reasons.iter().map(NotReadyReason::name).collect::<Vec<_>>()
        }
        err => panic!("{err}"),
    };
    for (state, name) in [
        (BeadState::Failed, "bead_failed"),
        (BeadState::Escalated, "bead_escalated"),
        (BeadState::Manual, "bead_manual"),
    ] {
        set(state);
        assert_eq!(names(w.refused().await), [name]);
        assert_eq!(w.remote_calls(), (0, 0));
    }

    // The bead changes after the first verdict, just before the push.
    set(BeadState::Verified);
    let (runs, id) = (w.runs.clone(), w.run.clone());
    let change = move || {
        let result = runs.update(&id, at(3), |run| {
            run.beads.get_mut("a").unwrap().state = BeadState::Escalated;
            Ok(())
        });
        result.unwrap();
    };
    w.github(|github| github.at_list = Some(Box::new(change)));
    assert_eq!(names(w.refused().await), ["bead_escalated"]);
    assert_eq!(w.remote_head(&w.proposal().branch), None);
    assert_eq!(w.pulls(), []);

    set(BeadState::Verified);
    assert_eq!(w.done().await, (1, true, true));
}

#[tokio::test]
async fn a_failed_push_and_a_failed_gh_call_give_one_pull_request_after_a_retry() {
    let w = World::new().await;
    let branch = w.proposal().branch;
    let error = || w.proposal().publication.error.unwrap();

    std::fs::write(w.base.join("down"), "").unwrap();
    w.refused().await;
    assert!(error().contains("the network is down"), "{}", error());
    std::fs::remove_file(w.base.join("down")).unwrap();

    // The remote refuses the push itself.
    let hook = w.remote.join("hooks/pre-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    script(&hook, "echo 'no pushes today' >&2\nexit 1\n");
    w.refused().await;
    assert!(error().contains("no pushes today"), "{}", error());
    assert_eq!(w.remote_head(&branch), None);
    assert_eq!(w.proposal().publication.pushed, None);
    std::fs::remove_file(&hook).unwrap();

    w.github(|github| github.fail = Some("pr list"));
    w.refused().await;
    assert!(error().contains("HTTP 502"), "{}", error());
    assert_eq!(w.remote_head(&branch), None);

    w.github(|github| github.fail = Some("pr create"));
    w.refused().await;
    let record = w.proposal();
    assert_eq!(record.publication.pushed, record.head);
    assert_eq!(record.publication.pull_request, None);
    assert_eq!(w.pulls(), []);

    // GitHub made the pull request, but bdm does not know it.
    w.github(|github| github.lose_create = true);
    w.refused().await;
    assert_eq!(w.proposal().publication.pull_request, None);
    assert_eq!(w.pulls().len(), 1);

    w.github(|github| github.fail = Some("api"));
    w.refused().await;
    let record = w.proposal().publication;
    assert_eq!(record.pull_request.unwrap().number, 1);
    assert_eq!(record.described, None);

    assert_eq!(w.done().await, (1, false, false));
    assert_eq!(w.pulls().len(), 1);
    assert_eq!(w.comments(), [[COMMENT], [COMMENT]]);
}

#[tokio::test]
async fn a_later_commit_uses_the_same_authorization_and_pull_request_when_it_is_ready() {
    let w = World::new().await;
    assert_eq!(w.done().await, (1, true, true));
    let old = w.proposal().head;

    w.commit("a", "The fix");
    let new = w.integrate().await;
    let err = w.refused().await;
    assert!(
        matches!(err, DelegateError::ProposalNotReady { .. }),
        "{err}"
    );
    let branch = w.proposal().branch;
    assert_eq!(w.remote_head(&branch), old);

    w.evidence();
    assert_eq!(w.done().await, (1, false, true));
    assert_eq!(w.remote_head(&branch).as_ref(), Some(&new));
    let pulls = w.pulls();
    assert_eq!(pulls.len(), 1);
    assert!(pulls[0].body.contains(&format!("- Commit: `{new}`")));
    assert!(pulls[0].body.contains("The fix"));
    assert_eq!(w.comments(), [[COMMENT], [COMMENT]]);
}

#[tokio::test]
async fn a_remote_proposal_branch_with_other_commits_is_not_overwritten() {
    let w = World::new().await;
    let record = w.proposal();
    let (head, branch) = (record.head.unwrap(), record.branch);
    let name = format!("refs/heads/{branch}");
    // A commit that the repository does not have, then one that it has.
    let tree = git(&w.remote, &["rev-parse", "main^{tree}"]);
    let foreign = git(
        &w.remote,
        &[
            "-c",
            "user.name=x",
            "-c",
            "user.email=x@example.com",
            "commit-tree",
            &tree,
            "-p",
            "main",
            "-m",
            "foreign",
        ],
    );
    git(&w.remote, &["update-ref", &name, &foreign]);
    for step in 0..2 {
        if step == 1 {
            git(&w.root, &["fetch", "-q", w.remote.to_str().unwrap(), &name]);
        }
        match w.refused().await {
            DelegateError::RemoteBranchMoved { found, .. } => assert_eq!(found, foreign),
            err => panic!("{err}"),
        }
        assert_eq!(w.remote_head(&branch).as_ref(), Some(&foreign));
    }
    assert_eq!(w.pulls(), []);

    // An older commit of the proposal is no problem.
    git(&w.remote, &["update-ref", &name, &w.main]);
    assert_eq!(w.done().await, (1, true, true));
    assert_eq!(w.remote_head(&branch), Some(head));
}

#[tokio::test]
async fn a_closed_pull_request_gives_a_hold_until_it_is_open_again() {
    let w = World::new().await;
    w.done().await;
    let old = w.proposal().head;
    let state = |state| w.github(|github| github.pulls[0].state = state);

    state("CLOSED");
    w.commit("a", "The fix");
    w.integrate().await;
    w.evidence();
    let hold = w.held().await;
    assert!(hold.detail.contains("/pull/1"), "{}", hold.detail);
    // The hold stays the same, and nothing goes to the remote.
    assert_eq!(w.held().await, hold);
    assert_eq!(w.remote_head(&w.proposal().branch), old);
    assert_eq!(w.pulls().len(), 1);
    // The integration does not remove this hold.
    w.integrate().await;
    assert_eq!(w.proposal().holds, [hold]);

    state("OPEN");
    assert_eq!(w.done().await, (1, false, true));
    assert_eq!(w.proposal().holds, []);

    state("MERGED");
    assert!(w.held().await.detail.contains("is merged"));
    assert_eq!(w.pulls().len(), 1);
}

#[tokio::test]
async fn a_pull_request_to_another_branch_or_an_unknown_one_is_refused() {
    let w = World::new().await;
    w.done().await;
    w.github(|github| github.pulls[0].base = "release".to_owned());
    let err = w.refused().await;
    assert!(
        matches!(err, DelegateError::PullRequestTarget { .. }),
        "{err}"
    );
    let pull = w.github(|github| github.pulls.remove(0));
    let err = w.refused().await;
    assert!(
        matches!(err, DelegateError::PullRequestGone { .. }),
        "{err}"
    );
    assert_eq!(w.pulls(), []);
    w.github(|github| {
        github.pulls.push(FakePull {
            base: "main".to_owned(),
            ..pull
        });
    });
    assert_eq!(w.done().await, (1, false, false));
}

#[tokio::test]
async fn a_hook_on_the_host_stops_the_push_and_the_operator_can_push() {
    let w = World::new().await;
    let ran = w.base.join("ran");
    assert!(publish_hooks(&w.fake, &w.root).await.unwrap().is_empty());
    let hook = w.root.join(".git/hooks/pre-push");
    script(&hook, &format!("touch '{}'\n", ran.display()));
    let err = w.refused().await;
    let (head, branch) = (w.proposal().head.unwrap(), w.proposal().branch);
    let command = format!("git push origin {head}:refs/heads/{branch}");
    assert!(matches!(err, DelegateError::PublishHooks { .. }), "{err}");
    assert!(err.to_string().contains(&command), "{err}");
    assert!(err.to_string().contains("pre-push"), "{err}");
    assert_eq!(w.remote_head(&branch), None);
    assert!(!ran.exists());

    let refspec = format!("{head}:refs/heads/{branch}");
    git(
        &w.root,
        &["push", "-q", w.remote.to_str().unwrap(), &refspec],
    );
    assert!(ran.exists());
    std::fs::remove_file(&ran).unwrap();
    assert_eq!(w.done().await, (1, true, false));
    assert!(!ran.exists());
}

#[tokio::test]
async fn a_failed_comment_is_a_warning_and_the_next_publish_adds_it() {
    let w = World::new().await;
    // The bead `a` has the comment already.
    w.beads.comment(&BeadId::new("a"), COMMENT).await.unwrap();
    let error = BeadsError::NotFound(BeadId::new("b"));
    w.beads.fail_next(Op::Comment, error);
    let report = w.publish().await.unwrap();
    let Published::Done {
        failed_comments, ..
    } = report.result
    else {
        panic!("{:?}", report.result);
    };
    assert_eq!(failed_comments.len(), 1);
    assert_eq!(failed_comments[0].0, "b");
    assert_eq!(report.proposal.publication.commented, ["a"]);
    assert_eq!(w.done().await, (1, false, false));
    assert_eq!(w.comments(), [[COMMENT], [COMMENT]]);
}

#[tokio::test]
async fn an_authorization_needs_one_usable_push_url_and_a_valid_target() {
    let w = World::new().await;
    let ask = async |remote: &str, target: &str| {
        let result = authorize(&w.fake, &w.root, remote, target).await;
        result.map_err(|err| err.to_string())
    };
    let authority = PublishAuthority {
        remote: "origin".to_owned(),
        url: URL.to_owned(),
        target: "release/1".to_owned(),
    };
    assert_eq!(ask("origin", "release/1").await, Ok(authority));
    let refused = async |remote: &str, target: &str, text: &str| {
        let err = ask(remote, target).await.unwrap_err();
        assert!(err.contains(text), "{err}");
    };
    refused("origin", "-x", "-x").await;
    refused("other", "main", "no such remote").await;
    refused("--all", "main", "no such remote").await;
    let set = |key: &str, value: &str| git(&w.root, &["config", key, value]);
    // The authorized URL is the one that git uses.
    set("url.git@github.test:.insteadOf", "gh:");
    set("remote.short.url", "gh:acme/app");
    let found = ask("short", "main").await.unwrap();
    assert_eq!(found.url, "git@github.test:acme/app");
    // A login does not go to the record or to the message.
    set("remote.login.url", "https://x:secret@github.test/acme/app");
    let err = ask("login", "main").await.unwrap_err();
    assert!(err.contains("a login") && !err.contains("secret"), "{err}");
    // The choices of the start form have the same rules.
    let remotes = publish_remotes(&w.fake, &w.root).await.unwrap();
    let url = |name: &str| {
        let remote = remotes.iter().find(|remote| remote.name == name);
        remote.map(|remote| remote.url.clone())
    };
    assert_eq!(url("origin"), Some(Ok(URL.to_owned())));
    assert_eq!(url("login"), Some(Err(err)));
    assert_eq!(url("other"), None);
    set("remote.local.url", w.remote.to_str().unwrap());
    refused("local", "main", "GitHub repository").await;
    // A remote whose name is the URL would get the push.
    let named = format!("remote.{URL}.url");
    set(&named, "git@github.test:evil/app.git");
    refused("origin", "main", "changes this URL again").await;
    git(&w.root, &["config", "--unset", &named]);
    // git would change the effective URL again on the command line.
    set(
        "url.ssh://git@other.test/.pushInsteadOf",
        "git@github.test:",
    );
    refused("short", "main", "changes this URL again").await;
    assert_eq!(w.remote_calls(), (0, 0));
}

#[test]
fn a_message_has_no_login_of_a_url() {
    for (url, shown) in [
        ("https://x:y@h.test/a/b@c", "https://…@h.test/a/b@c"),
        ("https://h.test/a@b", "https://h.test/a@b"),
        (URL, URL),
    ] {
        assert_eq!(without_login(url), shown);
    }
}
