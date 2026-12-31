//! The start point of a worker whose bead has verified blockers.
//!
//! A worker starts in a new worktree at the base branch of its promotion
//! (8.25), else at `HEAD` of the project root (8.9): the base of the worker.
//! A run ends without a merge, so the commit of a verified blocker is usually
//! not in the base. The dependent worker needs that commit. Thus, before the
//! start, `bdm` makes the session branch `bead/<id>` at the commit of the
//! blocker. The start then uses this branch, because the worktree start
//! takes a branch that exists.
//!
//! `bdm` does not merge. When two blockers are on separate branches, no one
//! commit has both changes, and the bead needs the operator
//! ([`StartPointError::Hold`]). [`super::blockers`] finds this before the
//! claim, so the hold here is only for a change after that check.
//!
//! A worker starts only at a commit that the run knows: a commit of its
//! base, or the verified commit of a blocker. An agent in a sandbox
//! can write the branches below `refs/heads/bead`. Thus a session branch
//! that exists with other commits is not a start point: the bead needs the
//! operator. [`check_worker_start`] examines the worktree again after the
//! start, because a branch can change between the two steps.

use std::ffi::OsString;
use std::path::Path;

use super::handoff::one_line;
use super::select::{
    HostMerge, ManualBlocker, ManualBlockers, Prerequisite, UnmergedBranch, UnmergedWork,
};
use crate::error::CoreError;
use crate::merged::host_branch;
use crate::worktree::{
    STATE_TIMEOUT, base_head, default_branch, is_commit_id, is_valid_branch_name, present_heads,
    run_git,
};

/// Where the worktree of a worker starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartPoint {
    /// The base of the worker has the commits of all blockers. The start
    /// needs no preparation.
    Base,
    /// The session branch is at a commit that has the commits of all
    /// blockers.
    Branch {
        /// The session branch, for example `bead/x-1`.
        branch: String,
        /// The commit of the blocker that the branch has.
        commit: String,
    },
}

/// Why `bdm` cannot give a start point.
#[derive(Debug, thiserror::Error)]
pub enum StartPointError {
    /// The bead needs the operator. The text gives the reason.
    #[error("{0}")]
    Hold(String),
    /// `bdm` cannot read the promotion of the bead.
    #[error("{0}")]
    Read(String),
    /// A git command failed.
    #[error(transparent)]
    Git(#[from] CoreError),
}

/// The base of a worker as a revision for git and as a text for a message.
pub(super) struct Base {
    pub revision: String,
    pub text: String,
}

/// The base of a worker with the base branch `branch`
/// ([`crate::promote::SessionPromotion::base`], also from a session record).
/// `None`: `HEAD` of the project root. A branch that does not exist needs the
/// operator.
pub(super) async fn base_of(
    project_root: &Path,
    branch: Option<&str>,
) -> Result<Base, StartPointError> {
    let Some(branch) = branch else {
        return Ok(Base {
            revision: "HEAD".to_owned(),
            text: "HEAD of the project root".to_owned(),
        });
    };
    match base_head(project_root, host_branch(branch)).await {
        Ok(head) => Ok(Base {
            revision: head.commit,
            text: format!("the base branch {}", head.revision),
        }),
        Err(err @ (CoreError::MissingBaseBranch(_) | CoreError::InvalidBaseBranch(_))) => {
            Err(StartPointError::Hold(err.to_string()))
        }
        Err(err) => Err(err.into()),
    }
}

/// Prepares the start point of the worker of the bead `bead_id` in the
/// repository of `project_root`. `after` gives the verified blockers of the
/// bead with their commits. `base_branch` is the base branch of the worker
/// ([`base_of`]).
///
/// - All commits are in the base: [`StartPoint::Base`], and nothing changes.
///   A branch `bead/<id>` that exists must have no commit that is not in the
///   base.
/// - One commit has all other commits that are not in the base: the branch
///   `bead/<id>` at this commit. `bdm` makes the branch when it does not
///   exist. A branch that exists must be at this commit.
/// - Else: [`StartPointError::Hold`]. `bdm` does not merge.
pub async fn prepare_start_point(
    project_root: &Path,
    bead_id: &str,
    after: &[Prerequisite],
    base_branch: Option<&str>,
) -> Result<StartPoint, StartPointError> {
    let base = base_of(project_root, base_branch).await?;
    let mut missing: Vec<&Prerequisite> = Vec::new();
    for blocker in after {
        if !is_commit_id(&blocker.commit) {
            let text = format!(
                "the run record has no commit id for the blocker {}",
                blocker.bead
            );
            return Err(StartPointError::Hold(text));
        }
        if !has_commit(project_root, &blocker.commit).await {
            let text = format!(
                "the repository does not have the commit {} of the blocker {}",
                blocker.commit, blocker.bead
            );
            return Err(StartPointError::Hold(text));
        }
        if !is_ancestor(project_root, &blocker.commit, &base.revision).await? {
            missing.push(blocker);
        }
    }
    let branch = default_branch(bead_id);
    if missing.is_empty() {
        // The start takes a branch that exists (8.9).
        if is_valid_branch_name(&branch)
            && let Some(head) = branch_head(project_root, &branch).await?
            && !is_ancestor(project_root, &head, &base.revision).await?
        {
            let text = format!(
                "the branch {branch} exists and has commits that are not in {}. The run did not \
                 make them. {OPERATOR_STEPS}",
                base.text
            );
            return Err(StartPointError::Hold(text));
        }
        return Ok(StartPoint::Base);
    }
    let Some(top) = top_commit(project_root, &missing).await? else {
        let beads: Vec<&str> = missing.iter().map(|b| b.bead.as_str()).collect();
        let text = format!(
            "the blockers {} are on separate branches. Integrate them into one branch first",
            beads.join(", ")
        );
        return Err(StartPointError::Hold(text));
    };
    if !is_valid_branch_name(&branch) {
        let text = format!("{branch:?} is not a valid branch name");
        return Err(StartPointError::Hold(text));
    }
    match branch_head(project_root, &branch).await? {
        // A launch failed before, and the branch of that start stays.
        Some(head) if head.eq_ignore_ascii_case(&top.commit) => {}
        Some(_) => {
            let text = format!(
                "the branch {branch} exists and is not at the commit of the blocker {}. The run \
                 did not make its commits. {OPERATOR_STEPS}",
                top.bead
            );
            return Err(StartPointError::Hold(text));
        }
        None => {
            let args: Vec<OsString> = vec![
                "branch".into(),
                "--no-track".into(),
                branch.clone().into(),
                top.commit.clone().into(),
            ];
            run_git(project_root, &args, STATE_TIMEOUT).await?;
            tracing::info!(branch, commit = top.commit, "session branch made");
        }
    }
    Ok(StartPoint::Branch {
        branch,
        commit: top.commit.clone(),
    })
}

/// Asks the git host for the merge of a branch.
pub trait HostMerges: Sync {
    /// The merge commits of the merged pull requests from the branch `branch`
    /// with exactly the head commit `head`. Empty: no such pull request.
    /// `Err` gives the reason why the git host gives no answer.
    fn merge_commits(
        &self,
        branch: &str,
        head: &str,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send;
}

/// The branches of `manual` with commits that the worker of the bead would
/// not get. `base_branch` is the base branch of that worker ([`base_of`]).
///
/// - A branch that does not exist holds nothing, and a branch at the head that
///   the operator released holds nothing.
/// - A commit in the base or in the commit of a verified blocker is not
///   missing.
/// - A merged pull request of the branch head ends the hold, also after a squash
///   merge, but only when the base has the merge commit. `host` gets a question
///   only when git finds commits.
/// - An error holds ([`UnmergedWork::Unknown`], [`HostMerge::Unknown`]).
pub async fn unmerged_branches(
    project_root: &Path,
    manual: &ManualBlockers,
    base_branch: Option<&str>,
    host: &impl HostMerges,
) -> Vec<UnmergedBranch> {
    let mut found = Vec::new();
    for blocker in &manual.blockers {
        let work = unmerged_work(project_root, blocker, &manual.after, base_branch, host).await;
        let work = match work {
            Ok(None) => continue,
            Ok(Some(work)) => work,
            Err(error) => UnmergedWork::Unknown(error.to_string()),
        };
        found.push(UnmergedBranch {
            blocker: blocker.clone(),
            work,
        });
    }
    found
}

/// The work of one blocker for [`unmerged_branches`]. `None`: no hold.
async fn unmerged_work(
    project_root: &Path,
    blocker: &ManualBlocker,
    after: &[Prerequisite],
    base_branch: Option<&str>,
    host: &impl HostMerges,
) -> Result<Option<UnmergedWork>, StartPointError> {
    let Some(head) = branch_head(project_root, &blocker.branch).await? else {
        return Ok(None);
    };
    if blocker.released.as_deref() == Some(head.as_str()) {
        return Ok(None);
    }
    let base = base_of(project_root, base_branch).await?;
    let verified: Vec<String> = after.iter().map(|b| b.commit.clone()).collect();
    let mut known = present_heads(project_root, &verified).await?;
    known.push(base.revision.clone());
    let count = missing_commits(project_root, &head, &known).await?;
    if count == 0 {
        return Ok(None);
    }
    let host = match host.merge_commits(&blocker.branch, &head).await {
        Ok(merges) if merges.is_empty() => HostMerge::NotMerged,
        Ok(merges) => {
            // The local repository possibly does not have the merge commit.
            for merge in present_heads(project_root, &merges).await? {
                if is_ancestor(project_root, &merge, &base.revision).await? {
                    return Ok(None);
                }
            }
            HostMerge::NotInBase
        }
        Err(reason) => HostMerge::Unknown(host_reason(&reason)),
    };
    Ok(Some(UnmergedWork::Commits {
        count,
        base: base.text,
        host,
    }))
}

/// The most characters of an error of the git host in a hold reason.
const HOST_REASON_CHARS: usize = 200;

/// The error `reason` of the git host for a hold reason.
pub(super) fn host_reason(reason: &str) -> String {
    one_line(reason, HOST_REASON_CHARS)
}

/// Each blocker of `manual` with the reason why `bdm` cannot examine it.
pub fn all_unknown(manual: &ManualBlockers, reason: &str) -> Vec<UnmergedBranch> {
    let unknown = |blocker: &ManualBlocker| UnmergedBranch {
        blocker: blocker.clone(),
        work: UnmergedWork::Unknown(reason.to_owned()),
    };
    manual.blockers.iter().map(unknown).collect()
}

/// The number of commits in the history of `head` that no revision of `known`
/// has.
async fn missing_commits(
    project_root: &Path,
    head: &str,
    known: &[String],
) -> Result<u32, CoreError> {
    let mut args: Vec<OsString> = vec!["rev-list".into(), "--count".into(), head.into()];
    args.extend(known.iter().map(|revision| format!("^{revision}").into()));
    args.push("--".into());
    let stdout = run_git(project_root, &args, STATE_TIMEOUT).await?;
    // A count that is not a number must not end the hold.
    Ok(stdout.trim().parse().unwrap_or(u32::MAX))
}

/// What the operator can do with a session branch that the run cannot use.
const OPERATOR_STEPS: &str = "Take the bead over, or integrate or remove the branch";

/// Examines the worktree `worktree` of a worker that started a moment
/// before, against its start point `point`. `base_branch` is the base in the
/// record of the worker session ([`base_of`]).
///
/// - [`StartPoint::Base`]: the worktree has no commit that is not in the
///   base.
/// - [`StartPoint::Branch`]: the worktree is at the commit of the blocker.
///
/// The result is the head commit of the worktree: the base commit of the
/// attempt. Else the result is [`StartPointError::Hold`]: the worktree has
/// commits that the run does not know, and the worker must not continue.
pub async fn check_worker_start(
    project_root: &Path,
    worktree: &Path,
    point: &StartPoint,
    base_branch: Option<&str>,
) -> Result<String, StartPointError> {
    let head = head_of(worktree).await?;
    check_known_commit(project_root, &head, point, base_branch).await?;
    Ok(head)
}

/// Does the check of [`check_worker_start`] for a worker that started before
/// a crash, and that possibly made commits after it. `start` is the commit in
/// the record of the worker session: the head of its worktree at the start.
/// The worktree must have this commit now.
pub async fn check_adopted_start(
    project_root: &Path,
    worktree: &Path,
    start: &str,
    point: &StartPoint,
    base_branch: Option<&str>,
) -> Result<(), StartPointError> {
    if !is_commit_id(start) {
        let text = "the session record has no commit id for the start".to_owned();
        return Err(StartPointError::Hold(text));
    }
    check_known_commit(project_root, start, point, base_branch).await?;
    let head = head_of(worktree).await?;
    if is_ancestor(project_root, start, &head).await? {
        return Ok(());
    }
    Err(StartPointError::Hold(format!(
        "the worktree is at the commit {head}, and it does not have the commit {start} where the \
         session started. {OPERATOR_STEPS}"
    )))
}

/// The head commit of the worktree `worktree`.
async fn head_of(worktree: &Path) -> Result<String, CoreError> {
    let args: Vec<OsString> = vec![
        "rev-parse".into(),
        "--verify".into(),
        "HEAD^{commit}".into(),
    ];
    let stdout = run_git(worktree, &args, STATE_TIMEOUT).await?;
    Ok(stdout.trim().to_owned())
}

/// Checks that a worker with the start point `point` can start at the commit
/// `head` ([`check_worker_start`]).
async fn check_known_commit(
    project_root: &Path,
    head: &str,
    point: &StartPoint,
    base_branch: Option<&str>,
) -> Result<(), StartPointError> {
    let base = base_of(project_root, base_branch).await?;
    let known = match point {
        StartPoint::Base => is_ancestor(project_root, head, &base.revision).await?,
        StartPoint::Branch { commit, .. } => head.eq_ignore_ascii_case(commit),
    };
    if known {
        return Ok(());
    }
    let expected = match point {
        StartPoint::Base => format!("a commit of {}", base.text),
        StartPoint::Branch { commit, .. } => format!("the commit {commit} of the blocker"),
    };
    let text = format!(
        "the worktree starts at the commit {head}, not at {expected}. The run did not make \
         the other commits. {OPERATOR_STEPS}"
    );
    Err(StartPointError::Hold(text))
}

/// The blocker of `missing` whose commit has the commits of all others.
async fn top_commit<'a>(
    project_root: &Path,
    missing: &[&'a Prerequisite],
) -> Result<Option<&'a Prerequisite>, CoreError> {
    for candidate in missing {
        let mut has_all = true;
        for other in missing {
            if !is_ancestor(project_root, &other.commit, &candidate.commit).await? {
                has_all = false;
                break;
            }
        }
        if has_all {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// True when the repository has the commit `oid`.
pub(super) async fn has_commit(project_root: &Path, oid: &str) -> bool {
    let object = format!("{oid}^{{commit}}");
    let args: Vec<OsString> = vec!["cat-file".into(), "-e".into(), object.into()];
    run_git(project_root, &args, STATE_TIMEOUT).await.is_ok()
}

/// True when `commit` is `descendant` or one of its ancestors: no commit is
/// in `commit` and not in `descendant`.
pub(super) async fn is_ancestor(
    project_root: &Path,
    commit: &str,
    descendant: &str,
) -> Result<bool, CoreError> {
    let args: Vec<OsString> = vec![
        "rev-list".into(),
        "--count".into(),
        commit.into(),
        format!("^{descendant}").into(),
        "--".into(),
    ];
    let stdout = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(stdout.trim() == "0")
}

/// The head commit of the local branch `branch`. `None` without the branch.
pub(super) async fn branch_head(
    project_root: &Path,
    branch: &str,
) -> Result<Option<String>, CoreError> {
    let args: Vec<OsString> = vec![
        "for-each-ref".into(),
        "--format=%(objectname)".into(),
        format!("refs/heads/{branch}").into(),
    ];
    let stdout = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(stdout.lines().next().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "-c",
                "commit.gpgsign=false",
            ])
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

    /// Makes a commit with the file `name` on the branch that is checked
    /// out, and returns its id.
    fn commit(dir: &Path, name: &str) -> String {
        std::fs::write(dir.join(name), name).unwrap();
        git(dir, &["add", name]);
        git(dir, &["commit", "-q", "-m", name]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// A repository with one commit on `main`.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        commit(&root, "README.md");
        (dir, root)
    }

    /// Makes the branch `branch` at `main` with one commit, as a worker
    /// does, and goes back to `main`. Returns the commit.
    fn work(root: &Path, branch: &str, from: &str, file: &str) -> String {
        git(root, &["checkout", "-q", "-b", branch, from]);
        let oid = commit(root, file);
        git(root, &["checkout", "-q", "main"]);
        oid
    }

    fn blocker(bead: &str, commit: &str) -> Prerequisite {
        Prerequisite {
            bead: bead.to_owned(),
            commit: commit.to_owned(),
        }
    }

    fn hold<T: std::fmt::Debug>(result: Result<T, StartPointError>) -> String {
        match result {
            Err(StartPointError::Hold(text)) => text,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn commits_in_head_need_no_branch() {
        let (_dir, root) = repo();
        let first = git(&root, &["rev-parse", "HEAD"]);
        let second = commit(&root, "a.txt");
        let after = [blocker("x.1", &first), blocker("x.2", &second)];
        let point = prepare_start_point(&root, "x.3", &after, None)
            .await
            .unwrap();
        assert_eq!(point, StartPoint::Base);
        assert_eq!(
            prepare_start_point(&root, "x.3", &[], None).await.unwrap(),
            StartPoint::Base
        );
        assert_eq!(branch_head(&root, "bead/x.3").await.unwrap(), None);
    }

    #[tokio::test]
    async fn one_blocker_branch_gives_the_session_branch_at_its_commit() {
        let (_dir, root) = repo();
        let oid = work(&root, "bead/x.1", "main", "a.txt");
        let after = [blocker("x.1", &oid)];
        let expected = StartPoint::Branch {
            branch: "bead/x.2".to_owned(),
            commit: oid.clone(),
        };
        let point = prepare_start_point(&root, "x.2", &after, None)
            .await
            .unwrap();
        assert_eq!(point, expected);
        assert_eq!(branch_head(&root, "bead/x.2").await.unwrap(), Some(oid));
        // The project root keeps its branch and its files.
        assert_eq!(git(&root, &["branch", "--show-current"]), "main");
        assert!(!root.join("a.txt").exists());

        // A second call, for example after a failed launch, uses the branch
        // again.
        let point = prepare_start_point(&root, "x.2", &after, None)
            .await
            .unwrap();
        assert_eq!(point, expected);

        // A branch with a commit that the run does not know is not a start
        // point, and bdm does not change the branch.
        git(&root, &["checkout", "-q", "bead/x.2"]);
        let planted = commit(&root, "b.txt");
        git(&root, &["checkout", "-q", "main"]);
        let text = hold(prepare_start_point(&root, "x.2", &after, None).await);
        assert!(
            text.contains("is not at the commit of the blocker x.1"),
            "{text}"
        );
        assert!(text.contains("Take the bead over"), "{text}");
        assert_eq!(branch_head(&root, "bead/x.2").await.unwrap(), Some(planted));
    }

    #[tokio::test]
    async fn a_session_branch_with_unknown_commits_is_no_start_at_head() {
        let (_dir, root) = repo();
        let base = git(&root, &["rev-parse", "HEAD"]);
        // A branch without a commit of its own is a start, also when HEAD
        // has new commits.
        git(&root, &["branch", "bead/x.1", "main"]);
        commit(&root, "a.txt");
        let point = prepare_start_point(&root, "x.1", &[], None).await.unwrap();
        assert_eq!(point, StartPoint::Base);
        let after = [blocker("x.0", &base)];
        let point = prepare_start_point(&root, "x.1", &after, None)
            .await
            .unwrap();
        assert_eq!(point, StartPoint::Base);

        // A commit on the branch that is not in HEAD needs the operator.
        let planted = work(&root, "bead/x.2", "main", "b.txt");
        for after in [&[][..], &after[..]] {
            let text = hold(prepare_start_point(&root, "x.2", after, None).await);
            assert!(text.contains("the branch bead/x.2 exists"), "{text}");
            assert!(text.contains("commits that are not in HEAD"), "{text}");
        }
        assert_eq!(branch_head(&root, "bead/x.2").await.unwrap(), Some(planted));
    }

    /// Adds a worktree for `branch` below `dir`, as the start of a session
    /// does. A branch that does not exist starts at `HEAD`.
    fn add_worktree(dir: &Path, root: &Path, branch: &str) -> PathBuf {
        let path = dir.join(branch.replace('/', "-"));
        let place = path.display().to_string();
        let exists = !git(root, &["branch", "--list", branch]).is_empty();
        if exists {
            git(root, &["worktree", "add", "-q", &place, branch]);
        } else {
            git(
                root,
                &["worktree", "add", "-q", "-b", branch, &place, "HEAD"],
            );
        }
        path
    }

    #[tokio::test]
    async fn the_check_after_the_start_finds_commits_that_the_run_does_not_know() {
        let (dir, root) = repo();
        // A new branch at HEAD is a known start.
        let tree = add_worktree(dir.path(), &root, "bead/x.1");
        let base = check_worker_start(&root, &tree, &StartPoint::Base, None)
            .await
            .unwrap();
        assert_eq!(base, git(&root, &["rev-parse", "HEAD"]));
        // HEAD of the project root can get commits after the start.
        commit(&root, "later.txt");
        check_worker_start(&root, &tree, &StartPoint::Base, None)
            .await
            .unwrap();
        // A commit in the worktree that is not in HEAD is not known.
        let planted = commit(&tree, "planted.txt");
        let text = hold(check_worker_start(&root, &tree, &StartPoint::Base, None).await);
        assert!(text.contains(&planted), "{text}");
        assert!(text.contains("not at a commit of HEAD"), "{text}");

        // The branch of a dependent bead is at the commit of the blocker.
        let oid = work(&root, "bead/x.2", "main", "a.txt");
        let after = [blocker("x.2", &oid)];
        let point = prepare_start_point(&root, "x.3", &after, None)
            .await
            .unwrap();
        let tree = add_worktree(dir.path(), &root, "bead/x.3");
        check_worker_start(&root, &tree, &point, None)
            .await
            .unwrap();
        // The branch got a commit between the two steps.
        let planted = commit(&tree, "planted.txt");
        let text = hold(check_worker_start(&root, &tree, &point, None).await);
        assert!(text.contains(&planted), "{text}");
        assert!(
            text.contains(&format!("not at the commit {oid} of the blocker")),
            "{text}"
        );

        // A directory that is not a worktree gives a git error.
        let other = tempfile::tempdir().unwrap();
        let result = check_worker_start(&root, other.path(), &StartPoint::Base, None).await;
        assert!(matches!(result, Err(StartPointError::Git(_))), "{result:?}");
    }

    #[tokio::test]
    async fn an_adopted_worker_needs_a_known_start_and_can_have_commits() {
        let (dir, root) = repo();
        let tree = add_worktree(dir.path(), &root, "bead/x.1");
        let start = git(&root, &["rev-parse", "HEAD"]);
        let point = StartPoint::Base;
        let made = commit(&tree, "work.txt");
        check_adopted_start(&root, &tree, &start, &point, None)
            .await
            .unwrap();
        // The session started at a commit that the run does not know.
        let text = hold(check_adopted_start(&root, &tree, &made, &point, None).await);
        assert!(text.contains("not at a commit of HEAD"), "{text}");
        let text = hold(check_adopted_start(&root, &tree, "", &point, None).await);
        assert!(text.contains("no commit id"), "{text}");
        // The start is known, and the worktree does not have it now.
        let later = commit(&root, "later.txt");
        let text = hold(check_adopted_start(&root, &tree, &later, &point, None).await);
        assert!(
            text.contains(&format!("does not have the commit {later}")),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_chain_of_blockers_starts_at_the_last_commit() {
        let (_dir, root) = repo();
        let first = work(&root, "bead/x.1", "main", "a.txt");
        let second = work(&root, "bead/x.2", "bead/x.1", "b.txt");
        // One blocker is in HEAD, and the two others are a chain.
        let base = git(&root, &["rev-parse", "HEAD"]);
        let after = [
            blocker("x.1", &first),
            blocker("x.0", &base),
            blocker("x.2", &second),
        ];
        let point = prepare_start_point(&root, "x.3", &after, None)
            .await
            .unwrap();
        let expected = StartPoint::Branch {
            branch: "bead/x.3".to_owned(),
            commit: second,
        };
        assert_eq!(point, expected);
    }

    #[tokio::test]
    async fn two_separate_blocker_branches_need_the_operator() {
        let (_dir, root) = repo();
        let first = work(&root, "bead/x.1", "main", "a.txt");
        let second = work(&root, "bead/x.2", "main", "b.txt");
        let after = [blocker("x.1", &first), blocker("x.2", &second)];
        let text = hold(prepare_start_point(&root, "x.3", &after, None).await);
        assert!(text.contains("x.1, x.2"), "{text}");
        assert!(text.contains("separate branches"), "{text}");
        // bdm made no branch and no merge.
        assert_eq!(branch_head(&root, "bead/x.3").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_branch_without_the_commit_and_a_bad_commit_need_the_operator() {
        let (_dir, root) = repo();
        let oid = work(&root, "bead/x.1", "main", "a.txt");
        // The session branch exists at main, without the commit of x.1.
        git(&root, &["branch", "bead/x.2", "main"]);
        let head = branch_head(&root, "bead/x.2").await.unwrap();
        let text = hold(prepare_start_point(&root, "x.2", &[blocker("x.1", &oid)], None).await);
        assert!(text.contains("the branch bead/x.2 exists"), "{text}");
        assert_eq!(branch_head(&root, "bead/x.2").await.unwrap(), head);

        for bad in ["", "HEAD", "--all", "0123abc"] {
            let text = hold(prepare_start_point(&root, "x.3", &[blocker("x.1", bad)], None).await);
            assert!(text.contains("no commit id"), "{bad:?}: {text}");
        }
        let unknown = "0123456789abcdef0123456789abcdef01234567";
        let text = hold(prepare_start_point(&root, "x.3", &[blocker("x.1", unknown)], None).await);
        assert!(text.contains("does not have the commit"), "{text}");
    }

    #[tokio::test]
    async fn outside_git_the_result_is_a_hold_or_a_git_error() {
        let dir = tempfile::tempdir().unwrap();
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let result = prepare_start_point(dir.path(), "x.1", &[blocker("x.0", oid)], None).await;
        assert!(result.is_err(), "{result:?}");
        // Without a blocker, bdm cannot read the session branch.
        let result = prepare_start_point(dir.path(), "x.1", &[], None).await;
        assert!(matches!(result, Err(StartPointError::Git(_))), "{result:?}");
    }

    #[tokio::test]
    async fn a_worker_with_a_base_branch_starts_at_that_branch() {
        let (_dir, root) = repo();
        let feature = work(&root, "feature/a", "main", "a.txt");
        let base = Some("feature/a");
        // The commit of the blocker is in the base, but not in HEAD.
        let after = [blocker("x.1", &feature)];
        let point = prepare_start_point(&root, "x.2", &after, base).await;
        assert_eq!(point.unwrap(), StartPoint::Base);
        assert_eq!(branch_head(&root, "bead/x.2").await.unwrap(), None);

        // The project root is at main, and the worktree at the base.
        let tree = root.join("tree");
        let path = tree.to_str().unwrap();
        git(
            &root,
            &["worktree", "add", "-q", "--detach", path, &feature],
        );
        let point = StartPoint::Base;
        check_worker_start(&root, &tree, &point, base)
            .await
            .unwrap();
        let text = hold(check_worker_start(&root, &tree, &point, None).await);
        assert!(text.contains("HEAD of the project root"), "{text}");

        // A commit of HEAD that the base does not have is not known.
        commit(&root, "b.txt");
        git(&root, &["branch", "bead/x.3", "main"]);
        let text = hold(prepare_start_point(&root, "x.3", &[], base).await);
        assert!(text.contains("not in the base branch feature/a"), "{text}");

        let text = hold(prepare_start_point(&root, "x.4", &[], Some("develop")).await);
        assert!(text.contains("the base branch develop"), "{text}");
    }

    /// A git host that gets no question.
    struct NoHost;

    impl HostMerges for NoHost {
        async fn merge_commits(&self, branch: &str, _: &str) -> Result<Vec<String>, String> {
            panic!("a question about {branch}")
        }
    }

    /// A git host without `gh`.
    struct WithoutGh;

    impl HostMerges for WithoutGh {
        async fn merge_commits(&self, _: &str, _: &str) -> Result<Vec<String>, String> {
            Err("gh is not installed".to_owned())
        }
    }

    #[tokio::test]
    async fn a_manual_branch_counts_only_the_commits_that_the_worker_would_miss() {
        let (_dir, root) = repo();
        let first = work(&root, "bead/x.1", "main", "a.txt");
        work(&root, "bead/x.2", "bead/x.1", "b.txt");
        let mut manual = ManualBlockers {
            bead: "x.3".to_owned(),
            blockers: vec![ManualBlocker {
                bead: "x.2".to_owned(),
                branch: "bead/x.1".to_owned(),
                released: None,
            }],
            after: vec![blocker("x.1", &first)],
        };
        // The start point has the commit of the verified blocker.
        assert_eq!(unmerged_branches(&root, &manual, None, &NoHost).await, []);
        manual.blockers[0].branch = "bead/x.2".to_owned();
        let found = unmerged_branches(&root, &manual, None, &WithoutGh).await;
        let work = UnmergedWork::Commits {
            count: 1,
            base: "HEAD of the project root".to_owned(),
            host: HostMerge::Unknown("gh is not installed".to_owned()),
        };
        assert_eq!(found[0].work, work);

        // The base of the worker decides, and an error holds.
        git(&root, &["branch", "develop", "bead/x.2"]);
        let found = unmerged_branches(&root, &manual, Some("develop"), &NoHost).await;
        assert_eq!(found, []);
        let found = unmerged_branches(&root, &manual, Some("nope"), &NoHost).await;
        assert!(matches!(found[0].work, UnmergedWork::Unknown(_)));
        assert!(found[0].to_string().contains("nope"), "{}", found[0]);
        // A branch that does not exist holds nothing.
        manual.blockers[0].branch = "bead/x.9".to_owned();
        let found = unmerged_branches(&root, &manual, Some("nope"), &NoHost).await;
        assert_eq!(found, []);
    }
}
