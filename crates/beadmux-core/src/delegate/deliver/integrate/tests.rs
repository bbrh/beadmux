use std::path::PathBuf;
use std::sync::Mutex;

use beadmux_beads::DepKind;
use beadmux_beads::fake::{bead, dependency};
use chrono::TimeZone;

use super::*;
use crate::delegate::run::{BeadEntry, CheckOutcome, NewRun, RunAgent, RunLimits, RunScope};
use crate::engine::bead::Evidence;
use crate::expected::SessionPaths;
use crate::pull_request::{Call, Finished, PullRequestError, SystemRunner};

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

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Makes a commit that changes `file` in the worktree `dir`.
fn commit(dir: &Path, file: &str, text: &str) -> String {
    write(dir, file, text);
    git(dir, &["add", "--", file]);
    git(dir, &["commit", "-q", "-m", file]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A runner that does `before` one time, before the update of a ref.
struct Watch {
    system: SystemRunner,
    calls: Mutex<Vec<String>>,
    before: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Runner for Watch {
    async fn run(&self, call: &Call) -> std::result::Result<Finished, PullRequestError> {
        let line = call.shown();
        if line.contains(" update-ref ")
            && let Some(before) = self.before.lock().unwrap().take()
        {
            before();
        }
        self.calls.lock().unwrap().push(line);
        self.system.run(call).await
    }
}

/// A repository, the worktrees of workers, and an implement run.
struct World {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    runs: RunStore,
    sessions: Vec<AgentSession>,
    beads: Vec<Bead>,
    runner: Watch,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", ".git/hooks"),
        ] {
            git(&root, &["config", key, value]);
        }
        let hooks = root.join(".git/hooks");
        std::fs::remove_dir_all(&hooks).ok();
        std::fs::create_dir(&hooks).unwrap();
        write(&root, "tracked", "clean\n");
        git(&root, &["add", "tracked"]);
        commit(&root, "shared", "1\n2\n3\n4\n5\n6\n7\n8\n9\n");
        // The operator works in the project root.
        write(&root, "tracked", "changed by the operator\n");
        write(&root, "notes", "of the operator\n");
        Self {
            _dir: dir,
            runs: RunStore::new(base.join("runs")),
            base,
            root,
            sessions: Vec::new(),
            beads: Vec::new(),
            runner: Watch {
                system: SystemRunner::default(),
                calls: Mutex::default(),
                before: Mutex::default(),
            },
        }
    }

    fn tree(&self, id: &str) -> PathBuf {
        self.base.join("trees").join(id)
    }

    /// A worker on the new bead `id` that starts at `from`. Its worktree has
    /// files that are not committed.
    fn worker(&mut self, id: &str, priority: u8, from: &str) -> PathBuf {
        let (tree, branch) = (self.tree(id), format!("bead/{id}"));
        let path = tree.to_str().unwrap();
        git(
            &self.root,
            &["worktree", "add", "-q", "-b", &branch, path, from],
        );
        write(&tree, "tracked", "changed by the worker\n");
        write(&tree, "scratch", id);
        let session = serde_json::json!({
            "name": format!("bdm-{id}"), "bead_id": id, "agent": "claude",
            "workdir": path, "agent_session_id": null,
            "created_at": "2026-12-29T09:00:00Z",
            "worktree": {"path": path, "branch": branch},
            "start_commit": git(&tree, &["rev-parse", "HEAD"]),
        });
        self.sessions.push(serde_json::from_value(session).unwrap());
        let mut entry = bead(id, id);
        entry.priority = priority;
        self.beads.push(entry);
        tree
    }

    fn depends(&mut self, id: &str, on: &str) {
        let entry = self.beads.iter_mut().find(|b| b.id.as_str() == id);
        entry
            .unwrap()
            .dependencies
            .get_or_insert_default()
            .push(dependency(id, on, DepKind::Blocks));
    }

    fn expect_paths(&mut self, id: &str, paths: &[&str]) {
        let paths = paths.iter().map(|path| (*path).to_owned()).collect();
        self.session(id).paths = Some(SessionPaths::new(paths));
    }

    fn session(&mut self, id: &str) -> &mut AgentSession {
        let found = self.sessions.iter_mut().find(|s| s.bead_id == id);
        found.unwrap()
    }

    fn head(&self, branch: &str) -> String {
        git(&self.root, &["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn run(&self, mode: RunMode, source: Option<&RunRecord>) -> RunRecord {
        let new = NewRun {
            mode,
            source_run: source.map(|run| run.id.clone()),
            goal: "Do it.".to_owned(),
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
        self.runs.create(new, at(0)).unwrap()
    }

    /// An implement run that ended with all beads verified.
    fn source(&self) -> RunRecord {
        let run = self.run(RunMode::Implement, None);
        self.runs
            .update(&run.id, at(1), |run| {
                run.state = RunState::HandedOff;
                for session in &self.sessions {
                    let branch = &session.worktree.as_ref().unwrap().branch;
                    let mut entry = BeadEntry::new(BeadState::Verified, at(1));
                    entry.session = Some(session.name.clone());
                    entry.branch = Some(branch.clone());
                    entry.commit = Some(self.head(branch));
                    run.beads.insert(session.bead_id.clone(), entry);
                }
                Ok(run.clone())
            })
            .unwrap()
    }

    async fn prepare(&self, source: &RunRecord, wanted: &[&str]) -> Result<NewProposal> {
        let wanted: Vec<String> = wanted.iter().map(|id| (*id).to_owned()).collect();
        prepare(&self.runner, source, &wanted, &self.beads, "main").await
    }

    /// Starts a deliver run on the beads `wanted` and gives its id.
    async fn deliver(&self, wanted: &[&str]) -> String {
        let source = self.source();
        let new = self.prepare(&source, wanted).await.unwrap();
        let run = self.run(RunMode::Deliver, Some(&source));
        self.store().create(&run, new, at(2)).unwrap();
        run.id
    }

    fn store(&self) -> ProposalStore {
        ProposalStore::new(&self.runs)
    }

    fn proposal(&self, run: &str) -> ProposalRecord {
        self.store().load(run).unwrap()
    }

    /// Records the present head of the session branch as verified.
    fn verify(&self, run: &str, id: &str) {
        let head = self.head(&format!("bead/{id}"));
        self.store()
            .update(run, at(3), |record| {
                let entry = record.beads.iter_mut().find(|b| b.bead == id);
                entry.unwrap().verified = head;
                Ok(())
            })
            .unwrap();
    }

    /// Everything that an integration must not change: the refs without the
    /// proposal, and the state and the files of each worktree.
    fn surroundings(&self) -> Vec<String> {
        let refs = git(
            &self.root,
            &["for-each-ref", "--exclude=refs/heads/bdm-deliver"],
        );
        let mut out = vec![refs, git(&self.root, &["worktree", "list", "--porcelain"])];
        let trees = self.sessions.iter().map(|s| s.workdir.clone());
        for tree in trees.chain([self.root.clone()]) {
            out.push(git(&tree, &["ls-files", "--stage"]));
            let mut files: Vec<PathBuf> = vec![tree];
            while let Some(path) = files.pop() {
                if path.ends_with(".git") {
                    continue;
                }
                if path.is_dir() {
                    let entries = std::fs::read_dir(&path).unwrap();
                    files.extend(entries.map(|entry| entry.unwrap().path()));
                } else {
                    let text = std::fs::read_to_string(&path).unwrap();
                    out.push(format!("{}: {text}", path.display()));
                }
            }
        }
        out.sort();
        out
    }

    async fn try_integrate(&self, run: &str) -> Result<IntegrationReport> {
        let before = self.surroundings();
        let input = IntegrationInput {
            sessions: &self.sessions,
            always_permitted: &["Cargo.lock".to_owned()],
        };
        let result = integrate(&self.runner, &self.runs, run, &input, at(5)).await;
        assert_eq!(self.surroundings(), before);
        result
    }

    /// Integrates, and compares the record, the branch and the report.
    async fn integrate(&self, run: &str) -> IntegrationReport {
        let old = self.proposal(run);
        let report = self.try_integrate(run).await.unwrap();
        let new = &report.proposal;
        assert_eq!(new.beads, self.proposal(run).beads);
        assert_eq!(new.pending, None);
        match &report.result {
            Integration::Moved { from, to } => {
                assert_eq!((from, Some(to)), (&old.head, new.head.as_ref()));
                assert!(new.holds.is_empty());
                assert_eq!(&self.head(&new.branch), to);
            }
            Integration::Unchanged => assert_eq!(new.head, old.head),
            Integration::Held => {
                assert!(!new.holds.is_empty());
                assert_eq!((&new.head, &new.beads), (&old.head, &old.beads));
                assert_eq!(self.branch(run), old.head);
            }
        }
        report
    }

    /// The commit of the proposal branch.
    fn branch(&self, run: &str) -> Option<String> {
        let name = format!("refs/heads/bdm-deliver/{run}");
        let text = git(
            &self.root,
            &["for-each-ref", "--format=%(objectname)", &name],
        );
        Some(text).filter(|text| !text.is_empty())
    }

    /// Runs a step that must hold, and gives its holds.
    async fn held(&self, run: &str) -> Vec<Hold> {
        let report = self.integrate(run).await;
        assert_eq!(report.result, Integration::Held);
        report.proposal.holds
    }

    async fn moved(&self, run: &str) -> String {
        match self.integrate(run).await.result {
            Integration::Moved { to, .. } => to,
            other => panic!("{other:?}"),
        }
    }

    fn file(&self, commit: &str, file: &str) -> String {
        git(&self.root, &["show", &format!("{commit}:{file}")])
    }
}

fn kinds(holds: &[Hold]) -> Vec<HoldKind> {
    holds.iter().map(|hold| hold.kind).collect()
}

#[tokio::test]
async fn two_independent_beads_give_one_revision_and_a_second_run_changes_nothing() {
    let mut w = World::new();
    let (a, b) = (w.worker("a", 1, "main"), w.worker("b", 1, "main"));
    let (a1, a2) = (commit(&a, "a.txt", "1"), commit(&a, "a.txt", "2"));
    let b1 = commit(&b, "b.txt", "1");
    let run = w.deliver(&[]).await;

    let head = w.moved(&run).await;
    assert_eq!(w.file(&head, "a.txt"), "2");
    assert_eq!(w.file(&head, "b.txt"), "1");
    assert_eq!(w.file(&head, "tracked"), "clean");
    let record = w.proposal(&run);
    assert_eq!(record.beads[0].commits, [a1, a2.clone()]);
    assert_eq!(record.beads[1].commits, std::slice::from_ref(&b1));
    assert_eq!(record.beads[0].integrated, Some(a2));
    assert_eq!(record.beads[1].integrated, Some(b1));
    assert_eq!(record.base.moved_to, None);

    let objects = git(&w.root, &["count-objects", "-v"]);
    let report = w.integrate(&run).await;
    assert_eq!(report.result, Integration::Unchanged);
    assert_eq!(report.proposal, record);
    assert_eq!(w.proposal(&run), record);
    assert_eq!(git(&w.root, &["count-objects", "-v"]), objects);

    // A moved base is a risk, not a hold.
    let new_base = commit(&w.root, "main.txt", "1");
    let report = w.integrate(&run).await;
    assert_eq!(report.result, Integration::Unchanged);
    assert_eq!(report.proposal.base.moved_to, Some(new_base));
    assert_eq!(report.proposal.base.commit, record.base.commit);
}

#[tokio::test]
async fn a_dependent_bead_comes_after_its_blocker_and_shared_commits_count_one_time() {
    let mut w = World::new();
    let z = w.worker("z", 3, "main");
    let z1 = commit(&z, "z.txt", "1");
    // The priority of the dependent bead is higher.
    let a = w.worker("a", 0, "bead/z");
    let a1 = commit(&a, "a.txt", "1");
    w.depends("a", "z");
    let m = w.worker("m", 2, "main");
    let m1 = commit(&m, "m.txt", "1");
    let run = w.deliver(&[]).await;

    let head = w.moved(&run).await;
    let record = w.proposal(&run);
    let commits: Vec<(&str, &[String])> = record
        .beads
        .iter()
        .map(|bead| (bead.bead.as_str(), bead.commits.as_slice()))
        .collect();
    assert_eq!(
        commits,
        [
            ("m", [m1].as_slice()),
            ("z", [z1].as_slice()),
            ("a", [a1].as_slice())
        ]
    );
    for file in ["a.txt", "m.txt", "z.txt"] {
        assert_eq!(w.file(&head, file), "1");
    }
}

#[tokio::test]
async fn a_conflict_names_the_beads_and_files_and_a_fix_removes_it() {
    let mut w = World::new();
    let (a, b) = (w.worker("a", 1, "main"), w.worker("b", 1, "main"));
    let c = w.worker("c", 0, "main");
    commit(&a, "shared", "a\n");
    commit(&b, "shared", "b\n");
    commit(&c, "c.txt", "c\n");
    let run = w.deliver(&[]).await;
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::Conflict]);
    assert_eq!(holds[0].beads, ["b", "a"]);
    assert_eq!(holds[0].files, ["shared"]);
    assert_eq!(w.branch(&run), None);
    // The same hold keeps its record.
    let record = w.proposal(&run);
    w.held(&run).await;
    assert_eq!(w.proposal(&run), record);

    // The worker merges the work of the other bead.
    let merge = ["merge", "-q", "--no-commit", "-X", "ours", "bead/a"];
    git(&b, &merge);
    git(&b, &["commit", "-q", "-m", "merge"]);
    w.verify(&run, "b");
    let head = w.moved(&run).await;
    assert_eq!(w.file(&head, "shared"), "b");
    let record = w.proposal(&run);
    assert_eq!(record.bead("a").unwrap().commits.len(), 1);
    assert_eq!(record.bead("b").unwrap().commits.len(), 2);

    // A conflict of a fix leaves the last good commit.
    commit(&c, "shared", "c\n");
    w.verify(&run, "c");
    let holds = w.held(&run).await;
    assert_eq!(holds[0].beads, ["c", "a", "b"]);
    assert_eq!(w.branch(&run), Some(head));
}

#[tokio::test]
async fn a_conflict_with_the_base_names_only_the_bead() {
    let mut w = World::new();
    let a = w.worker("a", 1, "main");
    commit(&a, "shared", "a\n");
    commit(&w.root, "shared", "main\n");
    let run = w.deliver(&[]).await;
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::Conflict]);
    assert_eq!(holds[0].beads, ["a"]);
    assert!(holds[0].detail.contains("base branch main"), "{holds:?}");
}

#[tokio::test]
async fn a_commit_of_the_operator_on_the_branch_of_a_bead_is_its_work() {
    let mut w = World::new();
    let a = w.worker("a", 1, "main");
    commit(&a, "a.txt", "1");
    let run = w.deliver(&[]).await;
    w.moved(&run).await;
    git(&a, &["config", "user.name", "operator"]);
    git(&a, &["config", "user.email", "operator@example.com"]);
    let own = commit(&a, "a.txt", "by the operator");
    w.verify(&run, "a");
    assert_eq!(w.moved(&run).await, own);
    assert_eq!(w.proposal(&run).bead("a").unwrap().commits.len(), 2);
}

#[tokio::test]
async fn a_commit_that_no_bead_of_the_scope_made_holds() {
    let mut w = World::new();
    let (a, b) = (w.worker("a", 1, "main"), w.worker("b", 1, "main"));
    commit(&a, "a.txt", "1");
    let b1 = commit(&b, "b.txt", "1");
    let run = w.deliver(&["a"]).await;
    let head = w.moved(&run).await;

    // The work of a bead that is not in the scope.
    git(&a, &["merge", "-q", "--no-edit", "bead/b"]);
    w.verify(&run, "a");
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::UnknownCommit]);
    assert_eq!(holds[0].beads, ["a"]);
    assert_eq!(holds[0].commit.as_ref(), Some(&b1));
    assert!(holds[0].detail.contains(&b1));
    assert_eq!(w.branch(&run), Some(head));
}

#[tokio::test]
async fn a_branch_or_a_session_without_a_record_gives_no_proof() {
    let mut w = World::new();
    let a = w.worker("a", 1, "main");
    let a1 = commit(&a, "a.txt", "1");
    let run = w.deliver(&[]).await;
    git(&w.root, &["branch", "bead/manual", &a1]);
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::UnknownCommit]);
    assert!(holds[0].detail.contains("bead/manual"), "{holds:?}");
    git(&w.root, &["branch", "-q", "-D", "bead/manual"]);

    let start = w.session("a").start_commit.take();
    assert_eq!(kinds(&w.held(&run).await), [HoldKind::UnknownCommit]);
    w.session("a").start_commit = start;
    w.moved(&run).await;

    // An integrated commit needs no new proof.
    git(&w.root, &["branch", "bead/manual", &a1]);
    w.session("a").start_commit = None;
    assert_eq!(w.integrate(&run).await.result, Integration::Unchanged);
}

#[tokio::test]
async fn a_file_outside_the_expected_paths_of_its_bead_holds() {
    let mut w = World::new();
    let a = w.worker("a", 1, "main");
    commit(&a, "src/a.rs", "1");
    commit(&a, "Cargo.lock", "1");
    // The files of the blocker are not files of this bead.
    let b = w.worker("b", 1, "bead/a");
    w.depends("b", "a");
    commit(&b, "docs/b.md", "1");
    commit(&b, "docs2/x", "1");
    w.expect_paths("a", &["src"]);
    w.expect_paths("b", &["docs"]);
    let run = w.deliver(&[]).await;
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::UnexpectedFile]);
    assert_eq!(holds[0].beads, ["b"]);
    assert_eq!(holds[0].files, ["docs2/x"]);

    // A new commit takes the change back.
    git(&b, &["rm", "-q", "docs2/x"]);
    git(&b, &["commit", "-q", "-m", "fix"]);
    w.verify(&run, "b");
    w.moved(&run).await;

    // A change of a file of the blocker counts, also back to the base.
    git(&b, &["rm", "-q", "src/a.rs"]);
    git(&b, &["commit", "-q", "-m", "remove"]);
    w.verify(&run, "b");
    let holds = w.held(&run).await;
    assert_eq!(holds[0].files, ["src/a.rs"]);
    // The operator accepts the path.
    let paths = w.session("b").paths.as_mut().unwrap();
    paths.accepted.push("src/a.rs".to_owned());
    w.moved(&run).await;
}

#[tokio::test]
async fn a_moved_or_missing_branch_and_a_missing_commit_hold() {
    let mut w = World::new();
    let (a, b) = (w.worker("a", 1, "main"), w.worker("b", 1, "main"));
    commit(&a, "a.txt", "1");
    commit(&b, "b.txt", "1");
    let run = w.deliver(&[]).await;
    let late = commit(&a, "a.txt", "late");
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::BranchMoved]);
    assert_eq!(holds[0].beads, ["a"]);
    assert!(holds[0].detail.contains(&late));

    git(&b, &["switch", "-q", "--detach"]);
    git(&w.root, &["branch", "-q", "-D", "bead/b"]);
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::BranchMoved; 2]);
    assert!(holds[1].detail.contains("does not exist"));

    for missing in ["f".repeat(40), "abc".to_owned(), "-x".to_owned()] {
        let commit = missing.clone();
        w.store()
            .update(&run, at(3), |record| {
                record.beads[0].verified = commit;
                Ok(())
            })
            .unwrap();
        let holds = w.held(&run).await;
        assert_eq!(kinds(&holds), [HoldKind::MissingCommit]);
        assert_eq!(holds[0].commit, Some(missing));
    }
}

#[tokio::test]
async fn a_fix_is_a_fast_forward_and_a_new_history_holds() {
    let mut w = World::new();
    let (a, b) = (w.worker("a", 1, "main"), w.worker("b", 1, "main"));
    commit(&a, "a.txt", "1");
    commit(&b, "b.txt", "1");
    let run = w.deliver(&[]).await;
    let first = w.moved(&run).await;

    let fix = commit(&a, "a.txt", "fixed");
    w.verify(&run, "a");
    let second = w.moved(&run).await;
    git(&w.root, &["merge-base", "--is-ancestor", &first, &second]);
    let range = format!("{first}..{second}");
    // The fix and one merge.
    let new = git(&w.root, &["rev-list", &range]);
    assert_eq!(new.lines().count(), 2);
    assert!(new.contains(&fix));
    assert_eq!(w.file(&second, "a.txt"), "fixed");
    assert_eq!(w.file(&second, "b.txt"), "1");
    assert_eq!(w.proposal(&run).bead("a").unwrap().commits.len(), 2);

    // A worker can also start its fix from the proposal.
    let branch = format!("bdm-deliver/{run}");
    git(&b, &["merge", "-q", &branch]);
    let fix = commit(&b, "b.txt", "fixed");
    w.verify(&run, "b");
    assert_eq!(w.moved(&run).await, fix);
    assert_eq!(w.proposal(&run).bead("b").unwrap().commits.len(), 2);

    git(&a, &["commit", "-q", "--amend", "-m", "other"]);
    w.verify(&run, "a");
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::BranchMoved]);
    assert!(holds[0].detail.contains("does not contain"), "{holds:?}");
}

#[tokio::test]
async fn no_hook_no_merge_driver_and_no_filter_runs() {
    let mut w = World::new();
    let mark = w.base.join("ran");
    let touch = format!("touch '{}'", mark.display());
    let (a, b) = (w.worker("a", 1, "main"), w.worker("b", 1, "main"));
    commit(&a, "shared", "a\n2\n3\n4\n5\n6\n7\n8\n9\n");
    commit(&b, "shared", "1\n2\n3\n4\n5\n6\n7\n8\nb\n");
    let run = w.deliver(&[]).await;
    git(&w.root, &["config", "hook.mine.command", &touch]);
    git(
        &w.root,
        &["config", "hook.mine.event", "reference-transaction"],
    );
    git(&w.root, &["config", "merge.renormalize", "true"]);
    git(&w.root, &["config", "filter.mine.clean", &touch]);
    git(&w.root, &["config", "filter.mine.smudge", &touch]);
    git(&w.root, &["config", "merge.mine.driver", &touch]);
    for hook in [
        "reference-transaction",
        "post-commit",
        "pre-commit",
        "commit-msg",
        "prepare-commit-msg",
        "pre-merge-commit",
        "post-merge",
        "post-checkout",
    ] {
        let text = format!("#!/bin/sh\n{touch}\n");
        beadmux_testutil::write_executable(w.root.join(".git/hooks").join(hook), &text);
    }
    let attributes = w.root.join(".git/info/attributes");
    std::fs::create_dir_all(attributes.parent().unwrap()).unwrap();

    // The hook is active: an update by hand runs it.
    git(&w.root, &["update-ref", "refs/heads/probe", "main"]);
    assert!(mark.exists());
    std::fs::remove_file(&mark).unwrap();

    // A file that needs the driver is a conflict.
    std::fs::write(&attributes, "shared merge=mine\n").unwrap();
    let holds = w.held(&run).await;
    assert_eq!(kinds(&holds), [HoldKind::Conflict]);
    assert!(!mark.exists());

    std::fs::write(&attributes, "shared filter=mine\n").unwrap();
    let report = w.integrate(&run).await;
    assert!(!mark.exists());
    let head = report.proposal.head.unwrap();
    assert_eq!(w.file(&head, "shared"), "a\n2\n3\n4\n5\n6\n7\n8\nb");
    // git 2.47 does not know these hooks, so only the option shows here.
    let calls = w.runner.calls.lock().unwrap();
    let update = calls.iter().find(|call| call.contains(" update-ref "));
    assert!(update.unwrap().contains("-c hook.mine.enabled=false"));
}

#[tokio::test]
async fn a_proposal_branch_that_somebody_else_moved_is_not_overwritten() {
    let mut w = World::new();
    let a = w.worker("a", 1, "main");
    commit(&a, "a.txt", "1");
    let run = w.deliver(&[]).await;
    let branch = format!("bdm-deliver/{run}");
    let base = w.head("main");
    let refused = |error: DelegateError, want: Option<&str>, have: Option<&str>| match error {
        DelegateError::ProposalMoved {
            expected, found, ..
        } => assert_eq!((expected.as_deref(), found.as_deref()), (want, have)),
        other => panic!("{other}"),
    };

    git(&w.root, &["branch", &branch, "main"]);
    refused(w.try_integrate(&run).await.unwrap_err(), None, Some(&base));
    assert_eq!(w.head(&branch), base);
    git(&w.root, &["branch", "-q", "-D", &branch]);

    let head = w.moved(&run).await;
    commit(&a, "a.txt", "2");
    w.verify(&run, "a");
    let name = format!("refs/heads/{branch}");
    git(&w.root, &["update-ref", &name, &base]);
    let error = w.try_integrate(&run).await.unwrap_err();
    refused(error, Some(&head), Some(&base));
    assert_eq!(w.head(&branch), base);
    git(&w.root, &["update-ref", "-d", &name]);
    let error = w.try_integrate(&run).await.unwrap_err();
    refused(error, Some(&head), None);
    git(&w.root, &["update-ref", &name, &head]);

    // Somebody moves the branch during the step.
    let (root, other) = (w.root.clone(), base.clone());
    *w.runner.before.lock().unwrap() = Some(Box::new(move || {
        git(&root, &["update-ref", &name, &other]);
    }));
    let error = w.try_integrate(&run).await.unwrap_err();
    refused(error, Some(&head), Some(&base));
    assert_eq!(w.head(&branch), base);
    assert_eq!(w.proposal(&run).head, Some(head.clone()));
    // The step works again when the branch is back.
    git(&w.root, &["branch", "-q", "-f", &branch, &head]);

    let other = w.base.join("other");
    let path = other.to_str().unwrap();
    git(&w.root, &["worktree", "add", "-q", path, &branch]);
    assert!(matches!(
        w.try_integrate(&run).await.unwrap_err(),
        DelegateError::ProposalCheckedOut { path, .. } if path == other
    ));
    git(&other, &["switch", "-q", "--detach"]);
    w.moved(&run).await;
}

#[tokio::test]
async fn a_step_that_stopped_after_the_move_is_completed() {
    let mut w = World::new();
    let (a, b) = (w.worker("a", 1, "main"), w.worker("b", 1, "main"));
    commit(&a, "a.txt", "1");
    commit(&b, "b.txt", "1");
    let run = w.deliver(&[]).await;
    let before = w.proposal(&run);
    let head = w.moved(&run).await;
    let after = w.proposal(&run);
    w.store()
        .update(&run, at(6), |record| {
            record.head = None;
            record.beads = before.beads.clone();
            record.pending = Some(PendingMove {
                head: head.clone(),
                beads: after.beads.clone(),
            });
            Ok(())
        })
        .unwrap();
    let report = w.try_integrate(&run).await.unwrap();
    assert_eq!(report.result, Integration::Unchanged);
    assert_eq!(report.proposal.head, Some(head));
    assert_eq!(report.proposal.beads, after.beads);
    assert_eq!(report.proposal.pending, None);
}

#[tokio::test]
async fn only_an_active_deliver_run_integrates_and_other_holds_stay() {
    let mut w = World::new();
    let a = w.worker("a", 1, "main");
    commit(&a, "a.txt", "1");
    let run = w.deliver(&[]).await;
    let set = |state: RunState| {
        w.runs
            .update(&run, at(3), |record| {
                record.state = state;
                Ok(())
            })
            .unwrap();
    };
    set(RunState::Paused);
    assert!(matches!(
        w.try_integrate(&run).await,
        Err(DelegateError::RunPaused { .. })
    ));
    set(RunState::HandedOff);
    assert!(matches!(
        w.try_integrate(&run).await,
        Err(DelegateError::RunEnded { .. })
    ));
    set(RunState::Active);
    let source = w.runs.load(&run).unwrap().source_run.unwrap();
    assert!(matches!(
        w.try_integrate(&source).await,
        Err(DelegateError::NotDeliverRun { .. })
    ));
    assert_eq!(w.branch(&run), None);

    w.store()
        .update(&run, at(4), |record| {
            record.holds.push(Hold {
                kind: HoldKind::PullRequestClosed,
                beads: Vec::new(),
                files: Vec::new(),
                commit: None,
                detail: "closed".to_owned(),
                created_at: at(4),
            });
            Ok(())
        })
        .unwrap();
    let report = w.try_integrate(&run).await.unwrap();
    assert!(matches!(report.result, Integration::Moved { .. }));
    assert_eq!(kinds(&report.proposal.holds), [HoldKind::PullRequestClosed]);
}

#[tokio::test]
async fn the_source_run_must_be_ended_and_have_the_verified_beads() {
    let mut w = World::new();
    let a = w.worker("a", 1, "main");
    commit(&a, "a.txt", "1");
    let b = w.worker("b", 1, "bead/a");
    commit(&b, "b.txt", "1");
    w.depends("b", "a");
    let source = w.source();

    let new = w.prepare(&source, &["b", "a", "b"]).await.unwrap();
    let order: Vec<&str> = new.beads.iter().map(|bead| bead.bead.as_str()).collect();
    assert_eq!(order, ["a", "b"]);
    assert_eq!((new.base.commit, new.authority), (w.head("main"), None));

    // The check of the last work must have passed at the verified commit. The
    // beads above have no attempts, as in a record of the version 1.
    let mut checked = source.clone();
    let entry = checked.beads.get_mut("a").unwrap();
    entry.claim(1, None, None, at(1));
    entry.checked(CheckOutcome::Passed, entry.commit.clone(), None, at(1));
    entry.state = BeadState::Verified;
    assert_eq!(entry.evidence(), Evidence::Passed);
    w.prepare(&checked, &["a"]).await.unwrap();
    for (outcome, commit) in [
        (CheckOutcome::Failed, w.head("bead/a")),
        (CheckOutcome::Passed, w.head("main")),
    ] {
        let entry = checked.beads.get_mut("a").unwrap();
        entry.checked(outcome, Some(commit), None, at(1));
        assert!(matches!(
            w.prepare(&checked, &[]).await,
            Err(DelegateError::NoEvidence { bead, .. }) if bead == "a"
        ));
    }

    // The blocker is not in the scope and not in the base.
    let error = w.prepare(&source, &["b"]).await.unwrap_err();
    assert!(matches!(
        error,
        DelegateError::BlockerLeftOut { bead, blocker, .. } if bead == "b" && blocker == "a"
    ));
    assert_eq!(verified_beads(&source), ["a", "b"]);
    let mut failed = source.clone();
    failed.beads.get_mut("a").unwrap().state = BeadState::Failed;
    assert_eq!(verified_beads(&failed), ["b"]);
    let mut open = source.clone();
    open.state = RunState::Active;
    assert!(verified_beads(&open).is_empty());
    open = source.clone();
    open.mode = RunMode::Plan;
    assert!(verified_beads(&open).is_empty());
    assert!(matches!(
        w.prepare(&failed, &["a"]).await,
        Err(DelegateError::NotVerified { bead, .. }) if bead == "a"
    ));
    // Without a selection, only the verified beads are in the scope.
    assert!(matches!(
        w.prepare(&failed, &[]).await,
        Err(DelegateError::BlockerLeftOut { .. })
    ));
    failed.beads.get_mut("b").unwrap().state = BeadState::Manual;
    assert!(matches!(
        w.prepare(&failed, &[]).await,
        Err(DelegateError::NothingVerified { .. })
    ));
    assert!(matches!(
        w.prepare(&source, &["x"]).await,
        Err(DelegateError::NotVerified { .. })
    ));

    let open = RunRecord {
        state: RunState::Active,
        ..source.clone()
    };
    assert!(matches!(
        w.prepare(&open, &[]).await,
        Err(DelegateError::SourceOpen { .. })
    ));
    let plan = RunRecord {
        mode: RunMode::Plan,
        ..source.clone()
    };
    assert!(matches!(
        w.prepare(&plan, &[]).await,
        Err(DelegateError::SourceNotImplement { .. })
    ));
    let wanted = ["a".to_owned()];
    assert!(matches!(
        prepare(&w.runner, &source, &wanted, &[], "main").await,
        Err(DelegateError::UnknownBead { .. })
    ));
    assert!(matches!(
        prepare(&w.runner, &source, &wanted, &w.beads, "gone").await,
        Err(DelegateError::Core(CoreError::MissingBaseBranch(_)))
    ));

    // The base has the blocker now.
    git(&w.root, &["merge", "-q", "--ff-only", "bead/a"]);
    let new = w.prepare(&source, &["b"]).await.unwrap();
    assert_eq!(new.beads.len(), 1);
}
