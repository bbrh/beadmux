mod evaluator;

use std::path::Path;

use super::*;
use crate::promote::RouteStep;
use crate::pull_request::{Call, Finished, SystemRunner};

/// A `gh` with files as its state: `checks` has one line `<oid> <state>` for
/// each commit, and `pulls.json` the pull requests. `pr create` writes its
/// arguments and the body to files.
const FAKE_GH: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
printf '%s\n' "$1 $2" >> "$dir/gh.log"
case "$1 $2" in
  "api graphql")
    [ -f "$dir/denied" ] && { echo "HTTP 403" >&2; exit 1; }
    for arg in "$@"; do case "$arg" in oid=*) oid="${arg#oid=}" ;; esac; done
    state="$(sed -n "s/^$oid //p" "$dir/checks" 2>/dev/null)"
    if [ -n "$state" ]; then
      rollup="{\"contexts\":{\"totalCount\":1,\"nodes\":[{\"state\":\"$state\"}]}}"
    else rollup=null; fi
    echo "{\"data\":{\"repository\":{\"object\":{\"oid\":\"$oid\",\"statusCheckRollup\":$rollup}}}}" ;;
  "pr list") cat "$dir/pulls.json" ;;
  "pr create")
    [ -f "$dir/lost" ] && { rm "$dir/lost"; cp "$dir/created" "$dir/pulls.json"; exit 1; }
    printf '%s\n' "$@" > "$dir/create"
    for arg in "$@"; do
      case "$arg" in --body-file=*) cp "${arg#--body-file=}" "$dir/body" ;; esac
    done
    echo "https://example.test/pull/1" ;;
  *) echo "fake gh: unknown command $*" >&2; exit 1 ;;
esac
"#;

struct Project {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    runner: SystemRunner,
    place: Place,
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
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn step(branch: &str, via: Via) -> RouteStep {
    RouteStep {
        branch: branch.to_owned(),
        via,
    }
}

fn to_develop() -> Vec<RouteStep> {
    vec![step("develop", Via::Merge)]
}

fn to_main() -> Vec<RouteStep> {
    vec![step("develop", Via::Merge), step("main", Via::Pr)]
}

impl Project {
    /// A repository with `develop` and `main` at one commit, also on
    /// `origin`. The project root has the branch `other`, so no target is
    /// checked out.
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
        std::fs::write(root.join("README.md"), "test\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        git(&root, &["branch", "develop"]);
        let origin = base.join("origin.git");
        git(&base, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root, &["push", "-q", "origin", "main", "develop"]);
        git(&root, &["switch", "-q", "-c", "other"]);
        let gh = base.join("gh");
        beadmux_testutil::write_executable(&gh, FAKE_GH);
        std::fs::write(base.join("pulls.json"), "[]").unwrap();
        let place = Place {
            project_root: root.clone(),
            ledger: base.join("data/promotions.json"),
        };
        Self {
            _dir: dir,
            runner: SystemRunner::with_gh(gh),
            base,
            root,
            place,
        }
    }

    /// Makes a commit on `branch` that changes `file`.
    fn commit(&self, branch: &str, from: &str, file: &str, text: &str) -> String {
        let exists = !git(&self.root, &["branch", "--list", branch]).is_empty();
        if exists {
            git(&self.root, &["switch", "-q", branch]);
        } else {
            git(&self.root, &["switch", "-q", "-c", branch, from]);
        }
        let path = self.root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        git(&self.root, &["add", file]);
        git(&self.root, &["commit", "-q", "-m", file]);
        let head = self.head(branch);
        git(&self.root, &["switch", "-q", "other"]);
        head
    }

    fn head(&self, branch: &str) -> String {
        git(
            &self.root,
            &["rev-parse", &format!("refs/heads/{branch}^{{commit}}")],
        )
    }

    fn origin(&self, branch: &str) -> String {
        let dir = self.base.join("origin.git");
        git(
            &dir,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                &format!("refs/heads/{branch}"),
            ],
        )
    }

    /// All refs of the repository and of `origin`.
    fn refs(&self) -> String {
        let origin = self.base.join("origin.git");
        git(&self.root, &["for-each-ref"]) + &git(&origin, &["for-each-ref"])
    }

    fn check_state(&self, oid: &str, state: &str) {
        std::fs::write(self.base.join("checks"), format!("{oid} {state}\n")).unwrap();
    }

    fn pulls(&self, pulls: &[serde_json::Value]) {
        let text = serde_json::to_string(pulls).unwrap();
        std::fs::write(self.base.join("pulls.json"), text).unwrap();
    }

    fn hook(&self, name: &str) {
        let text = format!("#!/bin/sh\ntouch '{}'\n", self.base.join(name).display());
        beadmux_testutil::write_executable(self.root.join(".git/hooks").join(name), &text);
    }

    fn work(&self, bead: &str, route: Vec<RouteStep>) -> Work {
        let branch = format!("bead/{bead}");
        Work {
            bead_id: bead.to_owned(),
            bead: BeadFacts {
                closed: true,
                title: "-The work".to_owned(),
                description: String::new(),
            },
            head: Some(self.head(&branch)),
            branch,
            promotion: Some(SessionPromotion {
                base: "develop".to_owned(),
                to: "x".to_owned(),
                route,
            }),
            status: AgentStatus::Idle,
            uncommitted: 0,
            paths: PathState::Inside,
            start: Some(git(
                &self.root,
                &["merge-base", "main", &format!("refs/heads/bead/{bead}")],
            )),
            others: Vec::new(),
        }
    }

    /// Runs the first step to `develop` with checks that passed.
    async fn checked(&self, work: &Work) -> Report {
        let head = work.head.as_deref().unwrap();
        let refspec = format!("{head}:refs/heads/{}", work.branch);
        git(&self.root, &["push", "-q", "origin", &refspec]);
        self.check_state(head, "SUCCESS");
        self.run(work).await
    }

    async fn run(&self, work: &Work) -> Report {
        run(&self.runner, &self.place, work, None, None)
            .await
            .unwrap()
    }

    async fn release(&self, work: &Work, report: &Report) -> Report {
        let release = report.release().expect("a release");
        run(&self.runner, &self.place, work, Some(&release), None)
            .await
            .unwrap()
    }

    /// Moves the work of `bead` to `develop`.
    async fn to_develop(&self, bead: &str, route: Vec<RouteStep>) -> String {
        let work = self.work(bead, route);
        assert_eq!(self.run(&work).await.outcome, Outcome::Waits(Wait::Checks));
        self.check_state(work.head.as_deref().unwrap(), "SUCCESS");
        match self.run(&work).await.outcome {
            Outcome::Merged(commit) => commit,
            other => panic!("{other:?}"),
        }
    }
}

fn kinds(report: &Report) -> Vec<&'static str> {
    match &report.outcome {
        Outcome::Held(holds) => holds.iter().map(Hold::kind).collect(),
        other => panic!("not held: {other:?}"),
    }
}

fn pull(
    state: &str,
    source: &str,
    target: &str,
    head: &str,
    merge: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "number": 7, "url": "https://example.test/pull/7", "state": state,
        "headRefName": source, "headRefOid": head, "baseRefName": target,
        "isCrossRepository": false,
        "mergeCommit": merge.map(|oid| serde_json::json!({"oid": oid})),
    })
}

#[tokio::test]
async fn work_goes_to_the_merge_stage_after_its_checks_and_not_further_than_permitted() {
    let p = Project::new();
    let head = p.commit("bead/a", "develop", "a.txt", "a");
    let work = p.work("a", to_develop());
    let develop = p.head("develop");

    // The first run pushes only the session branch.
    let first = p.run(&work).await;
    assert_eq!(first.outcome, Outcome::Waits(Wait::Checks));
    assert_eq!(
        (p.origin("bead/a"), p.origin("develop")),
        (head.clone(), develop.clone())
    );
    assert_eq!(p.head("develop"), develop);
    p.check_state(&head, "PENDING");
    assert_eq!(p.run(&work).await.outcome, Outcome::Waits(Wait::Checks));
    p.check_state(&head, "FAILURE");
    let failed = p.run(&work).await;
    assert_eq!(kinds(&failed), ["checks_failed"]);
    assert_eq!(failed.release(), None);
    std::fs::write(p.base.join("denied"), "").unwrap();
    assert_eq!(kinds(&p.run(&work).await), ["checks_unreadable"]);
    std::fs::remove_file(p.base.join("denied")).unwrap();
    assert_eq!(p.head("develop"), develop);

    p.check_state(&head, "SUCCESS");
    assert_eq!(p.run(&work).await.outcome, Outcome::Merged(head.clone()));
    assert_eq!((p.head("develop"), p.origin("develop")), (head, develop));
    let last = p.run(&work).await;
    assert_eq!(last.outcome, Outcome::Finished("develop".to_owned()));
}

#[tokio::test]
async fn corrected_work_needs_the_checks_of_its_own_commit() {
    let p = Project::new();
    let first = p.commit("bead/a", "develop", "a.txt", "a");
    let work = p.work("a", to_develop());
    p.run(&work).await;
    p.check_state(&first, "FAILURE");
    assert_eq!(kinds(&p.run(&work).await), ["checks_failed"]);

    let second = p.commit("bead/a", "develop", "a.txt", "b");
    let work = p.work("a", to_develop());
    // The old result, also a good one, is not for the new commit.
    p.check_state(&first, "SUCCESS");
    let develop = p.head("develop");
    assert_eq!(p.run(&work).await.outcome, Outcome::Waits(Wait::Checks));
    assert_eq!(p.origin("bead/a"), second);
    assert_eq!(kinds(&p.run(&work).await), ["no_checks"]);
    assert_eq!(p.head("develop"), develop);
    p.check_state(&second, "SUCCESS");
    assert_eq!(p.run(&work).await.outcome, Outcome::Merged(second));
}

#[tokio::test]
async fn a_lost_answer_gives_no_second_push_and_no_second_pull_request() {
    let p = Project::new();
    let head = p.commit("bead/a", "main", "a.txt", "a");
    let mut work = p.work("a", vec![step("main", Via::Pr)]);
    work.promotion.as_mut().unwrap().base = "main".to_owned();
    // The push arrived, and bdm stopped before it knew.
    git(&p.root, &["push", "-q", "origin", "bead/a"]);
    p.check_state(&head, "PENDING");
    assert_eq!(p.run(&work).await.outcome, Outcome::Waits(Wait::Checks));
    assert_eq!(p.origin("bead/a"), head);

    // GitHub made the pull request, and the answer is lost. It still shows an
    // older head.
    p.check_state(&head, "SUCCESS");
    let old = p.head("main");
    let made = serde_json::json!([pull("OPEN", "bead/a", "main", &old, None)]);
    std::fs::write(p.base.join("created"), made.to_string()).unwrap();
    std::fs::write(p.base.join("lost"), "").unwrap();
    assert!(run(&p.runner, &p.place, &work, None, None).await.is_err());
    let url = "https://example.test/pull/7".to_owned();
    let waits = Outcome::Waits(Wait::PullRequest(url));
    assert_eq!(p.run(&work).await.outcome, waits);
    p.pulls(&[pull("OPEN", "bead/a", "main", &head, None)]);
    assert_eq!(p.run(&work).await.outcome, waits);
    let log = std::fs::read_to_string(p.base.join("gh.log")).unwrap();
    let created = log.lines().filter(|line| *line == "pr create").count();
    assert_eq!(created, 1);
}

#[tokio::test]
async fn the_outlook_gives_the_holds_before_the_work_and_changes_nothing() {
    let p = Project::new();
    let promotion = |route| SessionPromotion {
        base: "develop".to_owned(),
        to: "x".to_owned(),
        route,
    };
    let before = p.refs();
    let clear = outlook(&p.runner, &p.root, &promotion(to_main())).await;
    let expected = Outlook {
        has_remote: Some(true),
        ..Outlook::default()
    };
    assert_eq!(clear, expected);

    git(&p.root, &["switch", "-q", "develop"]);
    p.hook("pre-push");
    let route = vec![step("develop", Via::Merge), step("none", Via::Merge)];
    let held = outlook(&p.runner, &p.root, &promotion(route)).await;
    let kinds: Vec<&str> = held.holds.iter().map(Hold::kind).collect();
    assert_eq!(kinds, ["checked_out", "no_branch", "hooks"]);

    git(&p.root, &["remote", "remove", "origin"]);
    let alone = outlook(&p.runner, &p.root, &promotion(to_main())).await;
    let kinds: Vec<&str> = alone.holds.iter().map(Hold::kind).collect();
    assert_eq!(alone.has_remote, Some(false));
    assert_eq!(kinds, ["checked_out", "no_checks", "no_remote"]);
    assert!(!p.base.join("gh.log").exists(), "no call of GitHub");
    assert!(before.contains("refs/heads/develop"));

    let none = outlook(&p.runner, &p.base.join("none"), &promotion(to_main())).await;
    assert!(none.unread.is_some());
    assert_eq!(none.has_remote, None);
}

/// Each git command with the argument `fails` fails.
struct Broken<'a> {
    inner: &'a SystemRunner,
    fails: &'a str,
}

impl Runner for Broken<'_> {
    async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
        if call.args.iter().any(|arg| arg == self.fails) {
            return Ok(Finished {
                code: Some(128),
                stderr: "broken".to_owned(),
                ..Finished::default()
            });
        }
        self.inner.run(call).await
    }
}

#[tokio::test]
async fn a_failed_read_after_the_remote_keeps_the_remote() {
    let p = Project::new();
    let promotion = SessionPromotion {
        base: "develop".to_owned(),
        to: "x".to_owned(),
        route: to_develop(),
    };
    let look = async |fails: &str| {
        let inner = &p.runner;
        let found = outlook(&Broken { inner, fails }, &p.root, &promotion).await;
        assert!(found.unread.unwrap().contains("broken"), "{fails}");
        found.has_remote
    };
    assert_eq!(look("for-each-ref").await, Some(true));
    assert_eq!(look("config").await, Some(true));
    assert_eq!(look("remote").await, None);
    git(&p.root, &["remote", "remove", "origin"]);
    assert_eq!(look("for-each-ref").await, Some(false));
}

#[tokio::test]
async fn a_second_bead_gets_a_merge_commit_and_a_conflict_holds() {
    let p = Project::new();
    p.commit("bead/a", "develop", "a.txt", "a");
    let b = p.commit("bead/b", "develop", "b.txt", "b");
    p.commit("bead/c", "develop", "a.txt", "c");
    let a = p.to_develop("a", to_develop()).await;
    let merge = p.to_develop("b", to_develop()).await;
    let parents = git(&p.root, &["log", "-1", "--format=%P", &merge]);
    assert_eq!(parents, format!("{a} {b}"));
    assert_eq!(p.head("develop"), merge);

    let before = p.refs();
    let held = p.run(&p.work("c", to_develop())).await;
    assert_eq!(kinds(&held), ["conflict"]);
    assert_eq!(held.release(), None);
    assert_eq!(p.refs(), before, "a held run pushes nothing");
}

#[tokio::test]
async fn a_merge_driver_of_the_configuration_does_not_run() {
    let p = Project::new();
    let mark = p.base.join("driver-ran");
    let driver = format!("touch '{}'", mark.display());
    git(&p.root, &["config", "merge.own.driver", &driver]);
    p.commit("develop", "develop", ".gitattributes", "a.txt merge=own\n");
    p.commit("develop", "develop", "a.txt", "1");
    git(&p.root, &["push", "-q", "origin", "develop"]);
    p.commit("bead/a", "develop", "a.txt", "2");
    p.commit("develop", "develop", "a.txt", "3");
    // git reads the attributes in the project root.
    std::fs::write(p.root.join(".gitattributes"), "a.txt merge=own\n").unwrap();
    assert_eq!(
        kinds(&p.run(&p.work("a", to_develop())).await),
        ["conflict"]
    );
    assert!(!mark.exists());
}

#[tokio::test]
async fn the_local_checks_give_all_reasons_and_push_nothing() {
    let p = Project::new();
    p.commit("bead/a", "develop", "a.txt", "a");
    let before = p.refs();
    let good = p.work("a", to_develop());
    let bad = Work {
        bead: BeadFacts::default(),
        status: AgentStatus::Running,
        uncommitted: 2,
        paths: PathState::Outside(vec!["x\u{1b}".to_owned()]),
        ..good.clone()
    };
    let held = p.run(&bad).await;
    let all = ["agent_works", "bead_open", "not_committed", "paths_outside"];
    assert_eq!(kinds(&held), all);
    assert_eq!(held.release(), None);
    let Outcome::Held(holds) = &held.outcome else {
        panic!()
    };
    assert!(
        holds
            .iter()
            .all(|hold| !hold.to_string().contains('\u{1b}'))
    );

    for (work, kind) in [
        (
            Work {
                promotion: None,
                ..good.clone()
            },
            "no_stage",
        ),
        (
            Work {
                head: None,
                ..good.clone()
            },
            "head_unknown",
        ),
        (
            Work {
                head: Some(p.head("main")),
                ..good.clone()
            },
            "head_unknown",
        ),
        (
            Work {
                status: AgentStatus::Unknown,
                ..good.clone()
            },
            "agent_works",
        ),
        (
            Work {
                paths: PathState::Unknown,
                ..good.clone()
            },
            "paths_unknown",
        ),
    ] {
        let held = p.run(&work).await;
        assert_eq!(kinds(&held), [kind]);
        assert_eq!(held.release(), None, "{kind}");
    }
    assert_eq!(p.refs(), before);
}

#[tokio::test]
async fn the_operator_releases_only_the_holds_and_the_commit_that_they_saw() {
    let p = Project::new();
    let head = p.commit("bead/a", "develop", ".github/workflows/ci.yml", "a");
    let mut work = p.work("a", to_develop());
    work.paths = PathState::NotSet;
    p.hook("pre-push");
    let held = p.run(&work).await;
    assert_eq!(kinds(&held), ["paths_not_set", "workflows", "hooks"]);
    assert_eq!(p.origin("bead/a"), "");

    // An agent session runs a promotion, but it releases nothing.
    let release = held.release();
    let refused = check_release(release.as_ref(), Some("bdm-x"));
    assert!(matches!(refused, Err(CoreError::ReleaseCaller(_))));
    assert!(check_release(None, Some("bdm-x")).is_ok());
    assert!(check_release(release.as_ref(), None).is_ok());

    // A new commit needs a new release.
    let next = p.commit("bead/a", "develop", "b.txt", "b");
    let moved = p.work("a", to_develop());
    let moved = Work {
        paths: PathState::NotSet,
        ..moved
    };
    let old = held.release().unwrap();
    let again = run(&p.runner, &p.place, &moved, Some(&old), None)
        .await
        .unwrap();
    assert_eq!(kinds(&again).len(), 3);
    assert!(!p.base.join("pre-push").exists());

    let pushed = p.release(&moved, &again).await;
    assert_eq!(pushed.outcome, Outcome::Waits(Wait::Checks));
    assert!(p.base.join("pre-push").exists(), "the hook is not skipped");
    assert_eq!(p.origin("bead/a"), next);
    assert_ne!(head, next);

    // No check ran: the operator can confirm by hand.
    let held = p.run(&moved).await;
    assert_eq!(kinds(&held), ["paths_not_set", "workflows", "no_checks"]);
    assert_eq!(
        p.release(&moved, &held).await.outcome,
        Outcome::Merged(next)
    );
}

#[tokio::test]
async fn a_hook_for_refs_holds_a_merge() {
    let p = Project::new();
    git(&p.root, &["remote", "remove", "origin"]);
    let head = p.commit("bead/a", "develop", "a.txt", "a");
    p.hook("reference-transaction");
    let work = p.work("a", to_develop());
    let held = p.run(&work).await;
    assert_eq!(kinds(&held), ["hooks", "no_checks"]);
    assert_eq!(p.release(&work, &held).await.outcome, Outcome::Merged(head));
}

#[tokio::test]
async fn a_target_that_is_checked_out_missing_or_diverged_holds() {
    let p = Project::new();
    p.commit("bead/a", "develop", "a.txt", "a");
    let work = p.work("a", to_develop());
    git(&p.root, &["switch", "-q", "develop"]);
    let held = p.run(&work).await;
    assert_eq!((kinds(&held), held.release()), (vec!["checked_out"], None));
    git(&p.root, &["switch", "-q", "other"]);

    // The local branch and the branch on origin have different commits.
    p.commit("tmp", "develop", "x.txt", "x");
    git(&p.root, &["push", "-q", "origin", "tmp:develop"]);
    git(&p.root, &["branch", "-q", "-D", "tmp"]);
    p.commit("develop", "develop", "y.txt", "y");
    let held = p.run(&work).await;
    assert_eq!((kinds(&held), held.release()), (vec!["diverged"], None));

    git(&p.root, &["branch", "-q", "-D", "develop"]);
    let held = p.run(&work).await;
    assert_eq!((kinds(&held), held.release()), (vec!["no_branch"], None));
    git(&p.root, &["remote", "remove", "origin"]);
    let pr = p.work("a", vec![step("main", Via::Pr)]);
    assert!(kinds(&p.run(&pr).await).contains(&"no_remote"));
}

#[tokio::test]
async fn a_merge_uses_the_new_commits_of_origin_without_a_change_of_the_remote_refs() {
    let p = Project::new();
    p.commit("bead/a", "develop", "a.txt", "a");
    // Another clone pushed to develop.
    let clone = p.base.join("clone");
    let origin = p.base.join("origin.git");
    git(
        &p.base,
        &[
            "clone",
            "-q",
            "-b",
            "develop",
            origin.to_str().unwrap(),
            "clone",
        ],
    );
    std::fs::write(clone.join("o.txt"), "o").unwrap();
    git(&clone, &["add", "o.txt"]);
    let identity = ["-c", "user.name=o", "-c", "user.email=o@example.com"];
    git(
        &clone,
        &[&identity[..], &["commit", "-q", "-m", "o"]].concat(),
    );
    git(&clone, &["push", "-q", "origin", "develop"]);
    let theirs = git(&clone, &["rev-parse", "HEAD"]);
    let known = git(&p.root, &["rev-parse", "refs/remotes/origin/develop"]);
    let merge = p.to_develop("a", to_main()).await;
    assert_eq!(git(&p.root, &["rev-parse", &format!("{merge}^1")]), theirs);
    assert_eq!(
        git(&p.root, &["rev-parse", "refs/remotes/origin/develop"]),
        known
    );
    // bdm does not know the bead of their commit.
    let held = p.run(&p.work("a", to_main())).await;
    assert_eq!(kinds(&held), ["unknown_commits"]);
}

#[tokio::test]
async fn a_pull_request_between_stages_needs_the_permission_of_each_bead() {
    let p = Project::new();
    p.commit("bead/a", "develop", "a.txt", "a");
    p.commit("bead/b", "develop", "b.txt", "b");
    p.to_develop("a", to_main()).await;
    p.to_develop("b", to_develop()).await;
    let a = p.work("a", to_main());
    let held = p.run(&a).await;
    assert_eq!(kinds(&held), ["beads_refuse"]);
    let Outcome::Held(holds) = &held.outcome else {
        panic!()
    };
    assert_eq!(holds[0], Hold::BeadsRefuse(vec!["b".to_owned()]));
    assert_eq!(p.origin("develop"), p.head("main"), "nothing was pushed");

    // The operator can permit it. bdm pushes develop, and not main.
    let pushed = p.release(&a, &held).await;
    assert_eq!(pushed.outcome, Outcome::Waits(Wait::Checks));
    let develop = p.head("develop");
    assert_eq!(
        (p.origin("develop"), p.origin("main")),
        (develop.clone(), p.head("main"))
    );
    p.check_state(&develop, "SUCCESS");
    let held = p.run(&a).await;
    let opened = p.release(&a, &held).await;
    let url = "https://example.test/pull/1".to_owned();
    assert_eq!(opened.outcome, Outcome::PullRequest(url));
    let args = std::fs::read_to_string(p.base.join("create")).unwrap();
    assert!(args.contains("--base=main\n--head=develop\n--title=Promote develop to main\n"));
    let body = std::fs::read_to_string(p.base.join("body")).unwrap();
    assert!(body.contains("Beads: a, b"), "{body}");
}

#[tokio::test]
async fn a_commit_message_and_a_session_without_work_give_no_permission() {
    let p = Project::new();
    p.commit("bead/a", "develop", "a.txt", "a");
    p.to_develop("a", to_main()).await;
    p.commit("develop", "develop", "z.txt", "work of (a)");
    let held = p.run(&p.work("a", to_main())).await;
    assert_eq!(kinds(&held), ["unknown_commits"]);

    // The branch of b has no commit, so b does not move the work of a.
    git(&p.root, &["branch", "-q", "bead/b", "develop~1"]);
    let held = p.run(&p.work("b", to_main())).await;
    assert_eq!(kinds(&held), ["nothing_to_move", "unknown_commits"]);
}

#[tokio::test]
async fn work_of_another_bead_on_a_session_branch_needs_its_permission() {
    let p = Project::new();
    p.commit("bead/a", "develop", "a.txt", "a");
    let route = || vec![step("feature/x", Via::Merge)];
    git(&p.root, &["branch", "feature/x", "develop"]);
    let a = p.work("a", route());
    p.run(&a).await;
    p.check_state(a.head.as_deref().unwrap(), "SUCCESS");
    assert!(matches!(p.run(&a).await.outcome, Outcome::Merged(_)));
    // b starts from the work of a, and a goes only to feature/x.
    p.commit("bead/b", "bead/a", "b.txt", "b");
    let held = p.run(&p.work("b", to_develop())).await;
    assert_eq!(kinds(&held), ["beads_refuse"]);
}

#[tokio::test]
async fn an_open_pull_request_waits_and_a_closed_one_holds() {
    let p = Project::new();
    let head = p.commit("bead/a", "develop", "a.txt", "a");
    let route = || vec![step("develop", Via::Pr)];
    let mut work = p.work("a", route());
    p.run(&work).await;
    p.check_state(&head, "SUCCESS");
    let opened = p.run(&work).await;
    assert!(
        matches!(opened.outcome, Outcome::PullRequest(_)),
        "{opened:?}"
    );
    let args = std::fs::read_to_string(p.base.join("create")).unwrap();
    assert!(args.contains("--title=-The work\n"), "{args}");

    let of = |state: &str| pull(state, "bead/a", "develop", &head, None);
    p.pulls(&[of("OPEN")]);
    work.paths = PathState::NotSet;
    let url = "https://example.test/pull/7".to_owned();
    assert_eq!(
        p.run(&work).await.outcome,
        Outcome::Waits(Wait::PullRequest(url))
    );
    p.check_state(&head, "ERROR");
    assert_eq!(kinds(&p.run(&work).await), ["checks_failed"]);
    p.check_state(&head, "SUCCESS");
    p.pulls(&[of("CLOSED")]);
    work.paths = PathState::Inside;
    let held = p.run(&work).await;
    assert_eq!(kinds(&held), ["pull_request_closed"]);

    // A fork can have a branch with the same name.
    let mut fork = of("OPEN");
    fork["isCrossRepository"] = true.into();
    p.pulls(&[fork]);
    assert!(matches!(
        p.run(&work).await.outcome,
        Outcome::PullRequest(_)
    ));
    let mut bad = of("OPEN");
    bad["headRefOid"] = "--exec=x".into();
    p.pulls(&[bad]);
    assert_eq!(kinds(&p.run(&work).await), ["pull_requests_unreadable"]);
}

/// The list of the pull requests is for the display. Here it is green and
/// approved, but its head is another commit.
#[tokio::test]
async fn a_green_display_moves_nothing_without_checks_of_the_commit() {
    for via in [Via::Merge, Via::Pr] {
        let p = Project::new();
        let old = p.head("main");
        let head = p.commit("bead/a", "develop", "a.txt", "a");
        git(&p.root, &["push", "-q", "origin", "bead/a"]);
        let mut shown = crate::github::fixtures::pull("open");
        shown["baseRefName"] = "develop".into();
        shown["headRefOid"] = old.into();
        shown["statusCheckRollup"] =
            serde_json::json!([{"status": "COMPLETED", "conclusion": "SUCCESS"}]);
        p.pulls(&[shown]);
        let scope = crate::config::PrScope::All;
        let list = crate::pr_list::list(&p.runner, &p.root, scope).await;
        let list = list.unwrap();
        assert_eq!(list[0].checks, Some(crate::pr_list::Checks::Passing));

        let work = p.work("a", vec![step("develop", via)]);
        let refs = p.refs();
        assert_eq!(kinds(&p.run(&work).await), ["no_checks"]);
        p.check_state(&head, "ERROR");
        assert_eq!(kinds(&p.run(&work).await), ["checks_failed"]);
        p.check_state(&head, "PENDING");
        assert_eq!(p.run(&work).await.outcome, Outcome::Waits(Wait::Checks));
        assert_eq!(p.refs(), refs);
        assert!(!p.base.join("create").exists());
    }
}

#[tokio::test]
async fn a_pull_request_to_a_checked_out_branch_needs_the_operator() {
    let p = Project::new();
    p.commit("bead/a", "main", "a.txt", "a");
    git(&p.root, &["switch", "-q", "main"]);
    let held = p.run(&p.work("a", vec![step("main", Via::Pr)])).await;
    assert_eq!(kinds(&held), ["checked_out"]);
    assert!(held.release().is_some());
}

/// Merges the pull request of `bead/a` on GitHub, and gives the commit that
/// the pull request then has.
fn merge_on_github(p: &Project, rebase: bool) -> String {
    git(&p.root, &["switch", "-q", "-c", "gh", "develop"]);
    if rebase {
        // A new base gives the commits new ids.
        std::fs::write(p.root.join("n.txt"), "n").unwrap();
        git(&p.root, &["add", "n.txt"]);
        git(&p.root, &["commit", "-q", "-m", "n"]);
        git(&p.root, &["cherry-pick", "develop..bead/a"]);
    } else {
        git(&p.root, &["merge", "-q", "--squash", "bead/a"]);
        git(&p.root, &["commit", "-q", "-m", "a (#7)"]);
    }
    let merge = p.head("gh");
    git(&p.root, &["push", "-q", "origin", "gh:develop"]);
    git(&p.root, &["switch", "-q", "other"]);
    git(&p.root, &["branch", "-q", "-D", "gh"]);
    merge
}

#[tokio::test]
async fn a_squash_merge_on_github_belongs_to_the_beads_of_its_pull_request() {
    for rebase in [false, true] {
        let p = Project::new();
        p.commit("bead/a", "develop", "a.txt", "a");
        let head = p.commit("bead/a", "develop", "a2.txt", "a");
        let route = || vec![step("develop", Via::Pr), step("main", Via::Pr)];
        let work = p.work("a", route());
        p.run(&work).await;
        p.check_state(&head, "SUCCESS");
        assert!(matches!(
            p.run(&work).await.outcome,
            Outcome::PullRequest(_)
        ));
        let merge = merge_on_github(&p, rebase);
        p.pulls(&[pull("MERGED", "bead/a", "develop", &head, Some(&merge))]);
        p.check_state(&merge, "SUCCESS");
        let next = p.run(&work).await;
        if rebase {
            // The commit of another person has no bead.
            let Outcome::Held(holds) = &next.outcome else {
                panic!("{next:?}")
            };
            assert!(matches!(&holds[..], [Hold::UnknownCommits(c)] if c.len() == 1));
        } else {
            assert!(matches!(next.outcome, Outcome::PullRequest(_)), "{next:?}");
        }
        assert_eq!(next.step.unwrap().source, "develop");
    }
}

#[tokio::test]
async fn a_merged_pull_request_that_bdm_did_not_open_gives_no_owner() {
    let p = Project::new();
    let head = p.commit("bead/a", "develop", "a.txt", "a");
    let merge = merge_on_github(&p, false);
    p.pulls(&[pull("MERGED", "bead/a", "develop", &head, Some(&merge))]);
    p.check_state(&merge, "SUCCESS");
    let route = vec![step("develop", Via::Pr), step("main", Via::Pr)];
    let held = p.run(&p.work("a", route)).await;
    assert_eq!(kinds(&held), ["unknown_commits"]);
    assert!(held.release().is_some());
}

#[tokio::test]
async fn a_changed_workflow_holds_also_when_a_later_commit_takes_it_back() {
    let p = Project::new();
    p.commit("bead/a", "develop", ".github/x", "a");
    git(&p.root, &["switch", "-q", "bead/a"]);
    git(&p.root, &["rm", "-q", ".github/x"]);
    git(&p.root, &["commit", "-q", "-m", "back"]);
    git(&p.root, &["switch", "-q", "other"]);
    assert_eq!(
        kinds(&p.run(&p.work("a", to_develop())).await),
        ["workflows"]
    );
}

/// The record of another session on `bead/<bead>`.
fn session(bead: &str, route: Vec<RouteStep>, start: Option<&str>) -> Session {
    let promotion = SessionPromotion {
        base: "develop".to_owned(),
        to: if route.is_empty() { "none" } else { "x" }.to_owned(),
        route,
    };
    Session {
        owner: Owner::new(bead, Some(&promotion)),
        branch: format!("bead/{bead}"),
        start: start.map(str::to_owned),
    }
}

/// The blocker `a` with one commit, and `b` that starts at this commit. Gives
/// the start commit of `a` and the commit of `a`.
fn dependent(p: &Project) -> (String, String) {
    let start = p.head("develop");
    let a = p.commit("bead/a", "develop", "a.txt", "a");
    p.commit("bead/b", "bead/a", "b.txt", "b");
    (start, a)
}

fn work_of_b(p: &Project, a: &str, others: Vec<Session>) -> Work {
    Work {
        start: Some(a.to_owned()),
        others,
        ..p.work("b", to_main())
    }
}

fn refused(beads: &[&str]) -> Hold {
    Hold::BeadsRefuse(beads.iter().map(|bead| (*bead).to_owned()).collect())
}

#[tokio::test]
async fn a_dependent_bead_needs_the_permission_of_its_blocker() {
    let p = Project::new();
    let (start, a) = dependent(&p);
    let work = work_of_b(&p, &a, vec![session("a", Vec::new(), Some(&start))]);
    let before = p.refs();
    let held = p.run(&work).await;
    assert_eq!(held.outcome, Outcome::Held(vec![refused(&["a"])]));
    assert_eq!(p.refs(), before, "nothing was pushed");

    // The release moves the work of a, and the ledger keeps its bead: the
    // next stage asks again, also without the record of a.
    let pushed = p.release(&work, &held).await;
    assert_eq!(pushed.outcome, Outcome::Waits(Wait::Checks));
    p.check_state(work.head.as_deref().unwrap(), "SUCCESS");
    let held = p.run(&work).await;
    let moved = p.release(&work, &held).await;
    assert!(matches!(moved.outcome, Outcome::Merged(_)), "{moved:?}");
    let later = Work {
        others: Vec::new(),
        ..work
    };
    let held = p.run(&later).await;
    assert_eq!(held.outcome, Outcome::Held(vec![refused(&["a"])]));
    assert_eq!(held.step.unwrap().target, "main");
}

#[tokio::test]
async fn a_dependent_bead_moves_when_its_blocker_permits_the_stage() {
    let p = Project::new();
    let (start, a) = dependent(&p);
    let work = work_of_b(&p, &a, vec![session("a", to_develop(), Some(&start))]);
    let moved = p.checked(&work).await;
    assert!(matches!(moved.outcome, Outcome::Merged(_)), "{moved:?}");
    // a permits develop, but not main.
    let held = p.run(&work).await;
    assert_eq!(held.outcome, Outcome::Held(vec![refused(&["a"])]));
}

#[tokio::test]
async fn the_ledger_gives_the_permission_of_a_promoted_blocker() {
    let p = Project::new();
    let (_, a) = dependent(&p);
    git(&p.root, &["branch", "feature/x", "develop"]);
    let blocker = Work {
        others: vec![session("b", Vec::new(), Some(&a))],
        ..p.work("a", vec![step("feature/x", Via::Merge)])
    };
    let moved = p.checked(&blocker).await;
    assert!(matches!(moved.outcome, Outcome::Merged(_)));
    // The session and the branch of a are gone.
    git(&p.root, &["branch", "-q", "-D", "bead/a"]);
    let held = p.run(&work_of_b(&p, &a, Vec::new())).await;
    assert_eq!(held.outcome, Outcome::Held(vec![refused(&["a"])]));

    // The work of a blocker that is in the target already needs nothing.
    let p = Project::new();
    let a = p.commit("bead/a", "develop", "a.txt", "a");
    p.to_develop("a", to_develop()).await;
    p.commit("bead/b", "bead/a", "b.txt", "b");
    let others = vec![session("a", Vec::new(), None)];
    let moved = p.checked(&work_of_b(&p, &a, others)).await;
    assert!(matches!(moved.outcome, Outcome::Merged(_)), "{moved:?}");
}

#[tokio::test]
async fn a_merge_of_another_session_branch_needs_its_permission() {
    let p = Project::new();
    let start = p.head("develop");
    p.commit("bead/a", "develop", "a.txt", "a");
    p.commit("bead/b", "develop", "b.txt", "b");
    git(&p.root, &["switch", "-q", "bead/b"]);
    git(&p.root, &["merge", "-q", "--no-edit", "bead/a"]);
    git(&p.root, &["switch", "-q", "other"]);
    let with = |others| Work {
        others,
        ..p.work("b", to_develop())
    };
    let none = with(vec![session("a", Vec::new(), Some(&start))]);
    let held = p.run(&none).await;
    assert_eq!(held.outcome, Outcome::Held(vec![refused(&["a"])]));
    // Without a record of a, bdm does not know the permission. The branch of a
    // does not change this.
    assert_eq!(kinds(&p.run(&with(Vec::new())).await), ["unknown_commits"]);
    git(&p.root, &["branch", "-q", "-D", "bead/a"]);
    assert_eq!(kinds(&p.run(&with(Vec::new())).await), ["unknown_commits"]);

    // A fast-forward leaves no merge commit.
    let a = p.commit("bead/a", "develop", "a2.txt", "a");
    git(&p.root, &["branch", "-q", "-f", "bead/b", "bead/a"]);
    let own = p.commit("bead/b", "develop", "b2.txt", "b");
    let held = p.run(&with(Vec::new())).await;
    assert_eq!(
        held.outcome,
        Outcome::Held(vec![Hold::UnknownCommits(vec![a])])
    );
    let some = with(vec![session("a", to_develop(), Some(&start))]);
    let moved = p.checked(&some).await;
    assert_eq!(moved.outcome, Outcome::Merged(own));
}

#[tokio::test]
async fn a_blocker_does_not_need_the_permission_of_its_dependent_bead() {
    let p = Project::new();
    let (_, a) = dependent(&p);
    let work = |start| Work {
        others: vec![session("b", Vec::new(), start)],
        ..p.work("a", to_develop())
    };
    // Without the start of b, the commit can be its work.
    let held = p.run(&work(None)).await;
    assert_eq!(held.outcome, Outcome::Held(vec![refused(&["b"])]));
    let moved = p.checked(&work(Some(&a))).await;
    assert_eq!(moved.outcome, Outcome::Merged(a));
}

#[tokio::test]
async fn a_deleted_branch_of_another_bead_gives_no_permission() {
    let p = Project::new();
    let (start, a) = dependent(&p);
    git(&p.root, &["branch", "-q", "-D", "bead/a"]);
    let held = p.run(&work_of_b(&p, &a, Vec::new())).await;
    let unknown = Hold::UnknownCommits(vec![a.clone()]);
    assert_eq!(held.outcome, Outcome::Held(vec![unknown]));
    assert!(held.release().is_some());
    // The record is there: a can have made each commit after its start.
    let others = vec![session("a", Vec::new(), Some(&start))];
    let held = p.run(&work_of_b(&p, &a, others)).await;
    assert_eq!(kinds(&held), ["unknown_commits", "beads_refuse"]);
}

#[tokio::test]
async fn an_old_record_without_a_start_commit_holds() {
    let p = Project::new();
    let head = p.commit("bead/a", "develop", "a.txt", "a");
    let old = Work {
        start: None,
        ..p.work("a", to_main())
    };
    let held = p.run(&old).await;
    let unknown = Hold::UnknownCommits(vec![head.clone()]);
    assert_eq!(held.outcome, Outcome::Held(vec![unknown]));
    p.release(&old, &held).await;
    p.check_state(&head, "SUCCESS");
    let held = p.run(&old).await;
    assert_eq!(p.release(&old, &held).await.outcome, Outcome::Merged(head));
    // The release gives no owner, so the next stage asks again.
    assert_eq!(kinds(&p.run(&old).await), ["unknown_commits"]);
}

#[tokio::test]
async fn a_second_session_proves_the_work_of_the_same_bead() {
    let p = Project::new();
    let start = p.head("develop");
    let first = p.commit("bead/a", "develop", "a.txt", "a");
    git(&p.root, &["branch", "bead/a-2", "bead/a"]);
    let last = p.commit("bead/a-2", "bead/a", "b.txt", "b");
    let work = |start: Option<&str>| Work {
        branch: "bead/a-2".to_owned(),
        head: Some(last.clone()),
        start: Some(first.clone()),
        others: vec![session("a", Vec::new(), start)],
        ..p.work("a", to_develop())
    };
    let held = p.run(&work(None)).await;
    let unknown = Hold::UnknownCommits(vec![first.clone()]);
    assert_eq!(held.outcome, Outcome::Held(vec![unknown]));
    // The confirmation of the promoted session applies.
    let moved = p.checked(&work(Some(&start))).await;
    assert_eq!(moved.outcome, Outcome::Merged(last.clone()));
}

#[tokio::test]
async fn a_branch_without_its_start_commit_is_not_the_work_after_it() {
    let p = Project::new();
    let (start, a) = dependent(&p);
    // The agent of b replaces the commit of a by a new one.
    git(&p.root, &["branch", "-q", "-f", "bead/b", "develop"]);
    p.commit("bead/b", "develop", "a.txt", "a changed");
    let others = vec![session("a", Vec::new(), Some(&start))];
    let held = p.run(&work_of_b(&p, &a, others)).await;
    assert_eq!(kinds(&held), ["unknown_commits"]);
}
