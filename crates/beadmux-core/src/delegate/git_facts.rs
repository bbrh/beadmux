//! The git facts of the beads of a run, for the reconcile step
//! ([`super::reconcile`]).
//!
//! The functions only read. Each git call has `--no-optional-locks`, so no
//! call refreshes an index. One read makes at most two git calls for all
//! beads, and at most three more for each bead.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::fsutil::blocking;
use crate::worktree::{
    NO_OPTIONAL_LOCKS, STATE_TIMEOUT, StateCheck, WorktreeCounts, is_commit_id, run_git,
};

/// What the reconcile step asks about the branch and the worktree of one
/// bead. The values come from the run record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitQuery {
    /// The worktree. `None`: do not read a worktree.
    pub worktree: Option<PathBuf>,
    /// The session branch.
    pub branch: Option<String>,
    /// The commit where the work of the bead started.
    pub base: Option<String>,
    /// The commit of the last check.
    pub result: Option<String>,
    /// The state of `worktree`, when the caller knows it. Else the read
    /// runs `git status`.
    pub counts: Option<WorktreeCounts>,
}

/// The worktree of a bead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeFact {
    /// The query has no worktree.
    NotAsked,
    /// The directory does not exist.
    Missing,
    /// `bdm` cannot read the git state of the worktree.
    Unreadable,
    /// The worktree exists.
    Present {
        /// The number of files with a change that is not committed, the
        /// untracked files included.
        uncommitted: u32,
        /// The worktree has the session branch checked out.
        on_branch: bool,
    },
}

/// The session branch of a bead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchFact {
    /// The query has no branch.
    NotAsked,
    /// The repository does not have the branch.
    Missing,
    /// `bdm` cannot read the branches.
    Unreadable,
    /// The branch exists.
    Head {
        /// The head commit.
        commit: String,
        /// The head against [`GitQuery::base`].
        base: Relation,
        /// The head against [`GitQuery::result`].
        result: Relation,
    },
}

/// The head of a branch against a commit of the run record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// The query has no commit.
    NotAsked,
    /// `bdm` cannot compare the two, for example because the repository
    /// does not have the commit.
    Unreadable,
    /// The branch has the commit.
    Has {
        /// The number of commits after it.
        ahead: u32,
    },
    /// The branch does not have the commit.
    Lost,
}

/// The git facts of one bead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFacts {
    /// The worktree.
    pub worktree: TreeFact,
    /// The session branch.
    pub branch: BranchFact,
}

impl GitFacts {
    /// The facts when `bdm` cannot read git.
    pub fn unreadable() -> Self {
        Self {
            worktree: TreeFact::Unreadable,
            branch: BranchFact::Unreadable,
        }
    }
}

/// Reads the facts for each query, in the order of `queries`, in the
/// repository of `project_root`. An error gives an unreadable fact.
pub async fn read_git_facts(project_root: &Path, queries: &[GitQuery]) -> Vec<GitFacts> {
    if queries.is_empty() {
        return Vec::new();
    }
    let heads = known(branch_heads(project_root).await, "the branches");
    // The check needs no base branch for the uncommitted files.
    let check = if queries.iter().any(needs_status) {
        known(
            StateCheck::load(project_root, Some("HEAD")).await,
            "the worktrees",
        )
    } else {
        None
    };
    let mut facts = Vec::with_capacity(queries.len());
    for query in queries {
        facts.push(GitFacts {
            worktree: tree_fact(check.as_ref(), query).await,
            branch: branch_fact(project_root, heads.as_ref(), query).await,
        });
    }
    facts
}

/// The value of `result`. An error goes to the log.
fn known<T>(result: Result<T, CoreError>, what: &str) -> Option<T> {
    result
        .inspect_err(|error| tracing::warn!(%error, "cannot read {what} of a run"))
        .ok()
}

fn needs_status(query: &GitQuery) -> bool {
    query.worktree.is_some() && query.counts.is_none()
}

async fn tree_fact(check: Option<&StateCheck>, query: &GitQuery) -> TreeFact {
    let Some(path) = &query.worktree else {
        return TreeFact::NotAsked;
    };
    if let Some(counts) = &query.counts {
        return TreeFact::Present {
            uncommitted: counts.uncommitted(),
            on_branch: counts.head.is_some(),
        };
    }
    let dir = path.clone();
    let exists = blocking(move || {
        Ok(match std::fs::symlink_metadata(&dir) {
            Ok(_) => Some(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Some(false),
            Err(_) => None,
        })
    });
    match (exists.await, check) {
        (Ok(Some(false)), _) => TreeFact::Missing,
        (Ok(Some(true)), Some(check)) => match known(check.uncommitted(path).await, "a worktree") {
            Some((uncommitted, branch)) => TreeFact::Present {
                uncommitted,
                on_branch: branch.is_some() && branch == query.branch,
            },
            None => TreeFact::Unreadable,
        },
        _ => TreeFact::Unreadable,
    }
}

async fn branch_fact(
    project_root: &Path,
    heads: Option<&HashMap<String, String>>,
    query: &GitQuery,
) -> BranchFact {
    let Some(branch) = &query.branch else {
        return BranchFact::NotAsked;
    };
    let Some(heads) = heads else {
        return BranchFact::Unreadable;
    };
    let Some(head) = heads.get(branch) else {
        return BranchFact::Missing;
    };
    BranchFact::Head {
        commit: head.clone(),
        base: relation(project_root, query.base.as_deref(), head).await,
        result: relation(project_root, query.result.as_deref(), head).await,
    }
}

/// The commit `head` against `commit`. The same commit needs no git call.
async fn relation(project_root: &Path, commit: Option<&str>, head: &str) -> Relation {
    let Some(commit) = commit else {
        return Relation::NotAsked;
    };
    if commit.eq_ignore_ascii_case(head) {
        return Relation::Has { ahead: 0 };
    }
    if !is_commit_id(commit) {
        return Relation::Unreadable;
    }
    let args: Vec<OsString> = vec![
        NO_OPTIONAL_LOCKS.into(),
        "rev-list".into(),
        "--left-right".into(),
        "--count".into(),
        format!("{commit}...{head}").into(),
        "--".into(),
    ];
    let result = run_git(project_root, &args, STATE_TIMEOUT).await;
    let Some(text) = known(result, "the commits") else {
        return Relation::Unreadable;
    };
    let counts = text.trim().split_once('\t');
    match counts.map(|(left, right)| (left.parse::<u32>(), right.parse::<u32>())) {
        Some((Ok(0), Ok(ahead))) => Relation::Has { ahead },
        Some((Ok(_), Ok(_))) => Relation::Lost,
        _ => Relation::Unreadable,
    }
}

/// The head commit of each local branch, with one git call.
async fn branch_heads(project_root: &Path) -> Result<HashMap<String, String>, CoreError> {
    let args: Vec<OsString> = vec![
        NO_OPTIONAL_LOCKS.into(),
        "for-each-ref".into(),
        "--format=%(objectname) %(refname)".into(),
        "refs/heads/".into(),
    ];
    let text = run_git(project_root, &args, STATE_TIMEOUT).await?;
    Ok(text
        .lines()
        .filter_map(|line| line.split_once(" refs/heads/"))
        .map(|(oid, branch)| (branch.to_owned(), oid.to_owned()))
        .collect())
}

#[cfg(test)]
mod tests {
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

    fn commit(dir: &Path, name: &str) -> String {
        std::fs::write(dir.join(name), name).unwrap();
        git(dir, &["add", name]);
        git(dir, &["commit", "-q", "-m", name]);
        git(dir, &["rev-parse", "HEAD"])
    }

    struct Repo {
        _dir: tempfile::TempDir,
        root: PathBuf,
        tree: PathBuf,
        base: String,
        result: String,
    }

    /// A repository with a worktree on `bead/x-1` that has one commit after
    /// `main`.
    fn repo() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        let base = commit(&root, "README.md");
        let path = tree.to_str().unwrap();
        git(&root, &["worktree", "add", "-q", "-b", "bead/x-1", path]);
        let result = commit(&tree, "work");
        Repo {
            _dir: dir,
            root,
            tree,
            base,
            result,
        }
    }

    impl Repo {
        fn query(&self) -> GitQuery {
            GitQuery {
                worktree: Some(self.tree.clone()),
                branch: Some("bead/x-1".to_owned()),
                base: Some(self.base.clone()),
                result: Some(self.result.clone()),
                counts: None,
            }
        }

        async fn read(&self, query: GitQuery) -> GitFacts {
            let mut facts = read_git_facts(&self.root, &[query]).await;
            assert_eq!(facts.len(), 1);
            facts.remove(0)
        }
    }

    fn present(uncommitted: u32) -> TreeFact {
        TreeFact::Present {
            uncommitted,
            on_branch: true,
        }
    }

    fn relations(facts: &GitFacts) -> (Relation, Relation) {
        match &facts.branch {
            BranchFact::Head { base, result, .. } => (*base, *result),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_clean_a_dirty_and_a_missing_worktree_are_different() {
        let repo = repo();
        let clean = repo.read(repo.query()).await;
        assert_eq!(clean.worktree, present(0));
        assert_eq!(
            relations(&clean),
            (Relation::Has { ahead: 1 }, Relation::Has { ahead: 0 })
        );

        std::fs::write(repo.tree.join("work"), "edit").unwrap();
        std::fs::write(repo.tree.join("new"), "new").unwrap();
        assert_eq!(repo.read(repo.query()).await.worktree, present(2));

        std::fs::remove_dir_all(&repo.tree).unwrap();
        let missing = repo.read(repo.query()).await;
        assert_eq!(missing.worktree, TreeFact::Missing);
        assert_eq!(missing.branch, clean.branch);

        // A directory that is not a worktree is not a clean worktree.
        std::fs::create_dir_all(&repo.tree).unwrap();
        let other = repo.read(repo.query()).await;
        assert_eq!(other.worktree, TreeFact::Unreadable);
    }

    #[tokio::test]
    async fn the_head_is_compared_with_the_base_and_the_result() {
        let repo = repo();
        commit(&repo.tree, "more");
        assert_eq!(
            relations(&repo.read(repo.query()).await),
            (Relation::Has { ahead: 2 }, Relation::Has { ahead: 1 })
        );

        // A new root commit has neither the base nor the result.
        git(&repo.tree, &["checkout", "-q", "--orphan", "other"]);
        commit(&repo.tree, "root");
        let away = repo.read(repo.query()).await;
        let on_other = TreeFact::Present {
            uncommitted: 0,
            on_branch: false,
        };
        assert_eq!(away.worktree, on_other);
        git(&repo.tree, &["branch", "-q", "-f", "bead/x-1", "other"]);
        let lost = repo.read(repo.query()).await;
        assert_eq!(relations(&lost), (Relation::Lost, Relation::Lost));

        git(&repo.root, &["branch", "-q", "-D", "bead/x-1"]);
        let gone = repo.read(repo.query()).await;
        assert_eq!(gone.branch, BranchFact::Missing);
    }

    #[tokio::test]
    async fn a_commit_or_a_repository_that_git_cannot_read_is_unreadable() {
        let repo = repo();
        let query = GitQuery {
            base: Some("--all".to_owned()),
            result: Some("0".repeat(39) + "1"),
            ..repo.query()
        };
        let facts = repo.read(query).await;
        assert_eq!(
            relations(&facts),
            (Relation::Unreadable, Relation::Unreadable)
        );

        let plain = tempfile::tempdir().unwrap();
        let facts = read_git_facts(plain.path(), &[repo.query()]).await;
        assert_eq!(facts, [GitFacts::unreadable()]);
    }

    #[tokio::test]
    async fn the_read_changes_no_file_of_the_repository() {
        /// The path, the content and the time of each file below `dir`.
        fn files(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>, std::time::SystemTime)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files(&path, out);
                } else {
                    let time = path.metadata().unwrap().modified().unwrap();
                    out.push((path.clone(), std::fs::read(&path).unwrap(), time));
                }
            }
        }
        let snapshot = |repo: &Repo| {
            let mut out = Vec::new();
            files(&repo.root, &mut out);
            files(&repo.tree, &mut out);
            out.sort();
            out
        };
        let repo = repo();
        // The same content with a new time: a plain `git status` writes the
        // index again.
        let file = std::fs::File::options()
            .append(true)
            .open(repo.tree.join("work"))
            .unwrap();
        let later = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        file.set_modified(later).unwrap();
        let before = snapshot(&repo);
        assert_eq!(repo.read(repo.query()).await.worktree, present(0));
        assert_eq!(snapshot(&repo), before);
    }
}
