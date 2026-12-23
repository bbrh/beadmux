//! The start point of a worker whose bead has verified blockers.
//!
//! A worker starts in a new worktree at `HEAD` of the project root (8.9). A
//! run ends without a merge, so the commit of a verified blocker is usually
//! not in `HEAD`. The dependent worker needs that commit. Thus, before the
//! start, `bdm` makes the session branch `bead/<id>` at the commit of the
//! blocker. The start then uses this branch, because the worktree start
//! takes a branch that exists.
//!
//! `bdm` does not merge. When two blockers are on separate branches, no one
//! commit has both changes, and the bead needs the operator
//! ([`StartPointError::Hold`]).

use std::ffi::OsString;
use std::path::Path;

use super::select::Prerequisite;
use crate::error::CoreError;
use crate::worktree::{STATE_TIMEOUT, default_branch, is_commit_id, is_valid_branch_name, run_git};

/// Where the worktree of a worker starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartPoint {
    /// `HEAD` of the project root has the commits of all blockers. The
    /// start needs no preparation.
    Head,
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
    /// A git command failed.
    #[error(transparent)]
    Git(#[from] CoreError),
}

/// Prepares the start point of the worker of the bead `bead_id` in the
/// repository of `project_root`. `after` gives the verified blockers of the
/// bead with their commits.
///
/// - All commits are in `HEAD`: [`StartPoint::Head`], and nothing changes.
/// - One commit has all other commits that are not in `HEAD`: the branch
///   `bead/<id>` at this commit. `bdm` makes the branch when it does not
///   exist. A branch that exists must have the commit.
/// - Else: [`StartPointError::Hold`]. `bdm` does not merge.
pub async fn prepare_start_point(
    project_root: &Path,
    bead_id: &str,
    after: &[Prerequisite],
) -> Result<StartPoint, StartPointError> {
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
        if !is_ancestor(project_root, &blocker.commit, "HEAD").await? {
            missing.push(blocker);
        }
    }
    if missing.is_empty() {
        return Ok(StartPoint::Head);
    }
    let Some(top) = top_commit(project_root, &missing).await? else {
        let beads: Vec<&str> = missing.iter().map(|b| b.bead.as_str()).collect();
        let text = format!(
            "the blockers {} are on separate branches. Integrate them into one branch first",
            beads.join(", ")
        );
        return Err(StartPointError::Hold(text));
    };
    let branch = default_branch(bead_id);
    if !is_valid_branch_name(&branch) {
        let text = format!("{branch:?} is not a valid branch name");
        return Err(StartPointError::Hold(text));
    }
    match branch_head(project_root, &branch).await? {
        Some(head) => {
            if !is_ancestor(project_root, &top.commit, &head).await? {
                let text = format!(
                    "the branch {branch} exists and does not have the commit of the blocker {}",
                    top.bead
                );
                return Err(StartPointError::Hold(text));
            }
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
async fn has_commit(project_root: &Path, oid: &str) -> bool {
    let object = format!("{oid}^{{commit}}");
    let args: Vec<OsString> = vec!["cat-file".into(), "-e".into(), object.into()];
    run_git(project_root, &args, STATE_TIMEOUT).await.is_ok()
}

/// True when `commit` is `descendant` or one of its ancestors: no commit is
/// in `commit` and not in `descendant`.
async fn is_ancestor(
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
async fn branch_head(project_root: &Path, branch: &str) -> Result<Option<String>, CoreError> {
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

    fn hold(result: Result<StartPoint, StartPointError>) -> String {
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
        let point = prepare_start_point(&root, "x.3", &after).await.unwrap();
        assert_eq!(point, StartPoint::Head);
        assert_eq!(
            prepare_start_point(&root, "x.3", &[]).await.unwrap(),
            StartPoint::Head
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
        let point = prepare_start_point(&root, "x.2", &after).await.unwrap();
        assert_eq!(point, expected);
        assert_eq!(branch_head(&root, "bead/x.2").await.unwrap(), Some(oid));
        // The project root keeps its branch and its files.
        assert_eq!(git(&root, &["branch", "--show-current"]), "main");
        assert!(!root.join("a.txt").exists());

        // A second call, for example for a second attempt, uses the branch
        // again, also after the worker made a commit on it.
        git(&root, &["checkout", "-q", "bead/x.2"]);
        commit(&root, "b.txt");
        git(&root, &["checkout", "-q", "main"]);
        let point = prepare_start_point(&root, "x.2", &after).await.unwrap();
        assert_eq!(point, expected);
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
        let point = prepare_start_point(&root, "x.3", &after).await.unwrap();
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
        let text = hold(prepare_start_point(&root, "x.3", &after).await);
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
        let text = hold(prepare_start_point(&root, "x.2", &[blocker("x.1", &oid)]).await);
        assert!(text.contains("the branch bead/x.2 exists"), "{text}");
        assert_eq!(branch_head(&root, "bead/x.2").await.unwrap(), head);

        for bad in ["", "HEAD", "--all", "0123abc"] {
            let text = hold(prepare_start_point(&root, "x.3", &[blocker("x.1", bad)]).await);
            assert!(text.contains("no commit id"), "{bad:?}: {text}");
        }
        let unknown = "0123456789abcdef0123456789abcdef01234567";
        let text = hold(prepare_start_point(&root, "x.3", &[blocker("x.1", unknown)]).await);
        assert!(text.contains("does not have the commit"), "{text}");
    }

    #[tokio::test]
    async fn outside_git_the_result_is_a_hold_or_a_git_error() {
        let dir = tempfile::tempdir().unwrap();
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let result = prepare_start_point(dir.path(), "x.1", &[blocker("x.0", oid)]).await;
        assert!(result.is_err(), "{result:?}");
        // Without a blocker, no git command runs.
        let point = prepare_start_point(dir.path(), "x.1", &[]).await.unwrap();
        assert_eq!(point, StartPoint::Head);
    }
}
